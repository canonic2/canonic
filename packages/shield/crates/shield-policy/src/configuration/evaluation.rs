//! Connects captured project candidates to the shared pure policy evaluator.

use super::{Effective, Snapshot, compose};
use crate::policy::rules::command_environment::Assignments;
use crate::policy::rules::directories::{self, DirectoryOption};
use crate::policy::rules::resources::Resources;
use crate::policy::{
    self, CustomRules, Decision, Error, Pack, Request, Scope, resolution::normalized::Context,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[cfg(test)]
mod legacy_tests;
mod normalized;
#[cfg(test)]
mod tests;
pub use normalized::Evaluation as NormalizedEvaluation;

#[derive(Clone, Copy)]
enum ArgvOrigin<'a> {
    Direct,
    Shell(Option<Assignments<'a>>),
    PartialShell,
}

fn project_paths(observer: &crate::location::Observer, evaluation: &mut policy::Evaluation) {
    if let Some(excluded) = observer.excluded_access() {
        evaluation.deny_project_path(&excluded);
    } else if let Some(scope) = observer.project_scope() {
        evaluation.observe_project_scope(&scope);
    }
}

/// A read-only decision with effective candidate metadata and rule explanations.
#[derive(Debug)]
pub struct CandidateEvaluation {
    schema_version: u8,
    mode: &'static str,
    trust: &'static str,
    /// Literal argv decision from untrusted candidate data; never an execution grant.
    pub decision: Decision,
    revision: String,
    effective: Arc<Effective>,
    evaluation: policy::Evaluation,
    /// The command as matched when a declared directory option chose its folder.
    directory_request: Option<Request>,
    private_input: bool,
}

impl Serialize for CandidateEvaluation {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut value = serializer.serialize_struct(
            "CandidateEvaluation",
            7 + usize::from(self.directory_request.is_some()),
        )?;
        value.serialize_field("schema_version", &self.schema_version)?;
        value.serialize_field("mode", self.mode)?;
        value.serialize_field("trust", self.trust)?;
        value.serialize_field("decision", &self.decision)?;
        value.serialize_field("revision", &self.revision)?;
        value.serialize_field("effective", &*self.effective)?;
        value.serialize_field("evaluation", &self.evaluation)?;
        if let Some(request) = &self.directory_request {
            value.serialize_field(
                "directory_request",
                &policy::resolution::diagnostics::RequestEvidence::new(request, self.private_input),
            )?;
        }
        value.end()
    }
}

impl CandidateEvaluation {
    pub(crate) fn mark_private_input(&mut self) {
        self.private_input = true;
        self.evaluation.mark_private_input();
    }
    /// The resolver's evaluation, without the effective policy.
    #[must_use]
    pub fn evaluation(&self) -> &policy::Evaluation {
        &self.evaluation
    }
    pub(crate) fn evaluation_mut(&mut self) -> &mut policy::Evaluation {
        &mut self.evaluation
    }
    pub(crate) fn directory_request(&self) -> Option<&Request> {
        self.directory_request.as_ref()
    }

    #[must_use]
    pub fn unmatched_ask(&self) -> bool {
        self.decision == Decision::Ask && self.evaluation.matches.is_empty()
    }

    pub(crate) fn fallback_only_ask(&self) -> bool {
        self.evaluation.fallback_only_ask()
    }

    /// Only the unmatched outcome decided this request: fallback Asks, or the
    /// reviewed Baseline catch-all that refuses unclassified commands in its
    /// place. Shield's own models (directory options, `cd`, trusted launched
    /// programs) may then decide the command; explicit rules keep deciding it.
    pub(crate) fn unmatched_fallback(&self) -> bool {
        self.evaluation.trusted_exec_fallback()
    }

    /// Whether an unmatched argv request received an automatic project-scope
    /// read grant rather than an explicit rule decision.
    pub(crate) fn unmatched_project_scope_grant(&self) -> bool {
        self.decision == Decision::Allow
            && self.evaluation.matches.is_empty()
            && self.evaluation.reason == "project-scope-grant"
    }

    pub(crate) fn yield_stock_find_launch_review(&mut self) {
        if self.evaluation.stock_find_launch_review() {
            self.allow_checked_fallback("checked-find-exec", "checked-find-exec");
        }
    }

    pub(crate) fn allow_checked_fallback(
        &mut self,
        reason: &'static str,
        yielded_reason: &'static str,
    ) {
        self.evaluation
            .allow_checked_fallback(reason, yielded_reason);
        self.decision = Decision::Allow;
    }
}

/// Prepared, immutable candidate evidence for repeated read-only evaluation.
/// Owns captured artifacts; no cache hit, scope label, or revision establishes trust.
pub struct Evaluator {
    plan: Box<policy::resolution::compiled::Plan>,
    effective: Arc<Effective>,
    revision: String,
    ignored_node_trust: BTreeSet<String>,
}

impl Evaluator {
    pub(crate) fn access_paths(&self) -> &super::AccessPaths {
        self.effective.access_paths()
    }

    pub(crate) fn find_batch_invariant(
        &self,
        executable: &str,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<bool, Error> {
        self.plan.find_batch_invariant(executable, checkpoint)
    }

    #[must_use]
    pub fn time_sensitive(&self) -> bool {
        self.plan.time_sensitive()
    }

    ///
    /// # Errors
    /// Returns an error if the evaluation time or compiled expiration data is invalid.
    pub fn expiration_window(
        &self,
    ) -> Result<Option<policy::resolution::compiled::ExpirationWindow>, Error> {
        self.plan.expiration_window()
    }

    pub(crate) fn evaluate_resource(
        &self,
        request: &Request,
        input: &policy::resolution::normalized::Input,
        context: &policy::resolution::normalized::Context,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<CandidateEvaluation, Error> {
        self.evaluate_resource_mcp(request, input, context, None, checkpoint)
    }

    ///
    /// # Errors
    /// Returns an error if the resource evaluation is invalid or a checkpoint refuses it.
    pub fn evaluate_resource_mcp(
        &self,
        request: &Request,
        input: &policy::resolution::normalized::Input,
        context: &policy::resolution::normalized::Context,
        mcp: Option<&policy::resolution::compiled::ResolvedMcp>,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<CandidateEvaluation, Error> {
        let resolved = self.mcp_resolution(input, mcp)?;
        let resolved = resolved.as_deref();
        let bound = Self::mcp_input(input, resolved);
        let input = bound.as_ref();
        input.validate(context, &request.project)?;
        let now = crate::evidence::policy_now();
        let observer = crate::location::Observer::new(input, &request.project, &context.cwd, None)
            .with_gate_mcp(
                resolved.is_some_and(policy::resolution::compiled::ResolvedMcp::matches_gate),
            )
            .with_access_paths(self.effective.access_paths())
            .with_explicit_access(self.effective.explicit_access())
            .with_working_files(context.working_files.as_ref());
        let facts = policy::rules::Facts {
            input,
            context,
            executable: None,
            now: &now,
            known_cwd: true,
            known_arguments: true,
            command_environment: None,
            locations: Some(&observer),
            effects: None,
        };
        let mut evaluation = self
            .plan
            .evaluate_normalized_input(request, &facts, resolved, true, checkpoint)?;
        self.constrain_mcp(&mut evaluation, input, request, resolved, checkpoint)?;
        project_paths(&observer, &mut evaluation);
        if matches!(input, policy::resolution::normalized::Input::Argv { .. })
            && let Some(source) = crate::shell::argv_source(request)
        {
            let value = NormalizedEvaluation::new(input, evaluation, false);
            evaluation = self
                .launched_command(&source, request, context, true, value, checkpoint)?
                .explanation;
        }
        let mut candidate = self.candidate(evaluation);
        if let policy::resolution::normalized::Input::Mcp { tool, .. } = input
            && crate::evidence::private_mcp_arguments(tool)
        {
            candidate.mark_private_input();
        }
        Ok(candidate)
    }

    fn mcp_input<'a>(
        input: &'a policy::resolution::normalized::Input,
        resolved: Option<&policy::resolution::compiled::ResolvedMcp>,
    ) -> std::borrow::Cow<'a, policy::resolution::normalized::Input> {
        if !matches!(input, policy::resolution::normalized::Input::Mcp { .. }) {
            return std::borrow::Cow::Borrowed(input);
        }
        let mut input = input.clone();
        if let policy::resolution::normalized::Input::Mcp {
            connection,
            arguments,
            ..
        } = &mut input
        {
            *connection = resolved.and_then(|mcp| mcp.facts(arguments));
        }
        std::borrow::Cow::Owned(input)
    }

    fn mcp_resolution<'a>(
        &self,
        input: &policy::resolution::normalized::Input,
        supplied: Option<&'a policy::resolution::compiled::ResolvedMcp>,
    ) -> Result<Option<std::borrow::Cow<'a, policy::resolution::compiled::ResolvedMcp>>, Error>
    {
        let policy::resolution::normalized::Input::Mcp { server, .. } = input else {
            return Ok(None);
        };
        if let Some(supplied) = supplied {
            if supplied.server != *server || supplied.revision != self.revision {
                return Err(Error::Contract(
                    "MCP observation belongs to another connection or policy revision",
                ));
            }
            return Ok(Some(std::borrow::Cow::Borrowed(supplied)));
        }
        Ok(Some(std::borrow::Cow::Owned(self.resolve_mcp(
            server,
            self.effective.mcp_connections(),
            "project",
        )?)))
    }

    #[must_use]
    pub fn has_mcp_integrations(&self) -> bool {
        self.plan.has_mcp_integrations()
    }

    /// The strictest decision one of the project's own rules, or a session's,
    /// can give for `tool` on `server`, or on any server when `server` is
    /// `None`. `None` means none of them names the tool.
    ///
    /// # Errors
    /// Returns an error if the compiled rules are invalid.
    pub fn custom_mcp_rule(
        &self,
        server: Option<&str>,
        tool: &str,
    ) -> Result<Option<policy::Decision>, Error> {
        self.plan.custom_mcp_rule(server, tool)
    }

    #[must_use]
    pub fn has_mcp_tool_permissions(&self) -> bool {
        self.plan.has_mcp_tool_permissions()
    }

    /// Select the whole-tool permissions that matching active pack
    /// integrations declare for one agent's alias of this connection.
    ///
    /// # Errors
    /// Returns an error if the transport or its matching predicates are invalid.
    pub fn mcp_tool_permissions(
        &self,
        connection: &crate::mcp_connections::Connection,
        agent: &str,
    ) -> Result<std::collections::BTreeMap<String, policy::Decision>, Error> {
        self.plan.mcp_tool_permissions(connection, agent)
    }

    ///
    /// # Errors
    /// Returns an error if the connection or its compiled matching predicates are invalid.
    pub fn resolve_mcp(
        &self,
        server: &str,
        connections: &crate::mcp_connections::Connections,
        source: &str,
    ) -> Result<policy::resolution::compiled::ResolvedMcp, Error> {
        self.plan
            .resolve_mcp(server, connections, source, &self.revision)
    }

    fn constrain_mcp(
        &self,
        evaluation: &mut policy::Evaluation,
        input: &policy::resolution::normalized::Input,
        request: &Request,
        resolved: Option<&policy::resolution::compiled::ResolvedMcp>,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let policy::resolution::normalized::Input::Mcp {
            tool, arguments, ..
        } = input
        else {
            return Ok(());
        };
        let Some(mapping) = resolved
            .and_then(|mcp| mcp.connection.as_ref())
            .filter(|c| c.enabled)
            .and_then(|c| c.command_fields.get(tool))
        else {
            return Ok(());
        };
        let Ok(arguments) = mapping.arguments(arguments) else {
            evaluation.require_review();
            return Ok(());
        };
        let derived = Request {
            executable: mapping.executable.clone(),
            arguments,
            cwd: request.cwd.clone(),
            project: request.project.clone(),
        };
        // The command runs at the server. A local folder or environment cannot
        // establish its path, identity or credential requirements.
        let result = self.evaluate_context(&derived, checkpoint, false)?;
        evaluation.constrain(result.evaluation, derived);
        Ok(())
    }

    fn candidate(&self, evaluation: policy::Evaluation) -> CandidateEvaluation {
        CandidateEvaluation {
            schema_version: 1,
            mode: "preview",
            trust: "unverified",
            decision: evaluation.decision,
            revision: self.revision.clone(),
            effective: self.effective.clone(),
            evaluation,
            directory_request: None,
            private_input: false,
        }
    }

    ///
    /// # Errors
    /// Returns an error for an invalid request, an invalid plan or a refused checkpoint.
    pub fn evaluate_normalized(
        &self,
        input: &policy::resolution::normalized::Input,
        context: &policy::resolution::normalized::Context,
        project: &str,
        executable: Option<&str>,
        now: &str,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<serde_json::Value, Error> {
        serde_json::to_value(
            self.evaluate_normalized_report(input, context, project, executable, now, checkpoint)?,
        )
        .map_err(|_| Error::Contract("cannot encode normalized evaluation"))
    }

    ///
    /// # Errors
    /// Returns an error for an invalid request, an invalid plan or a refused checkpoint.
    pub fn evaluate_normalized_report(
        &self,
        input: &policy::resolution::normalized::Input,
        context: &policy::resolution::normalized::Context,
        project: &str,
        executable: Option<&str>,
        now: &str,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<NormalizedEvaluation, Error> {
        self.evaluate_normalized_report_mcp(
            input, context, project, executable, now, None, checkpoint,
        )
    }

    /// Evaluate with a connection the caller resolved, such as an observed host server.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors evaluate_normalized_report plus one connection"
    )]
    ///
    /// # Errors
    /// Returns an error for an invalid MCP request, an invalid plan or a refused checkpoint.
    pub fn evaluate_normalized_report_mcp(
        &self,
        input: &policy::resolution::normalized::Input,
        context: &policy::resolution::normalized::Context,
        project: &str,
        executable: Option<&str>,
        now: &str,
        mcp: Option<&policy::resolution::compiled::ResolvedMcp>,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<NormalizedEvaluation, Error> {
        use policy::resolution::normalized::Input;
        let resolved = self.mcp_resolution(input, mcp)?;
        let resolved = resolved.as_deref();
        let bound = Self::mcp_input(input, resolved);
        let input = bound.as_ref();
        let (name, arguments) = match input {
            Input::Argv {
                executable,
                arguments,
                ..
            } => (executable.clone(), arguments.clone()),
            _ => ("shield-unclassified-request".into(), vec![]),
        };
        let request = Request {
            executable: name,
            arguments,
            cwd: context.cwd.clone(),
            project: project.into(),
        };
        let facts = policy::rules::Facts {
            input,
            context,
            executable,
            now,
            known_cwd: true,
            known_arguments: true,
            command_environment: None,
            locations: None,
            effects: None,
        };
        let (evaluation, complete) =
            self.evaluate_diagnostic_input(&request, facts, resolved, checkpoint)?;
        if matches!(input, Input::Argv { .. })
            && let Some(source) = crate::shell::argv_source(&request)
        {
            let value = NormalizedEvaluation::new(input, evaluation, complete);
            return self.launched_command(&source, &request, context, true, value, checkpoint);
        }
        if let Input::Argv { original_input, .. } = input
            && let Some(normalized) = directory_fallback(
                &request,
                evaluation.trusted_exec_fallback(),
                self.directory_options(),
                context.working_files.as_ref(),
                &crate::hub_workspace::ManagedRoots::verifies_workspace,
            )
        {
            let matched_input = Input::Argv {
                executable: normalized.executable.clone(),
                arguments: normalized.arguments.clone(),
                original_input: original_input.clone(),
            };
            let matched_context = policy::resolution::normalized::Context {
                cwd: normalized.cwd.clone(),
                ..context.clone()
            };
            let (evaluation, complete) = self.evaluate_diagnostic_input(
                &normalized,
                policy::rules::Facts {
                    input: &matched_input,
                    context: &matched_context,
                    ..facts
                },
                None,
                checkpoint,
            )?;
            return Ok(NormalizedEvaluation::new(input, evaluation, complete)
                .with_directory_request(normalized));
        }
        let value = NormalizedEvaluation::new(input, evaluation, complete);
        self.shell_result(&request, facts, value, checkpoint)
    }

    fn evaluate_diagnostic_input(
        &self,
        request: &Request,
        facts: policy::rules::Facts<'_>,
        resolved: Option<&policy::resolution::compiled::ResolvedMcp>,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<(policy::Evaluation, bool), Error> {
        use policy::resolution::normalized::Input;
        let observer = crate::location::Observer::new(
            facts.input,
            &request.project,
            &facts.context.cwd,
            facts.executable,
        )
        .with_gate_mcp(
            resolved.is_some_and(policy::resolution::compiled::ResolvedMcp::matches_gate),
        )
        .with_access_paths(self.effective.access_paths())
        .with_explicit_access(self.effective.explicit_access())
        .with_working_files(facts.context.working_files.as_ref());
        let facts = policy::rules::Facts {
            locations: Some(&observer),
            ..facts
        };
        let mut evaluation = self
            .plan
            .evaluate_normalized_input(request, &facts, resolved, true, checkpoint)?;
        self.constrain_mcp(&mut evaluation, facts.input, request, resolved, checkpoint)?;
        project_paths(&observer, &mut evaluation);
        let complete = !matches!(facts.input, Input::Unknown { .. } | Input::Shell { .. })
            && !self.plan.semantic()
            && observer.complete();
        Ok((evaluation, complete))
    }

    /// Decide an argv request that launches a command through a wrapper as
    /// the equivalent literal shell command. `value` holds the decision for
    /// the submitted argv, whose exact-request and explicit rules still apply.
    fn launched_command(
        &self,
        source: &str,
        request: &Request,
        context: &Context,
        known_cwd: bool,
        mut value: NormalizedEvaluation,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<NormalizedEvaluation, Error> {
        let mut analysis = crate::shell::analyze_versioned_report_with_working_files(
            source,
            crate::shell::Dialect::Posix,
            None,
            &context.cwd,
            context.environment.as_ref(),
            &request.project,
            self,
            checkpoint,
            context.working_files.as_ref(),
            known_cwd,
        )?;
        // The analysis decides the submitted argv again without its exact
        // request. A Deny the exact Allow already outranked must not return
        // that way; a Deny for any launched command still does.
        if value.decision == Decision::Allow
            && value.explanation.reason == "matched-exact-request"
            && analysis.decision == Decision::Deny
            && !analysis.operations.iter().any(|operation| {
                operation.decision == Decision::Deny
                    && operation.coverage != crate::shell::Coverage::DownloadedCode
                    && operation.request().is_none_or(|launched| {
                        launched.executable != request.executable
                            || launched.arguments != request.arguments
                    })
            })
        {
            analysis.decision = Decision::Ask;
        }
        value.explanation.yield_to_launch();
        value.shell(analysis, false);
        Ok(value)
    }

    // Both diagnostics and native handoff resolve the complete request and its
    // inspected operations. Uncertainty cannot erase a matched whole-request deny.
    fn shell_result(
        &self,
        request: &Request,
        facts: policy::rules::Facts<'_>,
        mut value: NormalizedEvaluation,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<NormalizedEvaluation, Error> {
        use policy::resolution::normalized::Input;
        let Input::Shell {
            source,
            dialect,
            dialect_version,
            ..
        } = facts.input
        else {
            return Ok(value);
        };
        let parsed = match dialect.as_str() {
            "bash" => crate::shell::Dialect::Bash,
            "posix" => crate::shell::Dialect::Posix,
            "powershell" => crate::shell::Dialect::Powershell,
            "cmd" => crate::shell::Dialect::Cmd,
            "unsupported" => crate::shell::Dialect::Unsupported,
            _ => return Err(Error::Contract("invalid shell dialect")),
        };
        let context = facts.context;
        let analyze = |source: &str| {
            crate::shell::analyze_versioned_report_with_working_files(
                source,
                parsed,
                dialect_version.as_deref(),
                &context.cwd,
                context.environment.as_ref(),
                &request.project,
                self,
                checkpoint,
                context.working_files.as_ref(),
                true,
            )
        };
        let mut analysis = analyze(source)?;
        // An exact Allow reviewed this whole command, so it also accepts the
        // download it runs. Every other Deny stays.
        if value.decision == Decision::Allow
            && value.explanation.reason == "matched-exact-request"
            && analysis.refuses_only_downloads()
        {
            analysis.decision = Decision::Ask;
        }
        // Proves that the extracted interpreter command is allowed on its own.
        let allowed_alone = |source: &str| -> Result<bool, Error> {
            // The new tool envelope is unknown. Compare the other exact-match
            // fields so an exact rule for a different context cannot interfere.
            let exact_context = serde_json::json!(context);
            let exact_executable = serde_json::json!(facts.executable);
            let exact_version = serde_json::json!(dialect_version);
            if self.plan.has_exact_shell_request(
                source,
                |conditions| {
                    conditions["input"]["dialect"].as_str() == Some(dialect.as_str())
                        && conditions["input"]["dialect_version"] == exact_version
                        && conditions["context"] == exact_context
                        && conditions["executable"] == exact_executable
                },
                checkpoint,
            )? {
                return Ok(false);
            }
            let input = Input::Shell {
                source: source.into(),
                dialect: dialect.clone(),
                dialect_version: dialect_version.clone(),
                original_input: serde_json::json!({"command": source}),
            };
            let (evaluation, _) = self.evaluate_diagnostic_input(
                request,
                policy::rules::Facts {
                    input: &input,
                    ..facts
                },
                None,
                checkpoint,
            )?;
            let standalone = analyze(source)?;
            Ok(standalone.allows_literal_invocation()
                && normalized::shell_decision(&evaluation, &standalone) == Decision::Allow)
        };
        let standalone = match analysis.separate_interpreter(&context.cwd) {
            Some(source)
                if normalized::can_show_standalone(source)
                    && value.allows_split_guidance(&analysis) =>
            {
                match allowed_alone(source) {
                    Ok(allowed) => allowed,
                    Err(Error::Interrupted) => return Err(Error::Interrupted),
                    // A failed optional preview supplies no guidance.
                    Err(_) => false,
                }
            }
            _ => false,
        };
        value.shell(analysis, standalone);
        Ok(value)
    }
    /// Compose captured candidates and retain complete metadata once.
    ///
    /// # Errors
    /// Rejects invalid composition or missing retained selected artifacts.
    pub fn new(inputs: Vec<(Scope, Snapshot)>) -> Result<Self, Error> {
        Self::prepare(inputs, None)
    }

    /// Recover a retained source using only a known encoding that independently
    /// reproduces its recorded revision; no hash or policy identity is overridden.
    ///
    /// # Errors
    /// Returns an error if the inputs do not prepare a plan for the expected revision.
    pub fn new_for_revision(inputs: Vec<(Scope, Snapshot)>, expected: &str) -> Result<Self, Error> {
        Self::prepare(inputs, Some(expected))
    }

    fn prepare(inputs: Vec<(Scope, Snapshot)>, expected: Option<&str>) -> Result<Self, Error> {
        let _trace = shield_trace::span("policy.prepare");
        shield_trace::count("policy.preparations", 1);
        let [(scope, snapshot)]: [(Scope, Snapshot); 1] = inputs
            .try_into()
            .map_err(|_| Error::Contract("exactly one project candidate required"))?;
        refuse_unset_required(&snapshot)?;
        let effective = compose(&[(scope, snapshot.lock.clone())])?;
        let effective = match expected {
            Some(expected) => effective.for_revision(expected)?,
            None => effective,
        };
        let revision = effective.revision()?;
        let selections: std::collections::BTreeSet<_> = effective.selections().collect();
        if snapshot
            .packs
            .iter()
            .any(|pack| !selections.contains(pack.id()))
        {
            return Err(Error::Contract("missing selected artifact"));
        }
        let packs = snapshot.packs;
        let plan = policy::resolution::compiled::Plan::compile(
            packs,
            snapshot.custom,
            serde_json::to_value(&effective).map_err(|_| Error::Syntax)?,
        )?;
        Ok(Self::with_plan(plan, effective, revision))
    }

    /// The revision these captured candidates would have, without compiling them.
    ///
    /// # Errors
    /// Returns an error if the policy snapshots cannot be composed.
    pub fn revision_of(inputs: &[(Scope, Snapshot)]) -> Result<String, Error> {
        let [(scope, snapshot)] = inputs else {
            return Err(Error::Contract("exactly one project candidate required"));
        };
        compose(&[(*scope, snapshot.lock.clone())])?.revision()
    }

    ///
    /// # Errors
    /// Returns an error if the authenticated bytes do not describe a supported compiled plan.
    pub fn from_authenticated_compiled(bytes: Vec<u8>) -> Result<Self, Error> {
        Self::from_plan(policy::resolution::compiled::Plan::load_authenticated(
            bytes,
        )?)
    }
    fn from_plan(plan: policy::resolution::compiled::Plan) -> Result<Self, Error> {
        let effective: Effective = serde_json::from_value(plan.effective().clone())
            .map_err(|_| Error::Contract("invalid compiled composition"))?;
        let revision = effective.revision()?;
        Ok(Self::with_plan(plan, effective, revision))
    }

    fn with_plan(
        mut plan: policy::resolution::compiled::Plan,
        effective: Effective,
        revision: String,
    ) -> Self {
        let mut ignored_node_trust = BTreeSet::new();
        if effective.explicit_access() {
            ignored_node_trust = plan.disable_legacy_node_prefix_trust();
            plan.remove_covered_codex_prefixes();
        } else {
            plan.disable_executable_prefixes();
        }
        Self {
            plan: Box::new(plan),
            effective: Arc::new(effective),
            revision,
            ignored_node_trust,
        }
    }

    /// The custom rules whose legacy Node trust explicit policy ignores.
    #[must_use]
    pub fn ignored_node_trust(&self) -> &BTreeSet<String> {
        &self.ignored_node_trust
    }

    #[must_use]
    pub fn compiled_bytes(&self) -> &[u8] {
        self.plan.bytes()
    }

    /// Directory options the selected packs and custom rules declare.
    pub(crate) fn directory_options(&self) -> &[DirectoryOption] {
        self.plan.directory_options()
    }

    /// Who treats an assigned environment variable as code: Shield's
    /// built-in loader variables, then the selected packs' declarations.
    pub(crate) fn code_variable(&self, name: &str) -> Option<policy::rules::code_variables::Match> {
        policy::rules::code_variables::classify(name, self.plan.code_variables())
    }

    /// Codex prefixes to publish for the active packs and rules.
    #[must_use]
    pub fn codex_prefixes(&self) -> &[policy::rules::agent_outputs::CodexPrefix] {
        if self.effective.publishes_codex_prefixes() {
            self.declared_codex_prefixes()
        } else {
            &[]
        }
    }

    /// Active declarations even when publication is disabled. A running Codex
    /// session can retain its previously loaded rules after removal.
    #[must_use]
    pub fn declared_codex_prefixes(&self) -> &[policy::rules::agent_outputs::CodexPrefix] {
        self.plan.codex_prefixes()
    }

    /// A bound on cwd-sensitive rules that applies to a complete literal
    /// invocation. Callers still need a separate proof about tool effects.
    #[must_use]
    pub fn shell_policy_is_argv_only(&self, request: &Request, source: &str) -> bool {
        self.plan
            .shell_policy_is_argv_only(request, source)
            .unwrap_or(false)
    }

    /// Complete project metadata and selected artifacts.
    #[must_use]
    pub fn effective(&self) -> &Effective {
        &self.effective
    }

    /// Cached fingerprint of these unverified captured candidates.
    #[must_use]
    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// Evaluate a fresh request through the same indexed matcher and authority resolver.
    /// Does not cache decisions, approve execution, or reread mutable source files.
    ///
    /// # Errors
    /// Rejects invalid requests or shared evaluator constraints.
    pub fn evaluate(&self, request: &Request) -> Result<CandidateEvaluation, Error> {
        self.evaluate_controlled(request, &|| Ok(()))
    }

    ///
    /// # Errors
    /// Returns an error if the request or plan is invalid or evaluation is cancelled.
    pub fn evaluate_controlled(
        &self,
        request: &Request,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<CandidateEvaluation, Error> {
        self.evaluate_context(request, checkpoint, true)
    }

    pub(crate) fn evaluate_context(
        &self,
        request: &Request,
        checkpoint: &dyn Fn() -> Result<(), Error>,
        known_cwd: bool,
    ) -> Result<CandidateEvaluation, Error> {
        // This API evaluates one argv invocation. Shell components use the
        // working-files API with the analyzer's explicit solitary marker.
        let scope = crate::location::WorkingFiles {
            sole_operation: true,
            ..Default::default()
        };
        let mut candidate = self.evaluate_known(
            request,
            checkpoint,
            known_cwd,
            ArgvOrigin::Direct,
            Some(&scope),
            None,
        )?;
        let Some(source) = crate::shell::argv_source(request) else {
            return Ok(candidate);
        };
        let input = argv_input(request);
        // The launched command can be a script of several operations, so the
        // analysis establishes which of them runs alone.
        let context = Context {
            cwd: request.cwd.clone(),
            environment: None,
            working_files: None,
        };
        let value = NormalizedEvaluation::new(&input, candidate.evaluation, false);
        let value =
            self.launched_command(&source, request, &context, known_cwd, value, checkpoint)?;
        candidate.decision = value.decision;
        candidate.evaluation = value.explanation;
        Ok(candidate)
    }

    pub(crate) fn evaluate_shell_argv(
        &self,
        request: &Request,
        checkpoint: &dyn Fn() -> Result<(), Error>,
        known_cwd: bool,
        working_files: Option<&crate::location::WorkingFiles>,
        environment: Option<&BTreeMap<String, String>>,
        assignments: Option<Assignments<'_>>,
    ) -> Result<CandidateEvaluation, Error> {
        self.evaluate_known(
            request,
            checkpoint,
            known_cwd,
            ArgvOrigin::Shell(assignments),
            working_files,
            environment,
        )
    }

    pub(crate) fn evaluate_foreign_argv(
        &self,
        request: &Request,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<CandidateEvaluation, Error> {
        let context = Context {
            cwd: request.cwd.clone(),
            environment: None,
            working_files: Some(crate::location::WorkingFiles {
                sole_operation: true,
                ..Default::default()
            }),
        };
        let mut evaluation = self.evaluate_written(
            request,
            checkpoint,
            false,
            ArgvOrigin::Shell(None),
            (&context, None),
        )?;
        // Foreign commands (such as `docker exec`) run outside the host's
        // filesystem, not from an unknown local working directory.
        for check in &mut evaluation.evaluation_mut().requirement_checks {
            if check.evidence.as_ref() == Some(&serde_json::json!({"cwd_unknown": true})) {
                check.evidence = None;
            }
        }
        Ok(evaluation)
    }

    /// Evaluate a direct container command (such as `docker exec app python3 -c CODE`)
    /// exposing ONLY the host's known working directory for `conditions.cwd`
    /// while keeping all host-file, executable-hash and environment observations
    /// unavailable so container invocations cannot match host files.
    pub(crate) fn evaluate_container_inline_argv(
        &self,
        request: &Request,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<CandidateEvaluation, Error> {
        struct ContainerCwdOnly<'a>(&'a crate::location::Observer);
        impl Resources for ContainerCwdOnly<'_> {
            fn cwd(
                &self,
                predicate: &serde_json::Value,
                patterns: &dyn policy::rules::patterns::Provider,
            ) -> Result<Option<&'static str>, Error> {
                self.0.cwd(predicate, patterns)
            }
            fn ensure_budget(&self) -> Result<(), Error> {
                self.0.ensure_budget()
            }
        }
        checkpoint()?;
        let input = argv_input(request);
        let context = Context {
            cwd: request.cwd.clone(),
            environment: None,
            working_files: None,
        };
        let now = crate::evidence::policy_now();
        let observer = crate::location::Observer::new(&input, &request.project, &request.cwd, None)
            .with_access_paths(self.effective.access_paths())
            .with_explicit_access(self.effective.explicit_access());
        let cwd_only = ContainerCwdOnly(&observer);
        let facts = policy::rules::Facts {
            input: &input,
            context: &context,
            executable: None,
            now: &now,
            known_cwd: true,
            known_arguments: true,
            command_environment: None,
            locations: Some(&cwd_only),
            effects: None,
        };
        let evaluation = self
            .plan
            .evaluate_normalized_input(request, &facts, None, false, checkpoint)?;
        checkpoint()?;
        Ok(self.candidate(evaluation))
    }

    /// Whether policy decides `request` the same for any value of the
    /// arguments at `unknown`, none of which names a path.
    pub(crate) fn ignores_values(
        &self,
        request: &Request,
        unknown: &[usize],
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<bool, Error> {
        self.plan.ignores_values(request, unknown, checkpoint)
    }

    pub(crate) fn evaluate_unknown_arguments(
        &self,
        request: &Request,
        checkpoint: &dyn Fn() -> Result<(), Error>,
        known_cwd: bool,
    ) -> Result<CandidateEvaluation, Error> {
        self.evaluate_known(
            request,
            checkpoint,
            known_cwd,
            ArgvOrigin::PartialShell,
            None,
            None,
        )
    }

    fn evaluate_known(
        &self,
        request: &Request,
        checkpoint: &dyn Fn() -> Result<(), Error>,
        known_cwd: bool,
        origin: ArgvOrigin<'_>,
        working_files: Option<&crate::location::WorkingFiles>,
        environment: Option<&BTreeMap<String, String>>,
    ) -> Result<CandidateEvaluation, Error> {
        let mut context = Context {
            cwd: request.cwd.clone(),
            environment: environment.cloned(),
            working_files: working_files.cloned(),
        };
        let written =
            self.evaluate_written(request, checkpoint, known_cwd, origin, (&context, None))?;
        if known_cwd
            && let Some(normalized) = directory_fallback(
                request,
                written.unmatched_fallback(),
                self.directory_options(),
                working_files,
                &crate::hub_workspace::ManagedRoots::verifies_workspace,
            )
        {
            context.cwd.clone_from(&normalized.cwd);
            let mut result = self.evaluate_written(
                &normalized,
                checkpoint,
                known_cwd,
                origin,
                (&context, Some(request)),
            )?;
            result.directory_request = Some(normalized);
            return Ok(result);
        }
        Ok(written)
    }

    fn evaluate_written(
        &self,
        request: &Request,
        checkpoint: &dyn Fn() -> Result<(), Error>,
        known_cwd: bool,
        origin: ArgvOrigin<'_>,
        (context, submitted): (&Context, Option<&Request>),
    ) -> Result<CandidateEvaluation, Error> {
        checkpoint()?;
        let input = argv_input(request);
        let now = crate::evidence::policy_now();
        let observer = known_cwd.then(|| {
            crate::location::Observer::new(&input, &request.project, &request.cwd, None)
                .with_access_paths(self.effective.access_paths())
                .with_explicit_access(self.effective.explicit_access())
                .with_working_files(context.working_files.as_ref())
                .with_submitted_request(submitted)
        });
        let facts = policy::rules::Facts {
            input: &input,
            context,
            executable: None,
            now: &now,
            known_cwd,
            known_arguments: !matches!(origin, ArgvOrigin::PartialShell),
            command_environment: match origin {
                ArgvOrigin::Shell(assignments) => assignments,
                _ => None,
            },
            locations: observer.as_ref().map(|observer| observer as &dyn Resources),
            effects: None,
        };
        // Shell-extracted argv can use reported values for ordinary rules.
        // Its original shell request owns exact-request matching.
        let match_exact = matches!(origin, ArgvOrigin::Direct);
        let mut evaluation =
            self.plan
                .evaluate_normalized_input(request, &facts, None, match_exact, checkpoint)?;
        if let Some(observer) = &observer
            && facts.known_arguments
        {
            project_paths(observer, &mut evaluation);
        }
        checkpoint()?;
        Ok(self.candidate(evaluation))
    }
}

/// The normalized form of a request submitted as argv alone.
fn argv_input(request: &Request) -> policy::resolution::normalized::Input {
    policy::resolution::normalized::Input::Argv {
        executable: request.executable.clone(),
        arguments: request.arguments.clone(),
        original_input: serde_json::json!({}),
    }
}

/// A declared directory option can retry a command that only the unmatched
/// fallback decided. An explicit decision for the submitted argv still takes
/// precedence. `scope` supplies the request's protected roots, which a Git
/// file's repository folders in a verified main checkout must stay out of.
fn directory_fallback(
    request: &Request,
    unmatched: bool,
    options: &[DirectoryOption],
    scope: Option<&crate::location::WorkingFiles>,
    verifies: &dyn Fn(&std::path::Path, &std::path::Path) -> bool,
) -> Option<Request> {
    if unmatched {
        let project = std::path::Path::new(&request.project);
        directories::normalize(request, options, &|base, path| {
            crate::location::selector_within(base, path, project, scope, verifies)
        })
    } else {
        None
    }
}

/// Evaluate retained project artifacts and custom rules.
/// No files are read and no scope labels are authenticated by this operation.
///
/// # Errors
/// Rejects invalid composition/request input, missing retained packs, or evaluator limits.
pub fn evaluate(
    inputs: &[(Scope, Snapshot)],
    request: &Request,
) -> Result<CandidateEvaluation, Error> {
    Prepared::new(inputs)?.evaluate(request)
}

/// Refuse a candidate retaining a pack whose required setting is unset,
/// naming the selection and setting.
fn refuse_unset_required(snapshot: &Snapshot) -> Result<(), Error> {
    match snapshot
        .packs
        .iter()
        .find_map(|p| p.unset_required().next().map(|v| (p.id(), v)))
    {
        Some((pack, setting)) => {
            Err(Error::binding(setting, "a required pack setting is unset").in_selection(pack))
        }
        None => Ok(()),
    }
}

/// Borrowed selected artifacts plus complete metadata for repeated pure evaluation.
pub(super) struct Prepared<'a> {
    pub(super) effective: Effective,
    pub(super) packs: Vec<&'a Pack>,
    pub(super) custom: Vec<&'a CustomRules>,
    pub(super) directory_options: Vec<DirectoryOption>,
}

impl<'a> Prepared<'a> {
    pub(super) fn new(inputs: &'a [(Scope, Snapshot)]) -> Result<Self, Error> {
        let [(scope, snapshot)] = inputs else {
            return Err(Error::Contract("exactly one project candidate required"));
        };
        refuse_unset_required(snapshot)?;
        let effective = compose(&[(*scope, snapshot.lock.clone())])?;
        let mut packs = Vec::new();
        for id in effective.selections() {
            let pack = snapshot
                .packs
                .iter()
                .find(|pack| pack.id() == id)
                .ok_or(Error::Contract("effective selection has no retained pack"))?;
            packs.push(pack);
        }
        let custom: Vec<_> = snapshot.custom.iter().collect();
        let directory_options = directories::selected(&packs, &custom)?;
        Ok(Self {
            effective,
            packs,
            custom,
            directory_options,
        })
    }

    /// The decision enforcement makes, including a declared directory option.
    pub(super) fn policy(&self, request: &Request) -> Result<policy::Evaluation, Error> {
        Ok(self.decide(request)?.0)
    }

    /// Like [`Evaluator::evaluate_known`], with the normalized request when a
    /// directory option decided.
    fn decide(&self, request: &Request) -> Result<(policy::Evaluation, Option<Request>), Error> {
        let written = policy::evaluate_selected(&self.packs, &self.custom, request)?;
        let unmatched = written.trusted_exec_fallback();
        // Policy comparison decides hypothetical requests, so it reads no
        // per-user Hub record: a workspace's Git file outside the working
        // folder keeps its written form here.
        if let Some(normalized) = directory_fallback(
            request,
            unmatched,
            &self.directory_options,
            None,
            &|_, _| false,
        ) {
            let evaluation = policy::evaluate_selected(&self.packs, &self.custom, &normalized)?;
            return Ok((evaluation, Some(normalized)));
        }
        Ok((written, None))
    }

    fn evaluate(self, request: &Request) -> Result<CandidateEvaluation, Error> {
        let (evaluation, directory_request) = self.decide(request)?;
        Ok(CandidateEvaluation {
            schema_version: 1,
            mode: "preview",
            trust: "unverified",
            decision: evaluation.decision,
            revision: self.effective.revision()?,
            effective: Arc::new(self.effective),
            evaluation,
            directory_request,
            private_input: false,
        })
    }
}
