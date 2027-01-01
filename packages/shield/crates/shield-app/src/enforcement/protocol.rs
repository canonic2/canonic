//! Owns strict normalized host input, bounded text-read binding and gate transport.
use super::{AgentAccess, Error, handoff, nested_project, read_text::Binding};
use crate::agent_message::receipt_diagnostics;
use crate::failure_cause::{Cause, Stage};
use crate::review::observations::{self, Host};
use crate::{
    agents::{
        Event,
        hub_tool_decisions::{self, Hub},
    },
    policy,
    review::Error as ReviewError,
    runtime::{Error as RuntimeError, Project},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, io::Read, path::Path, process::ExitCode, sync::Arc};

const MAX_INPUT: usize = 65_536;

/// Trusted adapter capability for this invocation, never selected by normalized input.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeApproval {
    Prompt,
    Fallback,
    ExistingPrompt,
    // The host can decide an Ask automatically. Pending Asks need Shield review.
    ShieldReview,
}

#[derive(Clone, Copy)]
pub(crate) struct NativeContext<'a> {
    pub integration: &'a str,
    /// Phase derived by the adapter from the validated vendor callback.
    pub event: Event,
    pub approval: NativeApproval,
    /// The conversation's mode, read by shared hook dispatch from per-user
    /// state, never from tool input.
    pub session_mode: crate::review::session_modes::Mode,
    pub context_complete: bool,
    pub working_files: Option<&'a crate::location::WorkingFiles>,
}
mod mcp;
mod native_gate;
pub(crate) use native_gate::disabled as disabled_protection;
pub(crate) use native_gate::git_scope_check;
pub(crate) use native_gate::mandatory_read_allowed;
pub(crate) use native_gate::{Protected, preview as preview_protection};

#[cfg(test)]
mod tests;

#[cfg(test)]
type NativeBoundaryHook = Box<dyn FnOnce()>;
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeBoundaryPoint {
    BeforeAuthority,
    BeforeDisposition,
}
#[cfg(test)]
thread_local! {
    static NATIVE_BOUNDARY: std::cell::RefCell<Option<(NativeBoundaryPoint, NativeBoundaryHook)>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
pub(crate) struct NativeBoundary;
#[cfg(test)]
impl Drop for NativeBoundary {
    fn drop(&mut self) {
        NATIVE_BOUNDARY.with(|slot| drop(slot.borrow_mut().take()));
    }
}
#[cfg(test)]
pub(crate) fn before_native_authority(callback: impl FnOnce() + 'static) -> NativeBoundary {
    at_native_boundary(NativeBoundaryPoint::BeforeAuthority, callback)
}
#[cfg(test)]
pub(crate) fn at_native_boundary(
    point: NativeBoundaryPoint,
    callback: impl FnOnce() + 'static,
) -> NativeBoundary {
    NATIVE_BOUNDARY.with(|slot| {
        *slot.borrow_mut() = Some((point, Box::new(callback)));
    });
    NativeBoundary
}
#[cfg(test)]
pub(crate) fn reach_native_boundary(point: NativeBoundaryPoint) {
    let scheduled = NATIVE_BOUNDARY.with(|slot| {
        slot.borrow_mut()
            .take_if(|(scheduled, _)| *scheduled == point)
    });
    if let Some((_, callback)) = scheduled {
        callback();
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    protocol_version: u8,
    request_id: String,
    expected_project_id: Option<String>,
    cwd: String,
    /// Host-reported working folder kept for history provenance when the hook
    /// settled a deleted folder onto an existing one for evaluation.
    #[serde(skip)]
    history_cwd: Option<String>,
    operation: Operation,
    host: Option<Host>,
    approval_request_id: Option<String>,
}

/// Native envelopes are built internally from vendor fields the adapter already
/// bounded (shell source to 64 KiB); JSON escaping may enlarge that source, so
/// their envelope bound matches the normalized input bound instead of stdin's.
const MAX_NATIVE_INPUT: usize = 262_144;

impl Input {
    fn parse(bytes: &[u8], limit: usize, history_cwd: Option<&str>) -> Option<Self> {
        if bytes.len() > limit || history_cwd.is_some_and(|cwd| !Self::valid_cwd(cwd)) {
            return None;
        }
        let mut input: Self = serde_json::from_slice(bytes).ok()?;
        let valid = matches!(input.protocol_version, 1 | 2)
            && !input.request_id.is_empty()
            && input.request_id.len() <= 128
            && !input.request_id.contains('\0')
            && Self::valid_cwd(&input.cwd)
            && input.host.as_ref().is_none_or(Host::valid)
            && input.operation.valid_window()
            && input
                .approval_request_id
                .as_ref()
                .is_none_or(|s| !s.is_empty() && s.len() <= 128 && !s.contains('\0'));
        if !valid {
            return None;
        }
        input.history_cwd = history_cwd.map(str::to_owned);
        Some(input)
    }

    fn valid_cwd(cwd: &str) -> bool {
        cwd.len() <= 4096 && !cwd.contains('\0')
    }

    fn history_cwd(&self) -> &str {
        self.history_cwd.as_deref().unwrap_or(&self.cwd)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Operation {
    Mcp {
        alias: String,
        tool: String,
        arguments: Value,
    },
    Register,
    ReadText {
        path: String,
        offset: Option<u64>,
        limit: Option<u64>,
    },
    Unsupported {
        name: String,
    },
    /// A host file tool's typed effect: a write to one path, or a read of a file
    /// or of the existing entries below a directory.
    File {
        action: FileAction,
        path: String,
        recursive: bool,
        /// How a recursive read selects the entries below `path`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        search: Option<Search>,
    },
    Shell {
        source: String,
        dialect: crate::shell::Dialect,
        #[serde(default)]
        dialect_version: Option<String>,
    },
    /// A host web tool: a search for a query, or a GET of one URL.
    Web {
        action: WebAction,
        query: Option<String>,
        url: Option<String>,
    },
    Completion {
        delivery_id: String,
        request_id: Option<String>,
        status: String,
        operation: Box<Operation>,
    },
}
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum FileAction {
    Read,
    Write,
    Remove,
}
/// A recursive read's selection: a names-only listing or a content search, and
/// the globs and file types that choose its entries. The native gate checks it
/// as the ripgrep walk it performs.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Search {
    names_only: bool,
    globs: Vec<String>,
    types: Vec<String>,
}
impl Search {
    fn valid(&self) -> bool {
        self.globs.len() <= 16
            && self.types.len() <= 16
            && self
                .globs
                .iter()
                .chain(&self.types)
                .all(|s| !s.is_empty() && s.len() <= 4096 && !s.contains('\0'))
    }
}
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum WebAction {
    Search,
    Fetch,
}
impl Operation {
    fn valid_window(&self) -> bool {
        match self {
            Self::Mcp {
                alias,
                tool,
                arguments,
            } => {
                crate::mcp_connections::valid_name(alias)
                    && !tool.is_empty()
                    && tool.len() <= 128
                    && arguments.is_object()
            }
            Self::ReadText { offset, limit, .. } => [offset, limit]
                .into_iter()
                .all(|n| n.is_none_or(|n| n > 0 && n <= 1_000_000)),
            Self::File {
                path,
                recursive,
                search,
                ..
            } => {
                Path::new(path).is_absolute()
                    && path.len() <= 4096
                    && !path.contains('\0')
                    && search.as_ref().is_none_or(|s| *recursive && s.valid())
            }
            Self::Web { action, query, url } => {
                let bounded = |s: &String| !s.is_empty() && s.len() <= 8192 && !s.contains('\0');
                match action {
                    WebAction::Search => query.as_ref().is_some_and(bounded) && url.is_none(),
                    WebAction::Fetch => url.as_ref().is_some_and(bounded) && query.is_none(),
                }
            }
            _ => true,
        }
    }
}

pub(crate) fn run(root: &Path) -> ExitCode {
    let mut bytes = Vec::new();
    let result = std::io::stdin()
        .lock()
        .take((MAX_INPUT + 1) as u64)
        .read_to_end(&mut bytes);
    let (value, code) = if result.is_ok() {
        evaluate(root, &bytes)
    } else {
        (failure(None, "input-read"), 2)
    };
    println!("{value}");
    ExitCode::from(code)
}

pub(crate) fn evaluate(root: &Path, bytes: &[u8]) -> (Value, u8) {
    let outcome = evaluate_with_original(root, bytes, None, None, None, None, &|_| {});
    (outcome.receipt, outcome.code)
}

/// Native callers must retain this authority through final vendor disposition;
/// it is never serialized into the host response or accepted from host input.
#[must_use = "retain native authority through final vendor disposition"]
pub(crate) struct NativeOutcome {
    pub(crate) receipt: Value,
    pub(crate) code: u8,
    pub(crate) authority: Option<crate::review::runtime::consumer::NativeAuthority>,
    pub(crate) pending_history: Option<PendingNativeHistory>,
}

/// A candidate allowance is published after handoff. An earlier decision can
/// receive a final observation if authority revalidation refuses the call.
pub(crate) struct PendingNativeHistory {
    project_id: String,
    cwd: String,
    host: Host,
    details: Value,
    recorded_request: Option<String>,
}

impl PendingNativeHistory {
    pub(crate) fn record(
        mut self,
        root: &Path,
        blocked: Option<&Refusal>,
        wait_for_history: bool,
        stage: &dyn Fn(&'static str),
    ) -> Option<Value> {
        if self.recorded_request.is_some()
            && blocked.is_none_or(|refusal| refusal.code == "native-batch-blocked")
        {
            return None;
        }
        stage("history_start");
        if let Some(refusal) = blocked {
            self.details["host_decision"] = json!("deny");
            self.details["disposition"] = json!("blocked");
            self.details["code"] = json!(refusal.code);
            self.details["authorization"] = Value::Null;
            if refusal.code != "native-batch-blocked" {
                self.details["refusal"] = json!({"message":refusal.diagnostic()});
            }
        }
        let record = if wait_for_history {
            observations::settled_decision
        } else {
            observations::decision
        };
        let result = observations::context(root, &self.project_id, &self.cwd, &self.host).and_then(
            |context| match self.recorded_request {
                Some(id) => observations::native_handoff_refusal(
                    &context,
                    &id,
                    self.details,
                    wait_for_history,
                ),
                None => record(&context, self.details),
            },
        );
        let receipt = history_receipt(result, stage);
        stage("history_ready");
        Some(receipt)
    }
}

/// One project-bound snapshot shared by host classification and evaluation.
pub(crate) struct Prepared {
    project: Project,
    snapshot: crate::runtime::Snapshot,
    mcp: Option<Arc<PreparedMcp>>,
}

pub(crate) type PreparedResult = Result<Prepared, PreparationError>;

pub(crate) enum PreparationError {
    Load(RuntimeError),
    Refused(Refusal),
}

pub(crate) struct PreparedMcp {
    namespace: String,
    alias: String,
    resolved: Arc<policy::resolution::compiled::ResolvedMcp>,
    project_resolved: Option<policy::resolution::compiled::ResolvedMcp>,
    binding: McpBinding,
    /// Hub's decision for the tool this request calls, when Hub handed one.
    hub: Option<Hub>,
}

enum McpBinding {
    Managed(crate::mcp_connections::Transport),
    Observed(crate::agents::McpObservation),
}

impl Prepared {
    pub(crate) fn explicit_access(&self) -> bool {
        self.snapshot.explicit_access()
    }

    pub(crate) fn apply_native_session(
        &mut self,
        agent: &str,
        session: &str,
    ) -> Result<(), crate::review::Error> {
        self.snapshot.apply_native_session(agent, session)
    }

    pub(crate) fn load(root: &Path, stage: &dyn Fn(&'static str)) -> PreparedResult {
        stage("snapshot_load_start");
        let project = Project::open(root).map_err(PreparationError::Load)?;
        let snapshot = project.snapshot().map_err(PreparationError::Load)?;
        stage("snapshot_load_ready");
        Ok(Self {
            project,
            snapshot,
            mcp: None,
        })
    }
}

/// Native hook input was bounded and parsed by the vendor boundary. Retain its
/// arguments without duplicating shell source in the bounded normalized envelope.
pub(crate) fn evaluate_native_guarded(
    root: &Path,
    bytes: &[u8],
    original: &Value,
    native: NativeContext<'_>,
    prepared: Option<PreparedResult>,
    history_cwd: Option<&str>,
    stage: &dyn Fn(&'static str),
) -> NativeOutcome {
    evaluate_with_original(
        root,
        bytes,
        Some(original),
        Some(native),
        prepared,
        history_cwd,
        stage,
    )
}

#[cfg(test)]
pub(crate) fn evaluate_native(
    root: &Path,
    bytes: &[u8],
    original: &Value,
    native: NativeContext<'_>,
    prepared: Option<Prepared>,
    stage: &dyn Fn(&'static str),
) -> (Value, u8) {
    let mut outcome =
        evaluate_native_guarded(root, bytes, original, native, prepared.map(Ok), None, stage);
    drop(outcome.authority);
    if let Some(history) = outcome.pending_history
        && let Some(recorded) = history.record(root, None, true, stage)
    {
        outcome.receipt["history"] = recorded;
    }
    (outcome.receipt, outcome.code)
}

fn evaluate_with_original(
    root: &Path,
    bytes: &[u8],
    original: Option<&Value>,
    native: Option<NativeContext<'_>>,
    prepared: Option<PreparedResult>,
    history_cwd: Option<&str>,
    stage: &dyn Fn(&'static str),
) -> NativeOutcome {
    let input = Input::parse(
        bytes,
        native.map_or(MAX_INPUT, |_| MAX_NATIVE_INPUT),
        history_cwd,
    );
    let mut source = None;
    stage("policy_evaluation_start");
    let (mut value, mut code) = match &input {
        None => (failure(None, "invalid-input"), 2),
        Some(parsed) => completion_response(parsed, native.map(|context| context.event))
            .unwrap_or_else(|| {
                evaluate_inner(root, parsed, original, native, prepared, stage, &mut source)
            }),
    };
    stage("policy_evaluation_ready");
    #[cfg(test)]
    if native.is_some() && code == 0 {
        reach_native_boundary(NativeBoundaryPoint::BeforeAuthority);
    }
    let authority = if native.is_some()
        && code == 0
        && value["policy_unavailable"] != true
        && input
            .as_ref()
            .is_some_and(|input| !matches!(input.operation, Operation::Completion { .. }))
    {
        let checked = source
            .as_ref()
            .ok_or(crate::review::Error::StaleSnapshot)
            .and_then(|source| source.acquire(root));
        match checked {
            Ok(authority) => Some(authority),
            Err(error) => {
                replace_with_failure(
                    &mut value,
                    native_authority_failure(error)
                        .receipt(input.as_ref().map(|input| input.request_id.as_str())),
                );
                code = 2;
                None
            }
        }
    } else {
        None
    };
    if let (Some(agent), Some(input)) = (native, input.as_ref())
        && !matches!(input.operation, Operation::Completion { .. })
        && code == 0
        && let Err(refusal) =
            native_gate::resolve(root, agent, source.as_ref(), authority.as_ref(), &mut value)
    {
        let failed = match value["diagnostics"]["message"].as_str() {
            // A brief lock can be retried; any other failure leaves the
            // invalid policy files as the problem the agent must report.
            Some(message)
                if value["policy_unavailable"] == true && refusal.code != "runtime-busy" =>
            {
                invalid_policy_failure(Some(&input.request_id), message, &refusal)
            }
            _ => refusal.receipt(Some(&input.request_id)),
        };
        replace_with_failure(&mut value, failed);
        code = 2;
    }
    stage("native_handoff_ready");
    if code == 0
        && let Some(input) = &input
        && authority.is_some()
    {
        capture_explicit_session(root, input, source.as_ref(), &mut value);
    }
    if let (Some(_), Some(input)) = (native, input.as_ref())
        && matches!(input.operation, Operation::Shell { .. })
        && code == 0
        && !source
            .as_ref()
            .is_some_and(crate::review::runtime::consumer::NativeSource::explicit_access)
        && value["policy_unavailable"] != true
    {
        handoff_shell_session_grant(root, input, original, &mut value, &mut code);
    }
    let (receipt, pending_history) =
        finish_response(root, input.as_ref(), original, native, value, code, stage);
    NativeOutcome {
        receipt,
        code,
        authority,
        pending_history,
    }
}

fn handoff_shell_session_grant(
    root: &Path,
    input: &Input,
    original: Option<&Value>,
    value: &mut Value,
    code: &mut u8,
) {
    let Some(host) = &input.host else {
        return;
    };
    // A confirmed fallback can independently allow a policy Ask.
    let independently_allowed = value["disposition"] == "allowed";
    let result = observations::context(
        root,
        input.expected_project_id.as_deref().unwrap_or_default(),
        &input.cwd,
        host,
    )
    .and_then(|context| crate::review::session_grants::handoff(&context, value, original));
    if let Err(error) = result
        && !independently_allowed
    {
        replace_with_failure(
            value,
            review_failure(Stage::SessionGrant, &error).receipt(Some(&input.request_id)),
        );
        *code = 2;
    }
}

fn replace_with_failure(value: &mut Value, mut failed: Value) {
    if let Some(observed) = value.get_mut("_observation") {
        failed["_observation"] = observed.take();
    }
    *value = failed;
}

fn capture_explicit_session(
    root: &Path,
    input: &Input,
    source: Option<&crate::review::runtime::consumer::NativeSource>,
    value: &mut Value,
) {
    if let Some(source) = source.filter(|source| source.explicit_access())
        && let Some(host) = &input.host
        && let Some(reference) = source.session_reference().map(str::to_owned).or_else(|| {
            let context = observations::context(
                root,
                input.expected_project_id.as_deref().unwrap_or_default(),
                &input.cwd,
                host,
            )
            .ok()?;
            crate::review::session_grants::capture_reference(&context)
                .ok()
                .flatten()
        })
    {
        value["session_context"] = json!({
            "session_ref": reference, "consumer": host.agent,
            "offer_hint": false, "policy_grant": true,
        });
    }
}

fn take_observation(value: &mut Value, native: bool) -> Value {
    let Some(fields) = value.as_object_mut() else {
        return Value::Null;
    };
    for field in [
        "_shell_analysis",
        "_project_policy_decision",
        "_codex_covered",
        "_outside_grant_boundary",
        "_file_targets",
        "_file_access",
        "_file_search",
    ] {
        fields.remove(field);
    }
    if !native {
        fields.remove("_mcp_binding");
        fields.remove("_answers_prompt");
    }
    fields.remove("_observation").unwrap_or(Value::Null)
}

/// Protocol disposition is fixed before optional evidence and wire projection.
/// The native owner retains trust through its later exact-grant/vendor callback.
fn finish_response(
    root: &Path,
    input: Option<&Input>,
    original: Option<&Value>,
    native: Option<NativeContext<'_>>,
    mut value: Value,
    code: u8,
    stage: &dyn Fn(&'static str),
) -> (Value, Option<PendingNativeHistory>) {
    let observed = take_observation(&mut value, native.is_some());
    let explanation = if code == 0 {
        observed["evaluation"]
            .get("explanation")
            .unwrap_or(&observed["evaluation"]["evaluation"])
    } else {
        &Value::Null
    };
    // A failure keeps the message it was given, such as its stage and cause,
    // even when a policy evaluation preceded it.
    let failure_message = value["diagnostics"]["message"].take();
    value["diagnostics"] = receipt_diagnostics(explanation, native.is_none());
    if (code != 0 || value["diagnostics"]["message"].is_null()) && failure_message.is_string() {
        value["diagnostics"]["message"] = safe_failure_message(failure_message);
    }
    crate::evidence::redact(&mut value["diagnostics"]);
    // Finalize analyzer rewrite refusals before publication, so history records
    // the same blocked handoff the native feedback delivers to the host.
    if native.is_some()
        && value["disposition"] != "allowed"
        && matches!(
            value["code"].as_str(),
            Some("approval-required" | "policy-deny")
        )
        && (value["code"] == "policy-deny"
            || native.is_some_and(|context| context.approval != NativeApproval::ExistingPrompt))
        && crate::agent_message::rewrite_detail(&value["diagnostics"]).is_some()
    {
        value["decision"] = json!("deny");
        value["code"] = json!("request-rewrite");
        value["disposition"] = json!("blocked");
    }
    if value.get("approval").is_none() {
        value["approval"] = json!({"request_id":null,"status":"none","approval_id":null});
    }
    let mut pending_history = input.and_then(|input| {
        (native.is_some()
            && value["disposition"] == "allowed"
            && !matches!(
                input.operation,
                Operation::Completion { .. } | Operation::Register
            ))
        .then_some(())?;
        Some(PendingNativeHistory {
            project_id: input.expected_project_id.clone()?,
            cwd: input.history_cwd().to_owned(),
            host: input.host.clone()?,
            details: decision_details(input, &value, &observed, original, false),
            recorded_request: None,
        })
    });
    if pending_history.is_none() {
        stage("history_start");
    }
    value["history"] = match input {
        _ if pending_history.is_some() => {
            json!({"status":"pending","request_id":null,"event_id":null})
        }
        Some(input) if input.host.is_some() && !matches!(input.operation, Operation::Register) => {
            let result = if matches!(input.operation, Operation::Completion { .. }) && code != 0 {
                Err(crate::review::Error::Invalid("invalid completion"))
            } else {
                record(root, input, native.is_some(), || {
                    decision_details(input, &value, &observed, original, code != 0)
                })
            };
            history_receipt(result, stage)
        }
        _ => json!({"status":"not-requested","request_id":null,"event_id":null}),
    };
    project_wire_receipt(root, input, native.is_none(), &mut value);
    if pending_history.is_none() {
        stage("history_ready");
    }
    if pending_history.is_none()
        && native.is_some()
        && code == 0
        && value["policy_unavailable"] != true
        && let Some(request) = value["history"]["request_id"].as_str()
        && let Some(input) = input
        && let (Some(project_id), Some(host)) = (&input.expected_project_id, &input.host)
        && !matches!(
            input.operation,
            Operation::Completion { .. } | Operation::Register
        )
    {
        pending_history = Some(PendingNativeHistory {
            project_id: project_id.clone(),
            cwd: input.history_cwd().to_owned(),
            host: host.clone(),
            details: json!({}),
            recorded_request: Some(request.into()),
        });
    }
    (value, pending_history)
}

fn project_wire_receipt(root: &Path, input: Option<&Input>, sdk: bool, value: &mut Value) {
    let legacy_receipt = sdk
        && input
            .is_some_and(|input| input.protocol_version == 1 && uses_legacy_receipt(root, input));
    // The SDK's shipped receipt validators have closed code inventories.
    // History and native feedback keep the precise code.
    if sdk {
        match value["code"].as_str() {
            Some("policy-changed") => {
                value["code"] = json!("handoff-failed");
                value["diagnostics"]["message"] =
                    json!(format!("(policy-changed) {}", Refusal::POLICY_CHANGED));
            }
            Some("policy-files-invalid") => value["code"] = json!("runtime-unavailable"),
            Some("runtime-busy" | "compiled-cache-unavailable") if legacy_receipt => {
                value["code"] = json!("runtime-unavailable");
            }
            _ => {}
        }
    }
    if let Some(input) = input.filter(|input| input.protocol_version == 2) {
        value["protocol_version"] = json!(2);
        let reported = match &input.operation {
            Operation::Completion { request_id, .. } => Some(request_id.as_deref()),
            _ => None,
        };
        value["history"]["correlation"] = json!(if reported.is_some() {
            "deferred"
        } else {
            "not-applicable"
        });
        value["history"]["reported_request_id"] = json!(reported.flatten());
    } else if sdk && let Some(identity) = value.get_mut("identity").and_then(Value::as_object_mut) {
        // SDK v1 has a closed six-field identity. Trust still participates in
        // core handoff checks; its new revision token belongs to the v2 wire.
        identity.remove("registry_revision");
    }
    if legacy_receipt && let Some(fields) = value.as_object_mut() {
        // The installed mod validates exactly the original eight fields. This
        // changes only wire representation after policy, grants and history.
        fields.remove("diagnostics");
    }
}

fn safe_failure_message(mut message: Value) -> Value {
    crate::evidence::redact(&mut message);
    if let Value::String(text) = &mut message {
        *text = text.replace(char::is_control, " ");
        let max = crate::agent_message::MAX_MESSAGE;
        if text.len() > max {
            text.truncate(text.floor_char_boundary(max - 3));
            text.push_str("...");
        }
    }
    message
}

fn history_receipt(
    result: Result<Value, crate::review::Error>,
    stage: &dyn Fn(&'static str),
) -> Value {
    result.unwrap_or_else(|error| {
        // Preserve a bounded diagnostic category, never OS text or paths.
        stage(match error {
            crate::review::Error::Locked => "history_failed_busy",
            crate::review::Error::Io(_) => "history_failed_io",
            crate::review::Error::Invalid(_) => "history_failed_invalid",
            _ => "history_failed_unavailable",
        });
        json!({"status":"failed","request_id":null,"event_id":null})
    })
}

fn uses_legacy_receipt(root: &Path, input: &Input) -> bool {
    (input
        .host
        .as_ref()
        .is_some_and(|host| host.agent == "claude-mod")
        || (input.host.is_none()
            && matches!(input.operation, Operation::Register)
            && input
                .request_id
                .strip_prefix("register-")
                .and_then(|sequence| sequence.parse::<u64>().ok())
                .is_some_and(|sequence| sequence > 0)))
        && crate::review::integrations::has_legacy_interceptor(root)
}

fn record(
    root: &Path,
    input: &Input,
    native: bool,
    build_details: impl FnOnce() -> Value,
) -> Result<Value, crate::review::Error> {
    let id = input
        .expected_project_id
        .as_deref()
        .ok_or(crate::review::Error::Invalid(
            "observation registration missing",
        ))?;
    let host = input.host.as_ref().expect("caller checked host");
    let context = observations::context(root, id, input.history_cwd(), host)?;
    if let Operation::Completion {
        delivery_id,
        request_id,
        status,
        operation,
    } = &input.operation
    {
        let complete = if native && matches!(operation.as_ref(), Operation::Mcp { .. }) {
            observations::native_mcp_completion
        } else {
            observations::completion
        };
        return complete(
            &context,
            &crate::review::EventInput {
                delivery_id: delivery_id.clone(),
                request_id: request_id.clone(),
                status: status.clone(),
            },
            &json!(operation),
        );
    }
    observations::decision(&context, build_details())
}

fn decision_details(
    input: &Input,
    value: &Value,
    observed: &Value,
    original: Option<&Value>,
    failed: bool,
) -> Value {
    let policy = observed["evaluation"]["decision"].clone();
    let host_decision = match value["disposition"].as_str() {
        Some("allowed") => json!("allow"),
        Some("blocked") => json!("deny"),
        Some("approval_required") => json!("ask"),
        _ => value["decision"].clone(),
    };
    // An unverified binding may carry data from a server outside policy.
    // Retain attribution and the refusal without retaining that input.
    let (operation, original) =
        if failed && matches!(input.operation, Operation::Mcp { .. }) && observed.is_null() {
            (json!({"kind":"mcp"}), None)
        } else {
            (json!(input.operation), original)
        };
    let mut details = json!({"operation":operation,"original_input":original,"request":observed["request"],
        "evaluation":observed["evaluation"],"policy_revision":value["identity"]["policy_revision"],
        "activation_id":value["identity"]["activation_id"],"candidate_digest":value["identity"]["candidate_digest"],
        "decision":policy,"host_decision":host_decision,"disposition":value["disposition"],"mode":value["mode"],"mode_reason":value["mode_reason"],"integration":value["integration"],"mcp_match":value["mcp_match"],"host_context_complete":value["host_context_complete"],"code":value["code"],"approval":value["approval"],"authorization":value["authorization"],"agent_review":value["agent_review"],"execution":"unobserved"});
    if value["code"] == "policy-deny"
        && value["outside_path"]["path"].is_null()
        && let Some(check) = crate::agent_message::unverified(&value["diagnostics"])
    {
        // Keep the decisive predicate even if storage drops the full evaluation.
        details["verification"] = json!({
            "code":check["code"], "predicate_path":check["predicate_path"],
            "operation_ref":check["operation_ref"], "rule_ref":check["rule_ref"],
            "resource_code":check["evidence"]["resource"]["code"],
            "recovery":crate::agent_message::resource_failure(&value["diagnostics"]),
            "approval_route":"No one-call or folder approval can supply missing evidence."
        });
        let evaluation = &mut details["evaluation"];
        for key in ["explanation", "evaluation"] {
            if let Some(fields) = evaluation.get_mut(key).and_then(Value::as_object_mut) {
                fields.remove("guidance");
            }
        }
    }
    if failed {
        details["disposition"] = json!("blocked");
    }
    if failed || (value["policy_unavailable"] == true && value["disposition"] == "blocked") {
        details["refusal"] = json!({"message":value["diagnostics"]["message"]});
    }
    details
}

fn completion_response(input: &Input, native_event: Option<Event>) -> Option<(Value, u8)> {
    let Operation::Completion {
        status, operation, ..
    } = &input.operation
    else {
        return None;
    };
    let valid_read = match operation.as_ref() {
        Operation::ReadText {
            path,
            offset,
            limit,
        } => {
            Path::new(path).is_absolute()
                && path.len() <= 4096
                && !path.contains('\0')
                && [offset, limit]
                    .into_iter()
                    .all(|n| n.is_none_or(|n| n > 0 && n <= 1_000_000))
        }
        Operation::Shell { source, .. } => {
            !source.is_empty() && source.len() <= MAX_INPUT && !source.contains('\0')
        }
        file @ Operation::File { .. } => file.valid_window(),
        web @ Operation::Web { .. } => web.valid_window(),
        mcp @ Operation::Mcp { .. } => mcp.valid_window(),
        _ => false,
    };
    let valid_event = input.host.as_ref().is_some_and(|host| {
        // Native phases are trusted adapter context. Unwrapped SDK requests
        // continue to supply only the versioned protocol's event names.
        let event = native_event.or(match host.event.as_str() {
            "PostToolUse" => Some(Event::Completed),
            "PostToolUseFailure" => Some(Event::Failed),
            _ => None,
        });
        matches!(
            (event, status.as_str()),
            (Some(Event::Completed), "completed" | "unknown")
                | (Some(Event::Failed), "failed" | "cancelled")
        )
    });
    Some(if valid_read && valid_event {
        (
            json!({"protocol_version":1,"request_id":input.request_id,"decision":"deny",
            "code":"completion-observed","identity":null,"operation":null}),
            0,
        )
    } else {
        (failure(Some(&input.request_id), "invalid-input"), 2)
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "one exhaustive operation dispatch follows a single registered identity and cwd validation"
)]
fn evaluate_inner(
    root: &Path,
    input: &Input,
    original: Option<&Value>,
    native: Option<NativeContext<'_>>,
    prepared: Option<PreparedResult>,
    stage: &dyn Fn(&'static str),
    source: &mut Option<crate::review::runtime::consumer::NativeSource>,
) -> (Value, u8) {
    let id = Some(input.request_id.as_str());
    let mut prepared = match prepared.unwrap_or_else(|| Prepared::load(root, stage)) {
        Ok(prepared) => prepared,
        Err(PreparationError::Load(error)) => {
            if let (RuntimeError::PolicyFiles(message), Some(native)) = (&error, native)
                && !matches!(input.operation, Operation::Mcp { .. })
            {
                return match native_gate::recovery(root, input, native, message) {
                    Ok(value) => (value, 0),
                    // Nothing can authorize this request until the files are
                    // repaired, so the refusal names them, not the later step.
                    Err(cause) => (invalid_policy_failure(id, message, &cause), 2),
                };
            }
            return (
                runtime_failure("runtime-unavailable", Stage::RuntimeLoad, &error).receipt(id),
                2,
            );
        }
        Err(PreparationError::Refused(refusal)) => return (refusal.receipt(id), 2),
    };
    if !matches!(input.operation, Operation::Register)
        && input.expected_project_id.as_deref() != Some(prepared.snapshot.identity().project_id())
    {
        return (failure(id, "project-changed"), 2);
    }
    if let (Some(native), Some(host)) = (native, input.host.as_ref())
        && native.integration == host.agent
        && let Some(session) = host.session_id.as_deref()
        && let Err(error) = prepared.apply_native_session(native.integration, session)
    {
        return (session_preparation_failure(error).receipt(id), 2);
    }
    if let (Operation::Mcp { alias, tool, .. }, Some(native)) = (&input.operation, native)
        && prepared.mcp.is_none()
    {
        match prepared.prepare_mcp(root, Path::new(&input.cwd), native.integration, alias, tool) {
            Ok(true) => {}
            Ok(false) => return (failure(id, "unsupported-operation"), 0),
            Err(error) => return (mcp_binding_failure(&error).receipt(id), 2),
        }
    }
    let Prepared {
        project,
        mut snapshot,
        mcp,
    } = prepared;
    if native.is_some() {
        match snapshot.native_source() {
            Ok(proof) => *source = Some(proof),
            Err(error) => return (native_authority_failure(error.into()).receipt(id), 2),
        }
    }
    snapshot.observe_working_files(native.and_then(|n| n.working_files));
    let identity = snapshot.identity();
    let metadata = json!(identity);
    let response = |code: &str, decision: &str, operation: Option<&Operation>| {
        json!({"protocol_version":1,"request_id":input.request_id,"decision":decision,
            "code":code,"identity":metadata,"operation":operation})
    };
    let root = Path::new(identity.project_root());
    if !Path::new(&input.cwd).is_absolute() {
        return (Refusal::from("invalid-context").receipt(id), 2);
    }
    let Ok(cwd) = fs::canonicalize(&input.cwd) else {
        return (Refusal::from("invalid-context").receipt(id), 2);
    };
    // Claude reports the same persistent cwd for shell, file, web and MCP
    // tools, and binds MCP servers to the session project. Keep the active
    // launch policy when that cwd is an enrolled descendant.
    let valid_scope = match (native, &input.operation) {
        (
            Some(NativeContext {
                integration: "claude",
                ..
            }),
            Operation::Shell {
                dialect: crate::shell::Dialect::Bash,
                ..
            }
            | Operation::File { .. }
            | Operation::Web { .. }
            | Operation::Mcp { .. },
        ) => cwd.starts_with(root),
        _ => owns_context(root, &cwd),
    };
    // Shell programs can write relative to their cwd without naming a target.
    // File, web and MCP tools retain their operation-specific policy checks;
    // an MCP server runs in its own folder whatever the agent's cwd.
    let approved_cwd = native.is_some()
        && matches!(
            &input.operation,
            Operation::Shell { .. }
                | Operation::File { .. }
                | Operation::Web { .. }
                | Operation::Mcp { .. }
        )
        && !valid_scope
        && snapshot.allows_external_cwd(&cwd, !matches!(&input.operation, Operation::Shell { .. }));
    if !cwd.is_dir() || !(valid_scope || approved_cwd) || cwd.to_str().is_none() {
        return (Refusal::outside_context(root, &cwd).receipt(id), 2);
    }
    let operation = match &input.operation {
        Operation::Register => return (response("registration", "deny", None), 0),
        Operation::Unsupported { .. } => {
            return (response("unsupported-operation", "deny", None), 0);
        }
        // Shell, file and web decisions rely on the native gate's protected-path
        // and operator-access checks; without native context they fail closed.
        Operation::Shell { .. }
        | Operation::File { .. }
        | Operation::Web { .. }
        | Operation::Mcp { .. }
            if native.is_none() =>
        {
            return (response("unsupported-operation", "deny", None), 0);
        }
        Operation::Completion { .. } => unreachable!(),
        Operation::Mcp { .. } => {
            return evaluate_bound_mcp(
                input,
                &project,
                &snapshot,
                &cwd,
                mcp.as_ref().expect("native MCP prepared"),
                original,
            );
        }
        Operation::Shell {
            source,
            dialect,
            dialect_version,
        } => {
            return evaluate_shell(
                input,
                &project,
                &snapshot,
                &cwd,
                source,
                *dialect,
                dialect_version.as_deref(),
                original,
            );
        }
        Operation::File {
            action,
            path,
            recursive,
            ..
        } => {
            return evaluate_file(
                input, &project, &snapshot, &cwd, *action, path, *recursive, original,
            );
        }
        Operation::Web { action, query, url } => {
            return evaluate_web(
                input,
                &project,
                &snapshot,
                &cwd,
                *action,
                query.as_deref().or(url.as_deref()).unwrap_or_default(),
                original,
            );
        }
        Operation::ReadText {
            path,
            offset,
            limit,
        } => Operation::ReadText {
            path: path.clone(),
            offset: *offset,
            limit: *limit,
        },
    };
    evaluate_read(input, &project, &snapshot, &cwd, &operation, original)
}

/// A descendant directory belongs to this enrollment only until another
/// configured project begins. A copied child cannot inherit the parent's
/// approvals or disabled mode merely because its path has the same prefix.
pub(super) fn owns_context(root: &Path, cwd: &Path) -> bool {
    cwd.starts_with(root) && nested_project::find(root, cwd).is_none()
}

#[expect(
    clippy::too_many_arguments,
    reason = "retains host-reported dialect version with the existing checked shell handoff context"
)]
fn evaluate_shell(
    input: &Input,
    project: &Project,
    snapshot: &crate::runtime::Snapshot,
    cwd: &Path,
    source: &str,
    dialect: crate::shell::Dialect,
    dialect_version: Option<&str>,
    original: Option<&Value>,
) -> (Value, u8) {
    let cwd_text = cwd.to_str().expect("validated cwd");
    let analyze = || snapshot.analyze_shell(source, dialect, dialect_version, cwd_text, original);
    let analysis = match analyze() {
        Ok(analysis) => analysis,
        Err(error) => return invalid_shell_failure(&input.request_id, &error),
    };
    // Decide the submitted command; revalidate the active generation before
    // handing the result to the host. The evidence carries the shell source as
    // the same normalized request the analysis resolved, so its bound is the
    // shell source bound rather than the per-argument argv bound.
    let request = policy::Request {
        executable: "shield-unclassified-request".into(),
        arguments: vec![],
        cwd: cwd_text.into(),
        project: snapshot
            .identity()
            .project_root()
            .to_str()
            .expect("UTF-8 root")
            .into(),
    };
    let resource = crate::review::runtime::consumer::ResourceRequest {
        mcp: None,
        input: policy::resolution::normalized::Input::Shell {
            source: source.into(),
            dialect: json!(dialect).as_str().expect("dialect string").into(),
            dialect_version: dialect_version.map(str::to_owned),
            original_input: original.cloned().unwrap_or_else(|| json!({})),
        },
        context: policy::resolution::normalized::Context {
            cwd: request.cwd.clone(),
            environment: None,
            working_files: None,
        },
    };
    let evidence = match snapshot.evaluate_resource(request, resource) {
        Ok(evidence) => evidence,
        Err(error) => return invalid_shell_failure(&input.request_id, &error),
    };
    let shell_observation = |analysis: &Value| {
        json!({
            "request": evidence.request(),
            "evaluation": {
                "decision": analysis["decision"],
                "coverage": analysis["analysis_coverage"]["coverage"],
                "explanation": analysis["explanation"],
                "policy_revision": snapshot.identity().policy_revision(),
            }
        })
    };
    let handed = project.with_current(&evidence, |_, _| {
        snapshot.time_sensitive().then(analyze).transpose()
    });
    let analysis = match handed {
        Ok(Ok(revalidated)) => revalidated.unwrap_or(analysis),
        failed => {
            let refusal = match failed {
                Err(error) => runtime_failure("handoff-failed", Stage::Handoff, &error),
                // The shell analysis failed when repeated under the current policy.
                _ => Refusal::diagnosed(
                    "handoff-failed",
                    Stage::Handoff,
                    "shell analysis failed during revalidation",
                ),
            };
            return observed_failure(
                &refusal,
                Some(&input.request_id),
                shell_observation(&analysis),
            );
        }
    };
    let (decision, code) = match analysis["decision"].as_str() {
        Some("allow") => ("allow", "policy-allow"),
        Some("deny") => ("deny", "policy-deny"),
        Some("ask") => ("ask", "approval-required"),
        _ => return (failure(Some(&input.request_id), "invalid-decision"), 2),
    };
    let project_decision =
        snapshot.project_shell_decision(source, dialect, dialect_version, cwd, original);
    // Codex runs a command its Shield prefix rule covers without asking. A
    // prefix rules file that differs from this policy may cover any command.
    let codex_covered = !snapshot.explicit_access()
        && decision == "ask"
        && (snapshot.codex_covers(&analysis["analysis_coverage"]["operations"])
            || crate::review::integrations::prefix_rules_drifted(
                snapshot.identity().project_root(),
                snapshot.codex_prefixes(),
            ));
    let mut value = json!({"protocol_version":1,"request_id":input.request_id,"decision":decision,"code":code,
        "identity":snapshot.identity(),"operation":null,"_shell_analysis":analysis["analysis_coverage"],
        "_codex_covered":codex_covered,"_project_policy_decision":project_decision});
    value["_observation"] = shell_observation(&analysis);
    (value, 0)
}

// A host file tool is decided as the typed file request it performs; location
// rules check the path against approved roots and exclusions.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the shell and read entries"
)]
fn evaluate_file(
    input: &Input,
    project: &Project,
    snapshot: &crate::runtime::Snapshot,
    cwd: &Path,
    action: FileAction,
    path: &str,
    recursive: bool,
    original: Option<&Value>,
) -> (Value, u8) {
    let identity = snapshot.identity();
    let id = Some(input.request_id.as_str());
    let (name, sources, destination) = match action {
        FileAction::Read => ("read", vec![path.to_owned()], None),
        FileAction::Write => ("write", vec![], Some(path.to_owned())),
        FileAction::Remove => ("remove", vec![path.to_owned()], None),
    };
    let request = policy::Request {
        executable: format!("shield:file-{name}"),
        arguments: vec![path.to_owned()],
        cwd: cwd.to_str().expect("validated cwd").into(),
        project: identity
            .project_root()
            .to_str()
            .expect("UTF-8 registered root")
            .into(),
    };
    let metadata_search = matches!(&input.operation, Operation::File { search: Some(search), .. }
        if search.names_only);
    let resource = crate::review::runtime::consumer::ResourceRequest {
        mcp: None,
        input: policy::resolution::normalized::Input::File {
            action: name.into(),
            sources,
            destination,
            recursive,
            original_input: original.cloned().unwrap_or_else(|| json!(input.operation)),
        },
        context: policy::resolution::normalized::Context {
            cwd: request.cwd.clone(),
            environment: None,
            working_files: metadata_search.then(|| crate::location::WorkingFiles {
                file_search: crate::location::FileSearch::NamesOnly,
                ..Default::default()
            }),
        },
    };
    let Ok(evidence) = snapshot.evaluate_resource(request, resource) else {
        return (failure(id, "invalid-input"), 2);
    };
    let observation = json!({"request":evidence.request(),"evaluation":evidence.evaluation()});
    let project_decision = evidence.project_decision(None);
    let (decision, code) = match handoff(project, AgentAccess::Ordinary, evidence, |_, _| ()) {
        Ok(()) => ("allow", "policy-allow"),
        Err(Error::Denied) => ("deny", "policy-deny"),
        Err(Error::ApprovalRequired) => ("ask", "approval-required"),
        Err(error) => return observed_failure(&handoff_failure(&error), id, observation),
    };
    let mut value = json!({"protocol_version":1,"request_id":input.request_id,"decision":decision,
        "code":code,"identity":identity,"operation":null,"_file_targets":[path],"_file_access":name});
    // A recursive read walks the tree below its path; without a stated
    // selection it is checked as a content search of every entry.
    if recursive {
        value["_file_search"] = match &input.operation {
            Operation::File {
                search: Some(search),
                ..
            } => json!(search),
            _ => json!({"names_only":false,"globs":[],"types":[]}),
        };
    }
    value["_observation"] = observation;
    value["_project_policy_decision"] = json!(project_decision);
    (value, 0)
}

// A host web tool is decided as the typed web request it performs; web rules
// match its action and, for a fetch, the URL.
fn evaluate_web(
    input: &Input,
    project: &Project,
    snapshot: &crate::runtime::Snapshot,
    cwd: &Path,
    action: WebAction,
    target: &str,
    original: Option<&Value>,
) -> (Value, u8) {
    let identity = snapshot.identity();
    let id = Some(input.request_id.as_str());
    let (name, query, url, method) = match action {
        WebAction::Search => ("search", Some(target.to_owned()), None, None),
        WebAction::Fetch => (
            "fetch",
            None,
            Some(target.to_owned()),
            Some("GET".to_owned()),
        ),
    };
    let request = policy::Request {
        executable: format!("shield:web-{name}"),
        arguments: vec![target.to_owned()],
        cwd: cwd.to_str().expect("validated cwd").into(),
        project: identity
            .project_root()
            .to_str()
            .expect("UTF-8 registered root")
            .into(),
    };
    let resource = crate::review::runtime::consumer::ResourceRequest {
        mcp: None,
        input: policy::resolution::normalized::Input::Web {
            action: name.into(),
            query,
            url,
            // A fetch names its client so a rule can tell host tools from shell downloads.
            conditions: if name == "fetch" {
                json!({"client":"agent"})
            } else {
                json!({})
            },
            method,
            original_input: original.cloned().unwrap_or_else(|| json!(input.operation)),
        },
        context: policy::resolution::normalized::Context {
            cwd: request.cwd.clone(),
            environment: None,
            working_files: None,
        },
    };
    let Ok(evidence) = snapshot.evaluate_resource(request, resource) else {
        return (failure(id, "invalid-input"), 2);
    };
    let observation = json!({"request":evidence.request(),"evaluation":evidence.evaluation()});
    let project_decision = evidence.project_decision(None);
    let (decision, code) = match handoff(project, AgentAccess::Ordinary, evidence, |_, _| ()) {
        Ok(()) => ("allow", "policy-allow"),
        Err(Error::Denied) => ("deny", "policy-deny"),
        Err(Error::ApprovalRequired) => ("ask", "approval-required"),
        Err(error) => return observed_failure(&handoff_failure(&error), id, observation),
    };
    let mut value = json!({"protocol_version":1,"request_id":input.request_id,"decision":decision,
        "code":code,"identity":identity,"operation":null});
    value["_observation"] = observation;
    value["_project_policy_decision"] = json!(project_decision);
    (value, 0)
}

fn evaluate_bound_mcp(
    input: &Input,
    project: &Project,
    snapshot: &crate::runtime::Snapshot,
    cwd: &Path,
    prepared: &PreparedMcp,
    original: Option<&Value>,
) -> (Value, u8) {
    let Operation::Mcp {
        alias,
        tool,
        arguments,
    } = &input.operation
    else {
        unreachable!()
    };
    let id = Some(input.request_id.as_str());
    if prepared.namespace != *alias {
        let refusal = Refusal::diagnosed(
            "mcp-binding-changed",
            Stage::McpBinding,
            "the prepared server binding does not match",
        );
        return (refusal.receipt(id), 2);
    }
    evaluate_mcp_policy(
        input,
        project,
        snapshot,
        cwd,
        (tool, arguments),
        prepared,
        original,
    )
}

fn evaluate_mcp_policy(
    input: &Input,
    project: &Project,
    snapshot: &crate::runtime::Snapshot,
    cwd: &Path,
    (tool, arguments): (&str, &Value),
    prepared: &PreparedMcp,
    original: Option<&Value>,
) -> (Value, u8) {
    let request = policy::Request {
        executable: "shield:mcp".into(),
        arguments: vec![],
        cwd: cwd.to_str().expect("validated cwd").into(),
        project: snapshot
            .identity()
            .project_root()
            .to_str()
            .expect("registered UTF-8 root")
            .into(),
    };
    let resource = crate::review::runtime::consumer::ResourceRequest {
        mcp: Some(std::sync::Arc::clone(&prepared.resolved)),
        input: policy::resolution::normalized::Input::Mcp {
            server: prepared.resolved.server.clone(),
            tool: tool.into(),
            arguments: arguments.clone(),
            connection: None,
            original_input: original.cloned().unwrap_or_else(|| json!(input.operation)),
        },
        context: policy::resolution::normalized::Context {
            cwd: request.cwd.clone(),
            environment: None,
            working_files: None,
        },
    };
    let Ok(evidence) = snapshot.evaluate_resource(request, resource) else {
        return (failure(Some(&input.request_id), "invalid-input"), 2);
    };
    let evaluation = evidence.evaluation();
    // Hub's decision for this tool, where it and not a Shield rule decides.
    let hub = prepared
        .hub
        .filter(|hub| hub.decides(evaluation.evaluation()));
    let left_to_agent = prepared.left_to_agent(evaluation.evaluation());
    // An Allow the developer wrote for this tool, in a rule of the project or
    // in Hub's definition, answers the agent's prompt.
    let answers_prompt = evaluation.evaluation().decided_by_custom_rule()
        || prepared
            .hub
            .is_some_and(|hub| hub.decision() == policy::Decision::Allow);
    let project_decision = prepared
        .project_resolved
        .as_ref()
        .and_then(|resolved| {
            if matches!(&prepared.binding, McpBinding::Observed(_))
                && resolved.matches.is_empty()
                && !prepared.resolved.matches.is_empty()
            {
                // A host-observed connector that only the session maps has
                // no evaluable native route under project policy.
                Some(policy::Decision::Deny)
            } else {
                evidence.project_decision(Some(resolved))
            }
        })
        // Hub's decision stands whatever the session's rules add.
        .map(|own| hub.map_or(own, Hub::decision));
    let mut observation = if crate::evidence::private_mcp_arguments(tool) {
        // A mapped command or requirement can echo arguments in translated
        // evidence. Apply the evaluator's privacy marks before recording it.
        let projected = crate::evidence::projection::encode_controlled_with_sources(
            evaluation.evaluation(),
            4 * 1024 * 1024,
            &|| Ok(()),
            &[],
        )
        .map_or_else(
            |_| json!({"decision":evaluation.decision,"reason":evaluation.evaluation().reason}),
            |(value, _)| value,
        );
        json!({"request":evidence.request(),"evaluation":{"decision":evaluation.decision,"evaluation":projected}})
    } else {
        json!({"request":evidence.request(),"evaluation":evaluation})
    };
    if let Some(hub) = hub {
        // The reply and history name the decision that applied.
        observation["evaluation"]["decision"] = json!(hub.decision());
        hub.explain(&mut observation["evaluation"]["evaluation"]);
    }
    let id = Some(input.request_id.as_str());
    if let McpBinding::Observed(binding) = &prepared.binding
        && let Err(error) = binding.verify()
    {
        return observed_failure(&mcp_binding_failure(&error), id, observation);
    }
    // The handoff also rechecks the policy files, whoever decides the call.
    let own = match handoff(project, AgentAccess::Ordinary, evidence, |_, _| ()) {
        Ok(()) => policy::Decision::Allow,
        Err(Error::Denied) => policy::Decision::Deny,
        Err(Error::ApprovalRequired) => policy::Decision::Ask,
        Err(error) => return observed_failure(&handoff_failure(&error), id, observation),
    };
    let (decision, code) = match hub.map_or(own, Hub::decision) {
        policy::Decision::Allow => ("allow", "policy-allow"),
        policy::Decision::Deny => ("deny", "policy-deny"),
        policy::Decision::Ask if left_to_agent => ("ask", "host-policy"),
        policy::Decision::Ask => ("ask", "approval-required"),
    };
    (
        json!({"protocol_version":1,"request_id":input.request_id,"decision":decision,"code":code,
        "identity":snapshot.identity(),"operation":null,"_observation":observation,
        "_mcp_binding":prepared.resolved.connection_digest,"_project_policy_decision":project_decision,
        "_answers_prompt":answers_prompt,
        "mcp_match":{"alias":prepared.alias,"source":prepared.resolved.source,"matches":prepared.resolved.matches,"effective_connection_identity":"unverified"}}),
        0,
    )
}

fn evaluate_read(
    input: &Input,
    project: &Project,
    snapshot: &crate::runtime::Snapshot,
    cwd: &Path,
    operation: &Operation,
    original: Option<&Value>,
) -> (Value, u8) {
    let identity = snapshot.identity();
    let root = identity.project_root();
    let id = Some(input.request_id.as_str());
    let response = |code: &str, decision: &str, operation: Option<&Operation>| {
        json!({"protocol_version":1,"request_id":input.request_id,"decision":decision,
            "code":code,"identity":identity,"operation":operation})
    };
    let Operation::ReadText {
        path,
        offset,
        limit,
    } = &operation
    else {
        unreachable!()
    };
    let Ok(binding) = Binding::open_for_policy(
        root,
        cwd,
        path,
        snapshot.access_paths(),
        snapshot.explicit_access(),
    ) else {
        return (response("unverified-read", "deny", None), 0);
    };
    let canonical = binding
        .path
        .to_str()
        .expect("validated UTF-8 path")
        .to_owned();
    let operation = Operation::ReadText {
        path: canonical.clone(),
        offset: *offset,
        limit: *limit,
    };
    let mut arguments = vec![canonical];
    if let Some(n) = offset {
        arguments.extend(["--offset".into(), n.to_string()]);
    }
    if let Some(n) = limit {
        arguments.extend(["--limit".into(), n.to_string()]);
    }
    let request = policy::Request {
        executable: "shield:read-text".into(),
        arguments,
        cwd: cwd.to_str().expect("UTF-8 cwd checked by evaluator").into(),
        project: root.to_str().expect("UTF-8 registered root").into(),
    };
    let resource = read_resource(&binding.path, &request.cwd, original, &input.operation);
    let Ok(evidence) = snapshot.evaluate_resource(request, resource) else {
        return (failure(id, "invalid-input"), 2);
    };
    let observation = json!({"request":evidence.request(),"evaluation":evidence.evaluation()});
    let (mut result, code) = if let Some(host) = &input.host
        && let Some(consumer) = &host.consumer_id
    {
        let outcome = observations::context(
            identity.project_root(),
            identity.project_id(),
            &input.cwd,
            host,
        )
        .and_then(|context| {
            crate::review::read_approval::gate(
                &context,
                consumer,
                &evidence,
                &binding.digest,
                input.approval_request_id.as_deref(),
                || binding.verify().is_ok(),
            )
        });
        match outcome {
            Ok(gate) => {
                let allowed = gate["allowed"] == true;
                let mut value = response(
                    gate["code"].as_str().unwrap_or("handoff-failed"),
                    if allowed { "allow" } else { "deny" },
                    if allowed { Some(&operation) } else { None },
                );
                value["approval"] = gate["approval"].clone();
                (value, 0)
            }
            Err(error) => (review_failure(Stage::ReadApproval, &error).receipt(id), 2),
        }
    } else {
        match handoff(project, AgentAccess::Ordinary, evidence, |_, _| {
            binding.verify()
        }) {
            Ok(Ok(())) => (response("allowed", "allow", Some(&operation)), 0),
            Ok(Err(())) => (response("read-changed", "deny", None), 0),
            Err(Error::Denied) => (response("policy-deny", "deny", None), 0),
            Err(Error::ApprovalRequired) => (response("approval-required", "deny", None), 0),
            Err(error) => (handoff_failure(&error).receipt(id), 2),
        }
    };
    result["_observation"] = observation;
    (result, code)
}

fn read_resource(
    path: &Path,
    cwd: &str,
    original: Option<&Value>,
    operation: &Operation,
) -> crate::review::runtime::consumer::ResourceRequest {
    crate::review::runtime::consumer::ResourceRequest {
        mcp: None,
        input: policy::resolution::normalized::Input::File {
            action: "read".into(),
            sources: vec![path.to_str().expect("UTF-8 path").into()],
            destination: None,
            recursive: false,
            original_input: original.cloned().unwrap_or_else(|| json!(operation)),
        },
        context: policy::resolution::normalized::Context {
            cwd: cwd.into(),
            environment: None,
            working_files: None,
        },
    }
}

/// A request Shield could not decide: its receipt code and, for an unexpected
/// failure, the failing stage and cause. Every refusal fails closed; the
/// detail only explains it, without absolute paths or request content.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub(crate) code: &'static str,
    pub(crate) detail: Option<String>,
}

impl From<&'static str> for Refusal {
    fn from(code: &'static str) -> Self {
        Self { code, detail: None }
    }
}

impl Refusal {
    const POLICY_CHANGED: &str = "Policy changed or a rule expired during the check. Retry the identical request against current policy.";

    fn message(&self) -> Option<&str> {
        self.detail.as_deref().or(match self.code {
            "policy-changed" => Some(Self::POLICY_CHANGED),
            "runtime-busy" => Some("Shield state is briefly locked. Retry after the writer finishes."),
            "compiled-cache-unavailable" => Some("Shield could not use its compiled policy folder. Run Shield doctor to diagnose it, then retry after repair."),
            "invalid-context" => Some("The working directory is unavailable or outside this project's permitted context."),
            "protection-failure" => Some("Shield could not verify protection for this call. Run Shield doctor before retrying."),
            _ => None,
        })
    }

    pub(crate) fn feedback_detail(&self) -> Value {
        safe_failure_message(json!(self.detail))
    }

    fn diagnostic(&self) -> Value {
        safe_failure_message(json!(self.message()))
    }

    /// A working folder this enrollment doesn't own. A separate project below
    /// the root is named with its recovery, since the folder does exist inside
    /// this one.
    fn outside_context(root: &Path, cwd: &Path) -> Self {
        Self {
            code: "invalid-context",
            detail: nested_project::find(root, cwd).map(|nested| {
                let summary = nested_project::summary(root, nested);
                format!("{summary} {}", nested_project::RECOVERY)
            }),
        }
    }

    fn caused(code: &'static str, stage: Stage, error: Option<&std::io::Error>) -> Self {
        Self {
            code,
            detail: Some(Cause::new(stage, error).message()),
        }
    }

    fn diagnosed(code: &'static str, stage: Stage, reason: &str) -> Self {
        Self {
            code,
            detail: Some(Cause::diagnosed(stage, reason).message()),
        }
    }

    /// The failure receipt; the detail travels as its diagnostic message,
    /// which every receipt reader accepts.
    pub(crate) fn receipt(&self, id: Option<&str>) -> Value {
        let mut value = failure(id, self.code);
        if let Some(message) = self.message() {
            value["diagnostics"] = json!({"message":message});
        }
        value
    }
}

/// A runtime failure's refusal. A lock held by another writer is brief, so
/// its code tells the consumer that retrying can succeed.
fn runtime_failure(code: &'static str, stage: Stage, error: &RuntimeError) -> Refusal {
    match error {
        RuntimeError::Locked => "runtime-busy".into(),
        RuntimeError::CacheUnavailable => "compiled-cache-unavailable".into(),
        RuntimeError::StaleSnapshot => "policy-changed".into(),
        RuntimeError::Io(error) => Refusal::caused(code, stage, Some(error)),
        RuntimeError::Missing => Refusal::diagnosed(code, stage, "project enrollment is missing"),
        RuntimeError::Invalid(reason) => Refusal::diagnosed(code, stage, reason),
        RuntimeError::Policy(error) => Refusal::diagnosed(code, stage, &error.to_string()),
        RuntimeError::RevokedPolicy { .. } => {
            Refusal::diagnosed(code, stage, "an active policy pack has been revoked")
        }
        RuntimeError::PolicyFiles(message) => Refusal {
            code: "policy-files-invalid",
            detail: Some(message.clone()),
        },
    }
}

/// Shell source the analyzer rejected. The parser's reason is fixed text, so
/// it can name the mistake without repeating the source.
fn invalid_shell_failure(request_id: &str, error: &RuntimeError) -> (Value, u8) {
    let reason = match error {
        RuntimeError::Policy(policy::Error::Contract(reason)) => (*reason).to_owned(),
        error => error.to_string(),
    };
    let refusal = Refusal {
        code: "invalid-input",
        detail: Some(format!("Shield could not check this command: {reason}")),
    };
    (refusal.receipt(Some(request_id)), 2)
}

pub(crate) fn native_authority_failure(error: ReviewError) -> Refusal {
    runtime_failure("runtime-unavailable", Stage::Authorization, &error.into())
}

pub(crate) fn project_open_failure(error: ReviewError) -> Refusal {
    runtime_failure("protection-failure", Stage::ProjectOpen, &error.into())
}

/// A failed handoff's refusal; a briefly held lock can be retried.
fn handoff_failure(error: &Error) -> Refusal {
    match error {
        Error::Runtime(error) => runtime_failure("handoff-failed", Stage::Handoff, error),
        error => Refusal::diagnosed("handoff-failed", Stage::Handoff, &error.to_string()),
    }
}

fn observed_failure(refusal: &Refusal, id: Option<&str>, observation: Value) -> (Value, u8) {
    let mut receipt = refusal.receipt(id);
    receipt["_observation"] = observation;
    (receipt, 2)
}

/// A review-state failure at `stage`; a briefly held lock can be retried.
fn review_failure(stage: Stage, error: &ReviewError) -> Refusal {
    review_failure_with_code("handoff-failed", stage, error)
}

fn review_failure_with_code(code: &'static str, stage: Stage, error: &ReviewError) -> Refusal {
    match error {
        ReviewError::Locked => runtime_failure(code, stage, &RuntimeError::Locked),
        ReviewError::CacheUnavailable => {
            runtime_failure(code, stage, &RuntimeError::CacheUnavailable)
        }
        ReviewError::StaleSnapshot => runtime_failure(code, stage, &RuntimeError::StaleSnapshot),
        ReviewError::Io(error) => Refusal::caused(code, stage, Some(error)),
        ReviewError::Invalid(reason) if *reason == crate::agents::MCP_OUTSIDE_PROJECT => Refusal {
            code,
            detail: Some(
                Cause::resolved(
                    stage,
                    reason,
                    "Change back to the project folder, then retry.",
                )
                .message(),
            ),
        },
        // Names the alias and its file or scope, never a setting value or path.
        ReviewError::McpBinding { problem, .. } => Refusal {
            code,
            detail: Some(Cause::resolved(stage, &error.to_string(), problem.recovery()).message()),
        },
        ReviewError::McpConfiguration { .. } => Refusal {
            code,
            detail: Some(
                Cause::resolved(
                    stage,
                    "an agent's MCP configuration file cannot be read",
                    "Restore access to the agent's MCP configuration files, then retry. Shield doctor names the file.",
                )
                .message(),
            ),
        },
        ReviewError::Invalid(reason) => Refusal::diagnosed(code, stage, reason),
        ReviewError::StateCorrupt { .. } => Refusal::diagnosed(
            code,
            stage,
            "review state is corrupt; preserve it for recovery",
        ),
        ReviewError::StateFormat { .. } => {
            Refusal::diagnosed(code, stage, "the Shield checkpoint format is unsupported")
        }
        error => Refusal::diagnosed(code, stage, &error.code().replace(['-', '_'], " ")),
    }
}

pub(crate) fn mcp_binding_failure(error: &ReviewError) -> Refusal {
    review_failure_with_code("mcp-binding-changed", Stage::McpBinding, error)
}

pub(crate) fn session_preparation_failure(error: ReviewError) -> Refusal {
    runtime_failure("handoff-failed", Stage::SessionGrant, &error.into())
}

/// Project state that could not be opened, whatever the review failure.
fn state_unavailable(error: &ReviewError) -> Refusal {
    review_failure_with_code("runtime-unavailable", Stage::RuntimeLoad, error)
}

/// A failed exact review of a request while the policy files are invalid. It
/// names their problem, which is what the agent must report, rather than the
/// later step (`cause`) that could not complete; that step's own cause, such
/// as a full disk, follows it when the whole message stays within the receipt
/// message bound. A shell form Shield cannot inspect also says
/// how to get a review, since no approval route is offered for it and the
/// agent would otherwise wait for one.
fn invalid_policy_failure(id: Option<&str>, message: &str, cause: &Refusal) -> Value {
    let mut value = failure(id, "policy-files-invalid");
    let mut message = if cause.code == "unsupported-shell" {
        format!(
            "{message}; this shell form cannot get an exact review, but a single literal command in a supported shell can"
        )
    } else {
        message.to_owned()
    };
    if let Some(detail) = &cause.detail
        && message.len() + 2 + detail.len() <= crate::agent_message::MAX_MESSAGE
    {
        message = format!("{message}; {detail}");
    }
    value["diagnostics"] = json!({"message":message});
    value
}

fn failure(id: Option<&str>, code: &str) -> Value {
    json!({"protocol_version":1,"request_id":id,"decision":"deny","code":code,"identity":null,"operation":null,
        "history":{"status":"not-requested","request_id":null,"event_id":null}})
}
