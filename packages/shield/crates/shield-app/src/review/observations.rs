//! Optional host history uses the shared store without holding the enforcement lock.
use super::{
    Context, Error, EventInput,
    model::State,
    storage::{Store, history},
};
use serde_json::{Value, json};
use std::{ops::ControlFlow, path::Path};

#[cfg(test)]
mod tests;

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Host {
    pub(crate) agent: String,
    pub(crate) session_id: Option<String>,
    pub(crate) tool_use_id: Option<String>,
    pub(crate) event: String,
    pub(crate) consumer_id: Option<String>,
}
impl Host {
    pub(crate) fn valid(&self) -> bool {
        [&self.agent, &self.event]
            .into_iter()
            .all(|s| !s.is_empty() && s.len() <= 128 && !s.contains('\0'))
            && self
                .tool_use_id
                .as_ref()
                .is_none_or(|s| !s.is_empty() && s.len() <= 128 && !s.contains('\0'))
            && self
                .session_id
                .as_ref()
                .is_none_or(|s| !s.is_empty() && s.len() <= 4096 && !s.contains('\0'))
            && self
                .consumer_id
                .as_ref()
                .is_none_or(|s| !s.is_empty() && s.len() <= 128 && !s.contains('\0'))
    }
}

pub(crate) fn context(
    root: &Path,
    project_id: &str,
    cwd: &str,
    host: &Host,
) -> Result<Context, Error> {
    let (mut context, _) = super::open_checkpoint(&Store::open_observations(root)?)?;
    if context.project_id != project_id {
        return Err(Error::Invalid("observation project changed"));
    }
    context.surface = "hook".into();
    context.source = "host".into();
    context.agent = Some(host.agent.clone());
    context.cwd = Some(cwd.into());
    context.session_id.clone_from(&host.session_id);
    context.tool_use_id.clone_from(&host.tool_use_id);
    context.host_event_name = Some(host.event.clone());
    Ok(context)
}

fn receipt(event: &Value, request: &Value) -> Value {
    json!({"status":"recorded","request_id":request,"event_id":event["event_id"]})
}

pub(crate) fn decision(context: &Context, details: Value) -> Result<Value, Error> {
    record_decision(context, details, history::lock_optional)
}

/// Settled native-hook and checked-run decisions hold no authority before
/// recording, so they can wait boundedly for the history lock.
pub(crate) fn settled_decision(context: &Context, details: Value) -> Result<Value, Error> {
    record_decision(context, details, native_handoff_lock(true))
}

fn native_handoff_lock(wait: bool) -> impl Fn(&Store) -> Result<std::fs::File, Error> {
    let can_wait = std::cell::Cell::new(wait);
    move |store| {
        if can_wait.replace(false) {
            history::lock(store)
        } else {
            // A legacy conversion can release and reacquire the history lock.
            history::lock_optional(store)
        }
    }
}

/// A final refusal of a decision this callback already recorded. The caller
/// supplies the request ID returned by that write, never a submitted ID.
pub(crate) fn native_handoff_refusal(
    context: &Context,
    request: &str,
    details: Value,
    wait: bool,
) -> Result<Value, Error> {
    let store = Store::open_observations(Path::new(&context.project_root))?;
    store.observe(context, native_handoff_lock(wait), |state| {
        let mut event = state.event(
            "handoff_refusal",
            context,
            json!({"request_id":request}),
            json!({}),
            details,
        );
        event["event_id"] = json!(history::identifier("event", &state.project_id)?);
        let result = receipt(&event, &json!(request));
        state.record(event);
        Ok(result)
    })
}

fn record_decision(
    context: &Context,
    mut details: Value,
    lock: impl Fn(&Store) -> Result<std::fs::File, Error>,
) -> Result<Value, Error> {
    if details["operation"]["kind"] == "mcp" && details["operation"].get("arguments").is_some() {
        details["mcp_operation_digest"] = json!(mcp_operation_digest(&details["operation"])?);
    }
    let private_arguments = details.get_mut("operation").is_some_and(redact_mcp_sql);
    if private_arguments {
        details["original_input"] = json!("[REDACTED]");
    }
    // Large selected-pack metadata is diagnostic evidence, not request history.
    // Keep the decision, request, matched rules and source identity when omitting it.
    if !crate::json::fits(&details, 4096) {
        let mut removed = false;
        if let Some(evaluation) = details["evaluation"].as_object_mut() {
            removed |= evaluation.remove("effective").is_some();
            if let Some(explanation) = evaluation
                .get_mut("evaluation")
                .and_then(Value::as_object_mut)
            {
                removed |= explanation.remove("packs").is_some();
            }
        }
        if removed {
            if !details["missing"].is_array() {
                details["missing"] = json!([]);
            }
            if let Some(missing) = details["missing"].as_array_mut()
                && !missing
                    .iter()
                    .any(|field| field == "selected_pack_metadata")
            {
                missing.push(json!("selected_pack_metadata"));
            }
        }
    }
    let store = Store::open_observations(Path::new(&context.project_root))?;
    store.observe(context, lock, |state| {
        if private_arguments {
            history::protect_digests(
                &store,
                &state.project_id,
                &mut details,
                &["mcp_operation_digest"],
            )?;
        }
        let request = details["approval"]["request_id"]
            .as_str()
            .map(str::to_owned)
            .map_or_else(|| history::identifier("request", &state.project_id), Ok)?;
        let mut event = state.event(
            "decision",
            context,
            json!({"request_id":request,"approval_id":details["approval"]["approval_id"]}),
            json!({"policy_reason":details["evaluation"]["evaluation"]["reason"]}),
            details,
        );
        event["event_id"] = json!(history::identifier("event", &state.project_id)?);
        let result = receipt(&event, &json!(request));
        state.record(event);
        Ok(result)
    })
}

pub(crate) fn completion(
    context: &Context,
    input: &EventInput,
    operation: &Value,
) -> Result<Value, Error> {
    host_completion(context, input, operation, false)
}

pub(crate) fn native_mcp_completion(
    context: &Context,
    input: &EventInput,
    operation: &Value,
) -> Result<Value, Error> {
    host_completion(context, input, operation, true)
}

fn host_completion(
    context: &Context,
    input: &EventInput,
    operation: &Value,
    compact_mcp: bool,
) -> Result<Value, Error> {
    input.validate()?;
    // A tuple encodes as the same JSON array without cloning the operation;
    // the input stays a Value so its keys keep their sorted order.
    let signature = serde_json::to_value(input)
        .and_then(|input| crate::json::fingerprint(&(input, operation)))
        .map_err(|_| Error::Invalid("completion encoding"))?;
    // The event records that the host ran the tool. Hosts report no exit
    // status, and their event says only whether the call failed, so only
    // that outcome is kept; a missing status never means success.
    let mut details = json!({"delivery_id":input.delivery_id,"input_digest":signature,
        "evidence":"host-reported","reported_request_id":input.request_id});
    if operation["kind"] == "mcp" {
        details["mcp_operation_digest"] = json!(mcp_operation_digest(operation)?);
    }
    details["operation"] = if compact_mcp {
        // Live configuration cannot tell us what this earlier call was allowed
        // to disclose. Readers recover retained arguments from its decision.
        json!({"kind":"mcp","alias":operation["alias"],"tool":operation["tool"],"arguments":"[REDACTED]"})
    } else {
        let mut operation = operation.clone();
        redact_mcp_sql(&mut operation);
        operation
    };
    if matches!(input.status.as_str(), "failed" | "cancelled") {
        details["status"] = json!(input.status);
    }
    let private_arguments = operation["kind"] == "mcp"
        && operation["tool"]
            .as_str()
            .is_some_and(crate::evidence::private_mcp_arguments);
    record_completion(context, details, private_arguments)
}

fn mcp_operation_digest(operation: &Value) -> Result<String, Error> {
    crate::json::fingerprint(operation).map_err(|_| Error::Invalid("MCP observation encoding"))
}

fn redact_mcp_sql(operation: &mut Value) -> bool {
    if operation["kind"] == "mcp"
        && operation["tool"]
            .as_str()
            .is_some_and(crate::evidence::private_mcp_arguments)
    {
        operation["arguments"] = json!("[REDACTED]");
        return true;
    }
    false
}

/// Records an owned native child's result, separate from SDK-supplied observations.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub(crate) fn execution_completion(
    context: &Context,
    request: Option<&str>,
    operation: &Value,
    status: &str,
    exit_code: Option<i32>,
    signal: Option<i32>,
) -> Result<Value, Error> {
    record_completion(
        context,
        json!({"operation":operation,"status":status,"exit_code":exit_code,"signal":signal,
            "evidence":"owned-child","reported_request_id":request}),
        false,
    )
}

/// Publish raw completion evidence. History readers derive links, duplicates
/// and conflicts, so the receipt claims no correlation.
fn record_completion(
    context: &Context,
    mut details: Value,
    private_arguments: bool,
) -> Result<Value, Error> {
    let store = Store::open_observations(Path::new(&context.project_root))?;
    store.observe(context, history::lock, |state| {
        if private_arguments {
            history::protect_digests(
                &store,
                &state.project_id,
                &mut details,
                &["mcp_operation_digest", "input_digest"],
            )?;
        }
        let mut event = state.event("completion", context, json!({}), json!({}), details);
        event["event_id"] = json!(history::identifier("event", &state.project_id)?);
        let result = receipt(&event, &Value::Null);
        state.record(event);
        Ok(result)
    })
}

/// History for advisory request context. Storage identity and bindings are
/// checked; this reads no policy source and grants no authority.
fn advisory(root: &Path) -> Option<State> {
    Store::open(root).ok()?.read_history().ok()
}

/// Newest-first retained events for hook reply text, from the checkpoint and the
/// bounded history tail; the work does not grow with retained history.
fn recent(root: &Path, visit: impl FnMut(&Value) -> ControlFlow<()>) -> Option<()> {
    let store = Store::open_observations(root).ok()?;
    let state = store.read_checkpoint().ok()?;
    history::recent(&store, &state, visit).ok().map(|_| ())
}

/// The code and stored explanation of one native call's Ask decision, when that
/// decision is still in the bounded history tail. The code tells a policy Ask
/// from one of Shield's own checks. The scan stops at the call's decision.
/// A completion through the host is not operator approval, so none is required.
pub(crate) fn asked_decision(
    root: &Path,
    session: &str,
    tool_use_id: &str,
) -> Option<(Value, Value)> {
    let mut decision = None;
    recent(root, |event| {
        if event["kind"] == "decision"
            && event["provenance"]["session_id"] == session
            && event["provenance"]["tool_use_id"] == tool_use_id
        {
            decision = (event["details"]["host_decision"] == "ask").then(|| event.clone());
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })?;
    let decision = decision?;
    let details = &decision["details"];
    let evaluation = &details["evaluation"];
    let explanation = evaluation
        .get("explanation")
        .unwrap_or(&evaluation["evaluation"]);
    Some((details["code"].clone(), explanation.clone()))
}

/// The request a history entry recorded: its operation, the agent and when, so
/// a proposal linked to it can show what the agent was trying to do.
pub(crate) fn requested(root: &Path, entry: &str) -> Option<Value> {
    let state = advisory(root)?;
    let decision = state
        .events
        .iter()
        .find(|event| event["kind"] == "decision" && event["links"]["request_id"] == entry)?;
    Some(
        serde_json::json!({"operation":decision["details"]["operation"],
        "agent":decision["provenance"]["agent"],"recorded_at":decision["recorded_at"]}),
    )
}

/// One distinct request policy asked about: the newest decision's explanation
/// and history entry, and how many times it was asked.
pub(crate) struct AskedRequest {
    pub(crate) explanation: Value,
    pub(crate) entry: Option<String>,
    pub(crate) count: usize,
    pub(crate) operation: Value,
    pub(crate) session: Option<String>,
    pub(crate) invocations: std::collections::BTreeSet<String>,
    pub(crate) recurrence_known: bool,
    pub(crate) partial: bool,
    /// Earlier modeled evidence stays inspectable after a policy write.
    pub(crate) previous_policy: bool,
    /// Exact cwd evidence for a complete, single invocation.
    pub(crate) literal_cwd: Option<String>,
    /// A newer escalated call not yet known to retry an earlier attempt.
    escalated: Option<(Option<String>, Option<i64>)>,
}

/// An escalated call this soon after an unescalated attempt of the same request
/// is that attempt's retry. Agents retry a sandbox refusal within seconds.
const RETRY_WINDOW_SECONDS: i64 = 60;

impl AskedRequest {
    /// Counts one pre-execution attempt, visited newest first. Every deliberate
    /// invocation counts once, escalated or not; an escalated retry of the
    /// attempt just before it adds nothing.
    fn attempt(&mut self, invocation: Option<String>, escalation: bool, at: Option<i64>) {
        if let Some((held, held_at)) = self.escalated.take() {
            let retry = !escalation
                && matches!((at, held_at), (Some(at), Some(held_at))
                    if (0..=RETRY_WINDOW_SECONDS).contains(&(held_at - at)));
            if !retry {
                self.invocations.extend(held);
            }
        }
        if escalation {
            self.escalated = Some((invocation, at));
        } else {
            self.invocations.extend(invocation);
        }
    }

    fn finish(&mut self) {
        if let Some((held, _)) = self.escalated.take() {
            self.invocations.extend(held);
        }
    }
}

/// The default is the result when history is unavailable.
#[derive(Default)]
pub(crate) struct AskedRequests {
    pub(crate) requests: Vec<AskedRequest>,
    pub(crate) complete: bool,
    pub(crate) available: bool,
    /// When the oldest record the scan read was recorded.
    pub(crate) oldest_scanned_at: Option<String>,
    /// Asks before the latest policy change with no modeled command to recheck.
    pub(crate) skipped_previous_policy: usize,
    /// What the journal is known to have lost. A complete scan covers every
    /// saved record and cannot show one that was never saved.
    pub(crate) warning: Option<Value>,
}

pub(crate) struct ReviewCommand<'a> {
    pub(crate) conditions: Value,
    pub(crate) summary: String,
    pub(crate) web: Option<Value>,
    pub(crate) family: Option<(&'a Value, &'a Value)>,
}

/// Classify command evidence consistently during history collection and review.
pub(crate) fn review_command<'a>(
    explanation: &'a Value,
    item: &Value,
    literal_cwd: bool,
) -> Option<ReviewCommand<'a>> {
    let mut exact = crate::proposal_draft::decisive_command(item)?;
    let conditions = exact["rule"]["conditions"].take();
    let executable = conditions["executable"].as_str()?;
    let arguments: Vec<_> = conditions["arguments"]["values"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let web = crate::http_client::fetch(executable, &arguments)
        .and_then(|fetch| crate::proposal_draft::web_fetch(&fetch.url));
    let family = (literal_cwd && web.is_none())
        .then(|| modeled_family(explanation, item))
        .flatten();
    let summary = std::iter::once(executable)
        .chain(arguments)
        .collect::<Vec<_>>()
        .join(" ");
    Some(ReviewCommand {
        conditions,
        summary,
        web,
        family,
    })
}

fn modeled_family<'a>(explanation: &'a Value, item: &Value) -> Option<(&'a Value, &'a Value)> {
    let mut applied = explanation["matches"].as_array()?.iter().filter(|matched| {
        matched["applied"] == true && matched["operation_ref"] == item["operation_ref"]
    });
    let matched = applied.next()?;
    let family = &matched["operation_family"];
    (applied.next().is_none() && family["scope"].is_string()).then_some((family, matched))
}

fn has_modeled_command(explanation: &Value) -> bool {
    explanation["guidance"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|item| {
            review_command(explanation, item, true).is_some_and(|command| command.family.is_some())
        })
}

/// Distinct requests policy asked about in retained history, newest first and
/// at most `cap`, counted once per pre-execution decision. A session limits
/// them to that agent session. Retain modeled decisions from earlier policy
/// for rechecking, without counting them as current recurrence. The scan
/// covers the whole retained window, since other sessions' newer records can
/// precede a selected session's. Busy history is refused with
/// [`Error::Locked`], so a caller never mistakes it for no requests.
pub(crate) fn asked_requests(
    root: &Path,
    session: Option<&str>,
    cap: usize,
) -> Result<AskedRequests, Error> {
    let mut found: Vec<(Value, AskedRequest)> = Vec::new();
    let store = Store::open(root).and_then(|store| Ok((store.read_checkpoint()?, store)));
    let (state, store) = match store {
        Ok((state, store)) if state.settings.history_enabled => (state, store),
        Err(Error::Locked) => return Err(Error::Locked),
        _ => return Ok(AskedRequests::default()),
    };
    let mut capped = false;
    let mut previous_policy = false;
    let mut oldest_scanned_at = None;
    let mut skipped_previous_policy = 0;
    // Escalation requests not yet matched to the call they escalate.
    let mut escalations: Vec<Value> = Vec::new();
    let scanned = history::review_scan(&store, &state, |event| {
        if let Some(at) = event["recorded_at"].as_str() {
            oldest_scanned_at = Some(at.to_owned());
        }
        if event["kind"] == "policy_files_written" || event["kind"] == "runtime_activated" {
            previous_policy = true;
            escalations.clear();
            return ControlFlow::Continue(());
        }
        let provenance = &event["provenance"];
        if event["kind"] != "decision"
            || session.is_some_and(|session| provenance["session_id"] != session)
        {
            return ControlFlow::Continue(());
        }
        let details = &event["details"];
        let operation = &details["operation"];
        let request_cwd = details["request"]["cwd"].as_str();
        let cwd = provenance["cwd"].as_str().or(request_cwd);
        let identity = json!([operation, provenance["session_id"], cwd, previous_policy]);
        // Codex can omit sandbox_permissions at PreToolUse. An escalated call is
        // followed by a PermissionRequest for the same command. Scanning newest
        // first meets that request before the call it escalates.
        if provenance["host_event_name"] == "PermissionRequest" {
            escalations.push(identity);
            return ControlFlow::Continue(());
        }
        if event["details"]["decision"] != "ask" || provenance["host_event_name"] != "PreToolUse" {
            return ControlFlow::Continue(());
        }
        let evaluation = &details["evaluation"];
        let explanation = crate::review::history::explanation(evaluation);
        let literal_cwd =
            request_cwd.filter(|_| evaluation["coverage"] == "single-literal-invocation");
        if previous_policy && (literal_cwd.is_none() || !has_modeled_command(explanation)) {
            skipped_previous_policy += 1;
            return ControlFlow::Continue(());
        }
        let invocation = provenance["tool_use_id"]
            .as_str()
            .map(|id| format!("{}:{id}", provenance["session_id"]));
        let requested = escalations.iter().position(|seen| seen == &identity);
        if let Some(index) = requested {
            escalations.swap_remove(index);
        }
        let escalation = requested.is_some()
            || event["details"]["original_input"]["sandbox_permissions"] == "require_escalated";
        let at = event["recorded_at"]
            .as_str()
            .and_then(canonic_registry_kit::timestamp::parse)
            .map(canonic_registry_kit::timestamp::unix_seconds);
        if let Some((_, known)) = found.iter_mut().find(|(seen, _)| seen == &identity) {
            known.count += 1;
            known.recurrence_known &= invocation.is_some();
            known.attempt(invocation, escalation, at);
        } else {
            if found.len() == cap {
                capped = true;
                return ControlFlow::Continue(());
            }
            let mut request = AskedRequest {
                explanation: explanation.clone(),
                entry: event["links"]["request_id"].as_str().map(str::to_owned),
                count: 1,
                operation: operation.clone(),
                session: provenance["session_id"].as_str().map(str::to_owned),
                invocations: std::collections::BTreeSet::new(),
                recurrence_known: invocation.is_some(),
                partial: evaluation["coverage"] == "partial",
                previous_policy,
                literal_cwd: literal_cwd.map(str::to_owned),
                escalated: None,
            };
            request.attempt(invocation, escalation, at);
            found.push((identity, request));
        }
        ControlFlow::Continue(())
    });
    let (scan, available) = scan_outcome(scanned)?;
    for (_, request) in &mut found {
        request.finish();
    }
    Ok(AskedRequests {
        requests: found.into_iter().map(|(_, request)| request).collect(),
        complete: scan.complete && !capped,
        available,
        oldest_scanned_at,
        skipped_previous_policy,
        warning: scan.warning,
    })
}

/// A scan and whether history could be read. Only busy history is an error:
/// what a scan of damaged history read first is still evidence.
fn scan_outcome(scanned: Result<history::Scan, Error>) -> Result<(history::Scan, bool), Error> {
    match scanned {
        Ok(scan) => Ok((scan, true)),
        Err(Error::Locked) => Err(Error::Locked),
        Err(_) => Ok((
            history::Scan {
                complete: false,
                warning: Some(history::unreadable()),
            },
            false,
        )),
    }
}

/// Relevant uninstalled packs in deterministic reference order. Only the latest
/// admitted catalog's prepared index is consulted, through currently enrolled
/// aliases; historical releases and removed/shadowed sources are not searched.
pub(crate) fn uninstalled_packs(root: &Path, executable: &str) -> Vec<String> {
    uninstalled_candidates(root, executable).unwrap_or_default()
}

fn uninstalled_candidates(root: &Path, executable: &str) -> Option<Vec<String>> {
    // Catalogs and installed packs are checkpoint fields; skip history and sources.
    let state = Store::open(root).ok()?.read_checkpoint().ok()?;
    let leaf = Path::new(executable).file_name()?.to_str()?;
    let sources = crate::review::registries::effective_from(&state.settings).ok()?;
    let installed = |identity: &str, id: &str| {
        state.operator["installed"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["id"] == id && row["source_identity"] == identity)
        })
    };
    let mut found = std::collections::BTreeMap::new();
    for (alias, source, _) in sources.iter() {
        let Some(checkpoint) = state.registry_checkpoints.get(source.identity()) else {
            continue;
        };
        for id in checkpoint["commands"][leaf]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !installed(source.identity(), id)
                && id.parse::<canonic_registry_kit::names::PackId>().is_ok()
            {
                found
                    .entry((source.identity().to_owned(), id.to_owned()))
                    .or_insert_with(|| format!("{alias}/{id}"));
            }
        }
    }
    let mut references: Vec<_> = found.into_values().collect();
    references.sort();
    Some(references)
}

/// Retains one registry release in the project's catalogs, as `shield registry add` would.
#[cfg(test)]
pub(crate) fn retain_release(context: &Context, registry: &str, release: &str) {
    Store::open(Path::new(&context.project_root))
        .unwrap()
        .update(context, &|| Ok(()), |state| {
            let sources = crate::review::registries::effective_from(&state.settings)?;
            let source = sources
                .select(Some(registry))
                .map_err(|_| Error::Invalid("test registry"))?;
            let id = release.split_once('@').unwrap().0;
            let command = id.rsplit('/').next().unwrap();
            state.registry_checkpoints.insert(
                source.identity().into(),
                json!({"digest":"0".repeat(64),"releases":{release:"1".repeat(64)},"sequence":1,"commands":{command:[id]}}),
            );
            Ok(Value::Null)
        })
        .unwrap();
}

/// Holds the project's history lock in tests to exercise bounded waiting.
#[cfg(test)]
pub(crate) fn lock_history(root: &Path) -> std::fs::File {
    let store = Store::open_observations(root).unwrap();
    history::lock(&store).unwrap()
}

/// Changes advisory metadata in an isolated hook fixture without exposing storage.
#[cfg(test)]
pub(crate) fn update_advisory_fixture(
    context: &Context,
    mut update: impl FnMut(&mut Value, &mut std::collections::BTreeMap<String, Value>),
) -> Value {
    Store::open(Path::new(&context.project_root))
        .unwrap()
        .update(context, &|| Ok(()), |state| {
            update(&mut state.operator, &mut state.registry_checkpoints);
            Ok(state.operator.clone())
        })
        .unwrap()
}
