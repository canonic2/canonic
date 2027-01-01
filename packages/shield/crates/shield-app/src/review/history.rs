//! Request history joins observations with action authorization evidence.
use super::{Context, Error, model::State};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// This owner appoints only the normalized receipt and stored decision slots.
pub(super) fn redact_result(value: &mut Value) -> bool {
    let mut paths = Vec::new();
    let mut entry_paths = Vec::new();
    if let Some(entries) = value["entries"].as_array() {
        entry_paths.extend((0..entries.len()).map(|i| format!("/entries/{i}")));
    } else if let Some(results) = value["results"].as_array() {
        entry_paths.extend((0..results.len()).map(|i| format!("/results/{i}/data")));
    } else if value.get("entry_id").is_some() {
        entry_paths.push(String::new());
    }
    for prefix in entry_paths {
        paths.push(format!("{prefix}/authorization"));
        if let Some(observations) = value
            .pointer(&format!("{prefix}/observations"))
            .and_then(Value::as_array)
        {
            paths.extend(
                (0..observations.len())
                    .map(|i| format!("{prefix}/observations/{i}/details/authorization")),
            );
        }
    }
    crate::evidence::redact_with_receipts(value, &paths)
}

/// Filters of a history list; a row must match every one that is set.
#[derive(Default)]
pub(super) struct Query<'a> {
    pub denied: bool,
    pub approved: bool,
    /// The policy's own decision, before any approval or refusal.
    pub decision: Option<&'a str>,
    pub agent: Option<&'a str>,
    pub session: Option<&'a str>,
    pub authorization_kind: Option<&'a str>,
    pub grant_id: Option<&'a str>,
}

impl<'a> Query<'a> {
    fn parse(args: &'a Value) -> Result<Self, Error> {
        use super::mcp::{boolean, text};
        let query = Self {
            denied: boolean(args, "denied")?,
            approved: boolean(args, "approved")?,
            decision: text(args, "decision")?,
            agent: text(args, "agent")?,
            session: text(args, "session_id")?,
            authorization_kind: text(args, "authorization_kind")?,
            grant_id: text(args, "grant_id")?,
        };
        if query
            .decision
            .is_some_and(|decision| !["allow", "ask", "deny"].contains(&decision))
        {
            return Err(Error::Invalid("decision must be allow, ask or deny"));
        }
        if query
            .authorization_kind
            .is_some_and(|k| k != "session_grant")
        {
            return Err(Error::Invalid("authorization_kind must be session_grant"));
        }
        Ok(query)
    }

    fn matches(&self, row: &Value) -> bool {
        (!self.denied || row["denied"] == true)
            && (!self.approved || row["approved"] == true)
            && self.decision.is_none_or(|d| policy_decision(row) == d)
            && self.agent.is_none_or(|a| agent_matches(row, a))
            && self
                .session
                .is_none_or(|s| row["provenance"]["session_id"] == s)
            && self
                .authorization_kind
                .is_none_or(|k| row["authorization"]["kind"] == k)
            && self.grant_id.is_none_or(|id| {
                row["authorization"]["grants"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|g| g["grant_id"] == id)
            })
    }
}

/// One read of a project's retained requests, newest first. Every entry of a
/// batch selects from it, so a batch holds one reader slot and sees one state.
struct Snapshot {
    rows: Vec<Value>,
    /// The state they were read with. Its events moved into `rows`.
    state: State,
}

impl Snapshot {
    fn read(context: &Context) -> Result<Self, Error> {
        let mut state =
            crate::review::storage::Store::open(std::path::Path::new(&context.project_root))?
                .read_history()?;
        state.check(context)?;
        let events = std::mem::take(&mut state.events);
        let mut rows: Vec<_> = request_entries(&events)?.into_values().collect();
        rows.sort_by(|a, b| {
            b["requested_at"]
                .as_str()
                .cmp(&a["requested_at"].as_str())
                .then_with(|| b["_order"].as_u64().cmp(&a["_order"].as_u64()))
        });
        for fields in rows.iter_mut().filter_map(Value::as_object_mut) {
            fields.remove("_order");
        }
        Ok(Self { rows, state })
    }

    fn entry(&self, id: &str) -> Result<Value, Error> {
        self.rows
            .iter()
            .take(self.state.settings.history_limit)
            .find(|row| row["entry_id"] == id)
            .cloned()
            .ok_or_else(|| match &self.state.history_warning {
                // Nothing was looked up, so the entry may well exist.
                Some(warning) if warning["reason"] == "unreadable_history" => {
                    Error::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "Shield could not read the saved history",
                    ))
                }
                _ => Error::Missing,
            })
    }

    fn list(mut self, query: &Query<'_>) -> Value {
        let state = self.state;
        let limit = state.settings.history_limit;
        self.rows.retain(|row| query.matches(row));
        self.rows.truncate(limit);
        let mut missing = Vec::new();
        if !state.history_available {
            missing.push("optional_history");
        }
        if state.history_evicted {
            missing.push("evicted_history");
        }
        let revision = &state.policy_revision;
        let mut data = json!({"policy_revision":(!revision.is_empty()).then_some(revision),"enabled":state.settings.history_enabled,"limit":limit,"available":state.history_available,"missing":missing,"truncated":false,"entries":self.rows});
        if let Some(warning) = state.history_warning {
            data["integrity_warning"] = warning;
        }
        data
    }

    /// One entry with its bounded observations, or a page of them all.
    fn show(&self, context: &Context, name: &str, id: &str, args: &Value) -> Result<Value, Error> {
        use super::mcp::text;
        let mut data = self.entry(id)?;
        if text(args, "section")? == Some("observations") {
            let query = super::page::query(context, name, args);
            let total = data["observations"].as_array().map_or(0, Vec::len);
            let rows = data["observations"].take();
            let mut rows: Vec<_> = rows
                .as_array()
                .into_iter()
                .flatten()
                .map(|event| {
                    (
                        super::page::key(&json!([event["recorded_at"], event["event_id"]])),
                        event.clone(),
                    )
                })
                .collect();
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            let page = super::page::collect(name, &query, rows, "history_show with entry_id")?;
            return Ok(
                json!({"entry_id":id,"observations":page.items,"observations_total":total,"next_cursor":page.next_cursor}),
            );
        }
        if text(args, "section")?.is_some() {
            return Err(Error::Invalid("invalid history section"));
        }
        if args.get("cursor").is_some() {
            return Err(Error::InvalidCursor);
        }
        if data["denied"] == true || data["native_request"].is_string() {
            data["approval_route"] = match data["native_request"].as_str() {
                Some(request) if args.get("project").is_none() => {
                    match super::approvals::request_view(context, request) {
                        Ok((_, view))
                            if view["status"] == "pending" && view["approvable"] != false =>
                        {
                            json!({"tool":"request_approve","request_id":request})
                        }
                        Ok((_, view)) if view["approval_route"].is_string() => {
                            view["approval_route"].clone()
                        }
                        Ok(_) | Err(Error::Missing) => json!("No pending approval remains."),
                        Err(_) => json!("Approval status unavailable. Inspect request_show."),
                    }
                }
                Some(_) => json!("Inspect request_show in the originating project."),
                None => json!("No one-call approval was recorded for this decision."),
            };
        }
        preview(&mut data);
        Ok(data)
    }
}

/// A page of the list, or the one entry `entry_id` selects.
pub(super) fn page(context: &Context, name: &str, args: &Value) -> Result<Value, Error> {
    use super::mcp::text;
    if let Some(id) = text(args, "entry_id")? {
        return Snapshot::read(context)?.show(context, name, id, args);
    }
    if text(args, "section")?.is_some() {
        return Err(Error::Invalid("history section requires entry_id"));
    }
    let query = Query::parse(args)?;
    let data = Snapshot::read(context)?.list(&query);
    let scope = super::page::query(context, name, args);
    super::page::bounded_with(name, &scope, data, "entries", |row| compact(&row))
}

/// Several entries from one snapshot, each with its own outcome. A snapshot
/// that cannot be read fails the whole call: no entry was looked up.
pub(super) fn show_many(
    context: &Context,
    name: &str,
    ids: &[String],
    args: &Value,
) -> Result<Vec<super::batch::ItemOutcome>, Error> {
    let snapshot = Snapshot::read(context)?;
    Ok(super::batch::parallel_map(ids, |id| {
        snapshot.show(context, name, id, args)
    }))
}

/// Every retained entry `query` selects, unpaged and in full.
#[cfg(test)]
pub(super) fn inspect(context: &Context, query: &Query<'_>) -> Result<Value, Error> {
    Ok(Snapshot::read(context)?.list(query))
}

/// Longest shell source or text a list row repeats; `history_show` has it whole.
const SUMMARY_CHARS: usize = 512;
/// Largest other request description a list row repeats.
const SUMMARY_BYTES: usize = 1024;

/// A list row: enough to choose an entry. `history_show` returns the full
/// evaluation, request and observations.
fn compact(row: &Value) -> Value {
    let evaluation = &row["evaluation"];
    let decision = policy_decision(row);
    let (command, mut truncated) = summary(&row["command"]);
    let mut compact = json!({"entry_id":row["entry_id"],"requested_at":row["requested_at"],
        "agent":row["provenance"]["agent"],"session_id":row["provenance"]["session_id"],
        "command":command,"decision":decision,"disposition":row["disposition"],"code":row["code"],
        "approved":row["approved"],"denied":row["denied"],
        "outcome":outcome_summary(&row["outcome"]),
        "details":{"tool":"history_show","entry_id":row["entry_id"]}});
    if let Some(rule) = deciding_rule(explanation(evaluation)) {
        compact["rule"] = json!({"rule_id":rule["rule_id"],"rule_ref":rule["rule_ref"]});
    }
    // Native runs describe their argv in the request rather than the command.
    let request = &row["request"];
    if command.get("request").is_none() && request["executable"].is_string() {
        let argv = json!({"executable":request["executable"],"arguments":request["arguments"]});
        if crate::json::fits(&argv, SUMMARY_BYTES) {
            compact["request"] = argv;
        } else {
            truncated = true;
        }
    }
    if truncated {
        compact["command_truncated"] = json!(true);
    }
    compact
}

/// The decision policy made for an entry: hook entries record it directly,
/// native runs inside their evaluation.
fn policy_decision(row: &Value) -> &Value {
    let evaluation = &row["evaluation"];
    if evaluation["decision"].is_null() {
        &evaluation["evaluation"]["decision"]
    } else {
        &evaluation["decision"]
    }
}

/// An observed outcome's status, exit code and evidence kind, or `unobserved`.
fn outcome_summary(outcome: &Value) -> Value {
    match outcome {
        Value::Object(fields) => ["status", "exit_code", "evidence"]
            .into_iter()
            .filter_map(|key| Some((key.to_owned(), fields.get(key)?.clone())))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        other => other.clone(),
    }
}

/// The command a list row names, bounded, and whether it was shortened.
fn summary(command: &Value) -> (Value, bool) {
    let shorten = |text: &str| {
        let short: String = text.chars().take(SUMMARY_CHARS).collect();
        let truncated = short.len() < text.len();
        (short, truncated)
    };
    match command {
        Value::String(text) => {
            let (short, truncated) = shorten(text);
            (json!(short), truncated)
        }
        Value::Object(fields) if command["kind"] == "shell" && command["source"].is_string() => {
            let (source, truncated) = shorten(command["source"].as_str().unwrap_or_default());
            let mut bounded = fields.clone();
            bounded.insert("source".into(), json!(source));
            (Value::Object(bounded), truncated)
        }
        _ if crate::json::fits(command, SUMMARY_BYTES) => (command.clone(), false),
        _ => (json!({"kind":command["kind"]}), true),
    }
}

/// The explanation a decision recorded: hook entries keep an explanation,
/// native runs their evaluation.
pub(in crate::review) fn explanation(evaluation: &Value) -> &Value {
    if evaluation["explanation"].is_object() {
        &evaluation["explanation"]
    } else if evaluation["evaluation"].is_object() {
        &evaluation["evaluation"]
    } else {
        evaluation
    }
}

/// The applied rule that produced the decision, or the first applied rule.
pub(in crate::review) fn deciding_rule(explanation: &Value) -> Option<&Value> {
    let applied = || {
        explanation["matches"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["applied"] == true)
    };
    applied()
        .find(|m| m["decision"].is_null() || m["decision"] == explanation["decision"])
        .or_else(|| applied().next())
}

fn preview(row: &mut Value) {
    let total = row["observations"].as_array().map_or(0, Vec::len);
    bound_entry(row);
    let route = json!({"tool":"history_show","entry_id":row["entry_id"],"section":"observations"});
    super::page::preview(row, "observations", route);
    row["observations_total"] = json!(total);
}

/// Compare agent labels after normalizing historical aliases (`copilot` -> `copilot-cli`).
pub(super) fn agent_matches(row: &Value, filter: &str) -> bool {
    row["provenance"]["agent"]
        .as_str()
        .map(crate::agents::canonical_id)
        == Some(crate::agents::canonical_id(filter))
}

/// Group only by retained request IDs; command text and event order cannot
/// disambiguate host calls that lack an explicit mapping.
fn request_entries(events: &[Value]) -> Result<BTreeMap<String, Value>, Error> {
    let mut entries: BTreeMap<String, Value> = BTreeMap::new();
    for (order, event) in events.iter().enumerate() {
        let kind = event["kind"].as_str().unwrap_or_default();
        if !(kind == "decision"
            || kind == "handoff_refusal"
            || kind == "completion"
            || kind == "native_allowance"
            || kind == "native_offer"
            || kind.starts_with("read_grant_")
            || kind.starts_with("run_grant_"))
        {
            continue;
        }
        let Some(id) = event["links"]["request_id"].as_str() else {
            continue;
        };
        if matches!(
            kind,
            "native_allowance" | "native_offer" | "handoff_refusal"
        ) && !entries.contains_key(id)
        {
            continue;
        }
        let entry=entries.entry(id.into()).or_insert_with(||json!({"entry_id":id,"requested_at":event["recorded_at"],"provenance":event["provenance"],"observations":[],"approved":false,"denied":false,"outcome":"unobserved","_order":order}));
        if kind.ends_with("_issued") {
            entry["approved"] = json!(true);
        }
        // Revoking a pending request rejects it; revoking an issued grant
        // keeps the entry approved.
        if kind.ends_with("_revoked") && event["links"]["approval_id"].is_null() {
            entry["denied"] = json!(true);
        }
        if kind == "decision" {
            let details = &event["details"];
            if entry.get("command").is_none() {
                retain_decision(entry, details);
            }
            let evaluation = &details["evaluation"];
            if evaluation["decision"] == "deny"
                || evaluation["evaluation"]["decision"] == "deny"
                || (details["disposition"] == "blocked"
                    && details["host_decision"] == "deny"
                    && (details["refusal"].is_object()
                        // Older finalization records have the code only.
                        || matches!(details["code"].as_str(),
                            Some("policy-changed" | "runtime-busy" | "runtime-unavailable"
                                | "compiled-cache-unavailable" | "mcp-binding-changed"
                                | "protection-failure"))))
            {
                entry["denied"] = json!(true);
            }
        }
        if kind == "handoff_refusal" {
            entry["denied"] = json!(true);
            for field in ["disposition", "code", "refusal", "authorization"] {
                entry[field] = event["details"][field].clone();
            }
        }
        if kind == "completion" {
            entry["outcome"] = event["details"].clone();
            if event["details"]["delivery_conflict"] == true {
                entry["delivery_conflict"] = json!(true);
            }
        }
        if kind == "native_offer" {
            entry["native_request"] = event["links"]["source_entry_id"].clone();
        }
        if kind == "native_allowance" {
            entry["approved"] = json!(true);
            entry["denied"] = json!(false);
            entry["disposition"] = json!("allowed");
            entry["code"] = json!("one-time-approved");
            entry
                .as_object_mut()
                .expect("request entry")
                .remove("refusal");
            entry["approval"] = json!({"status":"consumed","request_id":event["links"]["source_entry_id"],"approval_id":event["links"]["approval_id"]});
        }
        entry["observations"]
            .as_array_mut()
            .ok_or(Error::Invalid("history observations"))?
            .push(event.clone());
    }
    Ok(entries)
}

/// Preserve the first decision separately from later retries and completions.
fn retain_decision(entry: &mut Value, details: &Value) {
    entry["command"] = details
        .get("command")
        .filter(|v| !v.is_null())
        .or_else(|| details.get("operation"))
        .cloned()
        .unwrap_or(Value::Null);
    for field in [
        "request",
        "evaluation",
        "disposition",
        "code",
        "mode",
        "mode_reason",
        "integration",
        "authorization",
    ] {
        entry[field] = details[field].clone();
    }
    if let Some(refusal) = details.get("refusal") {
        entry["refusal"] = refusal.clone();
    }
    if let Some(verification) = details.get("verification") {
        entry["verification"] = verification.clone();
    }
    // Entries earlier releases wrote name the mode as `session_mode`, or as the
    // Ask fallback a host that could not prompt applied.
    if entry["mode"].is_null() {
        entry["mode"] = match (&details["session_mode"], details["ask_fallback"].as_str()) {
            (Value::String(mode), _) if mode != "default" || details["ask_fallback"].is_null() => {
                json!(mode)
            }
            (_, Some("block")) => json!("deny-asks"),
            (_, Some("allow")) => json!("allow-asks"),
            (mode, _) => mode.clone(),
        };
    }
}

fn bound_entry(row: &mut Value) {
    let observations = row["observations"].as_array();
    let missing: std::collections::BTreeSet<_> = observations
        .into_iter()
        .flatten()
        .flat_map(|e| e["details"]["missing"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let truncated = !missing.is_empty()
        || observations
            .into_iter()
            .flatten()
            .any(|e| e["truncated"] == true);
    row["truncated"] = json!(truncated);
    row["missing"] = json!(missing);
    if crate::json::fits(row, 8192) {
        return;
    }
    let observations = row["observations"].take();
    let observations = observations.as_array().map_or(&[][..], Vec::as_slice);
    row["observations"] = json!(
        observations
            .first()
            .into_iter()
            .chain(observations.last().filter(|_| observations.len() > 1))
            .collect::<Vec<_>>()
    );
    mark_missing(row, "intermediate_observations");
    if !crate::json::fits(row, 8192) {
        row["observations"] = json!([]);
        mark_missing(row, "observation_details");
    }
    if !crate::json::fits(row, 8192) {
        row["evaluation"] = json!({"decision":row["evaluation"]["decision"],"revision":row["evaluation"]["revision"]});
        mark_missing(row, "full_evaluation");
    }
    if !crate::json::fits(row, 8192) {
        row["request"] = Value::Null;
        row["command"] = Value::Null;
        mark_missing(row, "complete_input");
    }
    if !crate::json::fits(row, 8192) {
        row["outcome"] = outcome_summary(&row["outcome"]);
        row["provenance"] = Value::Null;
        mark_missing(row, "outcome_and_attribution_details");
    }
}
fn mark_missing(row: &mut Value, field: &str) {
    row["truncated"] = json!(true);
    if let Some(missing) = row["missing"].as_array_mut() {
        missing.push(json!(field));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_redaction_exempts_only_core_owned_receipt_slots() {
        let receipt = json!({"kind":"session_grant","grants":[{"grant_id":"grant-acme","approval_id":"approval-acme","operation_refs":[],"override_denies":[]}]});
        let mut value = json!({"entries":[{"entry_id":"acme","authorization":receipt,
            "command":{"original_input":{"authorization":receipt}},
            "observations":[{"details":{"authorization":receipt,"original_input":{"authorization":receipt}}}]}]});
        assert!(redact_result(&mut value));
        assert_eq!(value["entries"][0]["authorization"], receipt);
        assert_eq!(
            value["entries"][0]["observations"][0]["details"]["authorization"],
            receipt
        );
        assert_eq!(
            value["entries"][0]["command"]["original_input"]["authorization"],
            "[REDACTED]"
        );
        assert_eq!(
            value["entries"][0]["observations"][0]["details"]["original_input"]["authorization"],
            "[REDACTED]"
        );
        // A batch keeps the same slots of each entry it returns.
        let mut batch = json!({"batch":true,"results":[
            {"item":"missing","ok":false,"error":{"code":"missing"}},
            {"item":"acme","ok":true,"data":{"entry_id":"acme","authorization":receipt,
                "command":{"original_input":{"authorization":receipt}}}}]});
        assert!(redact_result(&mut batch));
        let entry = &batch["results"][1]["data"];
        assert_eq!(entry["authorization"], receipt);
        assert_eq!(
            entry["command"]["original_input"]["authorization"],
            "[REDACTED]"
        );
    }

    fn decision(id: &str, host: &str, tool: &Value, outcome: &str) -> Value {
        json!({"kind":"decision","links":{"request_id":id},
            "provenance":{"surface":"hook","agent":"codex","cwd":"/acme",
                "session_id":"acme-session","host_event_name":host,"tool_use_id":tool},
            "details":{"operation":{"kind":"shell","source":"npm run dev"},
                "evaluation":{"decision":outcome}}})
    }

    #[test]
    fn compact_history_keeps_verification_and_exact_offer_link() {
        let mut event = decision("copy", "PreToolUse", &json!("call"), "deny");
        event["details"]["verification"] = json!({"predicate_path":"requirements.files"});
        event["details"]["evaluation"]["large"] = json!("x".repeat(9000));
        let event = super::super::storage::history::bound_event(event);
        let offer = json!({"kind":"native_offer",
            "links":{"request_id":"copy","source_entry_id":"hook-1"}});
        let entries = request_entries(&[event, offer]).unwrap();
        assert_eq!(
            entries["copy"]["verification"]["predicate_path"],
            "requirements.files"
        );
        assert_eq!(entries["copy"]["native_request"], "hook-1");
    }

    #[test]
    fn native_allowance_requires_a_retained_request_entry() {
        let allowance = json!({"kind":"native_allowance",
            "links":{"request_id":"retry","source_entry_id":"grant-request","approval_id":"approval-acme"}});
        let decision = decision("retry", "PreToolUse", &json!("acme-call"), "deny");
        let entries = request_entries(&[decision.clone(), allowance.clone()]).unwrap();
        assert_eq!(entries["retry"]["approved"], true);
        assert_eq!(entries["retry"]["denied"], false);
        assert_eq!(entries["retry"]["evaluation"]["decision"], "deny");
        // Retention can leave the later allowance without the earlier request.
        assert!(request_entries(&[allowance]).unwrap().is_empty());
        assert_eq!(
            request_entries(&[decision]).unwrap()["retry"]["denied"],
            true
        );
        // Normal count-based retention removes linked events together, even
        // when the allowance was recorded after a newer decision.
        assert_eq!(
            crate::review::model::retained_events(
                &[
                    ("decision", Some("retry")),
                    ("decision", Some("newer")),
                    ("native_allowance", Some("retry")),
                ],
                1,
            ),
            vec![false, true, false]
        );
    }

    #[test]
    fn concurrent_identical_commands_keep_permission_denials_separate() {
        let events = [
            decision("first", "PreToolUse", &json!("first-call"), "ask"),
            decision("second", "PreToolUse", &json!("second-call"), "ask"),
            decision("permission", "PermissionRequest", &Value::Null, "deny"),
        ];
        let entries = request_entries(&events).unwrap();
        assert_eq!(entries.len(), 3);
        for (index, id) in ["first", "second"].into_iter().enumerate() {
            assert_eq!(entries[id]["denied"], false);
            assert_eq!(entries[id]["observations"], json!([events[index]]));
        }
        assert_eq!(entries["permission"]["denied"], true);
        assert_eq!(entries["permission"]["observations"], json!([events[2]]));
    }

    #[test]
    fn denied_history_distinguishes_handoff_refusals_from_mode_blocks() {
        let events = [
            (
                "failed",
                "allow",
                "handoff-failed",
                json!({"message":"Run Shield doctor"}),
            ),
            ("older", "allow", "policy-changed", Value::Null),
            ("mode", "ask", "approval-required", Value::Null),
        ]
        .map(|(id, policy, code, refusal)| {
            let mut event = decision(id, "PreToolUse", &Value::Null, policy);
            event["details"]["code"] = json!(code);
            event["details"]["host_decision"] = json!("deny");
            event["details"]["disposition"] = json!("blocked");
            if !refusal.is_null() {
                event["details"]["refusal"] = refusal;
            }
            event
        });
        let entries = request_entries(&events).unwrap();
        assert_eq!(entries["failed"]["denied"], true);
        assert_eq!(entries["older"]["denied"], true);
        assert_eq!(entries["mode"]["denied"], false);
        assert!(entries["older"].get("refusal").is_none());
    }

    #[test]
    fn permission_requests_keep_distinct_cwd_and_agent_identities() {
        for (field, other) in [("cwd", "/acme/other"), ("agent", "claude")] {
            let pre = decision("pre", "PreToolUse", &json!("acme-call"), "ask");
            let mut permission = decision("permission", "PermissionRequest", &Value::Null, "deny");
            permission["provenance"][field] = json!(other);
            let entries = request_entries(&[pre.clone(), permission.clone()]).unwrap();
            assert_eq!(entries.len(), 2, "{field}");
            assert_eq!(entries["pre"]["denied"], false, "{field}");
            assert_eq!(entries["pre"]["provenance"], pre["provenance"]);
            assert_eq!(entries["permission"]["denied"], true, "{field}");
            assert_eq!(
                entries["permission"]["provenance"],
                permission["provenance"]
            );
        }
    }

    #[test]
    fn decision_filter_selects_policy_decisions_and_intersects_other_filters() {
        let entry = |id: &str, outcome: &str, code: &str| {
            let mut event = decision(id, "PreToolUse", &json!(id), outcome);
            event["details"]["code"] = json!(code);
            event
        };
        let mut native = entry("native", "ask", "approval-required");
        native["details"]["evaluation"] = json!({"evaluation":{"decision":"ask"}});
        let mut other = entry("other-agent", "ask", "approval-required");
        other["provenance"]["agent"] = json!("claude");
        let issued = json!({"kind":"run_grant_issued","links":{"request_id":"approved"}});
        let rows = request_entries(&[
            entry("allowed", "allow", "policy-allow"),
            entry("denied", "deny", "policy-deny"),
            entry("rewrite", "ask", "request-rewrite"),
            entry("host", "ask", "host-policy"),
            entry("approved", "ask", "approval-required"),
            issued,
            native,
            other,
        ])
        .unwrap();
        let selected = |args: Value| {
            let query = Query::parse(&args).unwrap();
            rows.iter()
                .filter(|(_, row)| query.matches(row))
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            selected(json!({"decision":"ask"})),
            ["approved", "host", "native", "other-agent", "rewrite"]
        );
        assert_eq!(selected(json!({"decision":"deny"})), ["denied"]);
        assert_eq!(selected(json!({"decision":"allow"})), ["allowed"]);
        assert_eq!(
            selected(json!({"decision":"ask","agent":"claude"})),
            ["other-agent"]
        );
        assert_eq!(
            selected(json!({"decision":"ask","approved":true})),
            ["approved"]
        );
        assert_eq!(
            selected(json!({"decision":"ask","session_id":"other"})),
            [] as [&str; 0]
        );
        assert!(matches!(
            Query::parse(&json!({"decision":"maybe"})),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn agent_filter_matches_the_recorded_agent_id() {
        let row = |agent: &str| json!({"provenance":{"agent":agent}});
        assert!(agent_matches(&row("claude"), "claude"));
        assert!(!agent_matches(&row("codex"), "claude"));
        // Agent IDs have one spelling; other names are not aliases.
        assert!(!agent_matches(&row("claude"), "claude-code"));
        assert!(agent_matches(&row("codex"), "codex"));
        assert!(agent_matches(&row("acme-agent"), "acme-agent"));
        assert!(!agent_matches(&row("acme-agent"), "claude"));
        assert!(!agent_matches(&json!({"provenance":null}), "claude"));
    }

    #[test]
    fn sequential_identical_commands_without_a_mapping_remain_separate() {
        let entries = request_entries(&[
            decision("pre", "PreToolUse", &json!("acme-call"), "ask"),
            decision("permission", "PermissionRequest", &Value::Null, "deny"),
        ])
        .unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries["pre"]["denied"], false);
        assert_eq!(entries["permission"]["denied"], true);
    }

    #[test]
    fn retained_request_links_join_decisions_grants_and_completions() {
        let pre = decision("request", "PreToolUse", &json!("acme-call"), "ask");
        let permission = decision("request", "PermissionRequest", &Value::Null, "allow");
        let grant = json!({"kind":"run_grant_issued","links":{"request_id":"request"}});
        let completion = json!({"kind":"completion","links":{"request_id":"request"},
            "details":{"status":"completed","exit_code":0}});
        let entries =
            request_entries(&[pre.clone(), permission, grant, completion.clone()]).unwrap();
        assert_eq!(entries.len(), 1);
        let entry = &entries["request"];
        assert_eq!(entry["observations"].as_array().unwrap().len(), 4);
        assert_eq!(entry["evaluation"], pre["details"]["evaluation"]);
        assert_eq!(entry["approved"], true);
        assert_eq!(entry["denied"], false);
        assert_eq!(entry["outcome"], completion["details"]);
    }

    #[test]
    fn revoking_a_grant_stays_approved_while_rejecting_a_pending_request_denies() {
        for owner in ["read", "run"] {
            let ask = |id| decision(id, "PreToolUse", &json!(id), "ask");
            let event = |kind: &str, id: &str, approval: Value| {
                json!({"kind":format!("{owner}_grant_{kind}"),
                    "links":{"request_id":id,"approval_id":approval}})
            };
            let entries = request_entries(&[
                ask("granted"),
                event("issued", "granted", json!("approval-acme")),
                event("revoked", "granted", json!("approval-acme")),
                ask("rejected"),
                event("revoked", "rejected", Value::Null),
            ])
            .unwrap();
            assert_eq!(entries["granted"]["approved"], true, "{owner}");
            assert_eq!(entries["granted"]["denied"], false, "{owner}");
            assert_eq!(entries["rejected"]["approved"], false, "{owner}");
            assert_eq!(entries["rejected"]["denied"], true, "{owner}");
        }
    }

    #[test]
    fn bounded_entry_preserves_the_original_decision_and_latest_observed_outcome() {
        let mut row = json!({"entry_id":"acme-request","evaluation":{"decision":"ask","revision":"acme","matches":"x".repeat(9000)},"request":{"original_input":"x".repeat(9000)},"command":"acme read","outcome":{"status":"failed","exit_code":7,"evidence":"observed","command":"x".repeat(9000)},"provenance":{"agent":"acme"},"observations":[{"details":"x".repeat(9000)},{"details":"x".repeat(9000)}]});
        bound_entry(&mut row);
        assert!(row.to_string().len() <= 8192);
        assert_eq!(row["evaluation"]["decision"], "ask");
        assert_eq!(row["outcome"]["status"], "failed");
        assert_eq!(row["outcome"]["exit_code"], 7);
        assert_eq!(row["truncated"], true);
        assert!(
            row["missing"]
                .as_array()
                .unwrap()
                .contains(&json!("complete_input"))
        );
    }
}
