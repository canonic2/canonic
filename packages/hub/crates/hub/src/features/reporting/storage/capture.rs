//! Durability and lifetime of one foreground execution within a report.

#[cfg(target_os = "macos")]
use super::super::settings;
use super::super::{
    Agent, Coverage, Evidence, Execution, Facets, MAX_EXECUTIONS, Outcome, Report, Tokens, VERSION,
    model_label,
};
#[cfg(target_os = "macos")]
use super::DIRECTORY;
use super::{Access, Store, exists, remove_if_present};
use crate::workspaces::{Error, Result, model, storage};
#[cfg(target_os = "macos")]
use serde_json::Value;
use serde_json::json;
use std::{
    fs::File,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) struct Measurement {
    root: PathBuf,
    report: String,
    execution: String,
    _lease: File,
    started: Instant,
    ended: Option<Instant>,
    waiting_since: Option<Instant>,
    waiting: Duration,
}

impl Evidence {
    #[cfg(target_os = "macos")]
    pub(crate) fn from_input(input: &Value) -> Result<Self> {
        let evidence: Self = input.get("evidence").map_or_else(
            || Ok(Self::default()),
            |value| serde_json::from_value(value.clone()),
        )?;
        if !evidence.valid_labels() {
            return Err(Error::new(
                "invalid_arguments",
                "Measurement labels must be short identifiers",
            ));
        }
        if let Some(step) = &evidence.step {
            super::super::id(step)?;
        }
        Ok(evidence)
    }

    #[cfg(target_os = "macos")]
    fn verified_step(mut self, root: &Path, state: &model::Registry, workspace: &str) -> Self {
        if let Some(step) = &self.step {
            let known = state
                .workspaces
                .get(workspace)
                .and_then(|workspace| {
                    crate::features::task::storage::load(root, state, workspace).ok()
                })
                .is_some_and(|doc| doc.steps.contains_key(step));
            if !known {
                self.step = None;
            }
        }
        self
    }
}

impl Measurement {
    #[cfg(target_os = "macos")]
    pub(crate) fn begin(
        root: &Path,
        workspace: &str,
        execution: &str,
        agent: Agent,
        measure: Option<bool>,
        evidence: Evidence,
    ) -> Result<Option<Self>> {
        if measure == Some(false) {
            return Ok(None);
        }
        let mut default_is_on = false;
        if measure.is_none() && !exists(&root.join(DIRECTORY))? {
            default_is_on = settings(root)?.measure_by_default;
            if !default_is_on {
                return Ok(None);
            }
        }
        let state = storage::Store::snapshot(root)?;
        let parent =
            crate::workspaces::closure::caller::Caller::current().foreground_relay(&state)?;
        if measure.is_none()
            && parent.is_none()
            && !default_is_on
            && !settings(root)?.measure_by_default
        {
            return Ok(None);
        }
        Self::start(
            root,
            workspace,
            execution,
            agent,
            parent.as_deref(),
            evidence.verified_step(root, &state, workspace),
            measure.is_none() && parent.is_some(),
        )
    }

    pub(in crate::features::reporting) fn start(
        root: &Path,
        workspace: &str,
        execution: &str,
        agent: Agent,
        parent: Option<&str>,
        evidence: Evidence,
        inherit: bool,
    ) -> Result<Option<Self>> {
        let started = Instant::now();
        super::super::id(execution)?;
        let access = if inherit {
            Access::Write
        } else {
            Access::Create
        };
        let Some(store) = Store::open(root, access)? else {
            return Ok(None);
        };
        let parent_report = parent.map(|id| store.parent(id)).transpose()?.flatten();
        // Hold the same lock from inheriting the choice through adding the
        // execution, so deletion cannot change a nested admission to a root.
        if inherit && parent_report.is_none() {
            return Ok(None);
        }
        let started_at = model::now();
        let parent_execution_id = parent
            .filter(|_| parent_report.is_some())
            .map(str::to_owned);
        let mut report = if let Some(report) = parent_report {
            report
        } else {
            let id = format!("{:016x}{}", u64::MAX - started_at, &model::id()?[16..]);
            if exists(&store.record(&id))? {
                return Err(Error::new(
                    "report_identity",
                    "The generated report ID already exists",
                ));
            }
            Report {
                version: VERSION,
                id,
                task_id: workspace.to_owned(),
                workspace_id: workspace.to_owned(),
                omitted_executions: 0,
                executions: Vec::new(),
            }
        };
        if report.executions.len() >= MAX_EXECUTIONS {
            report.omitted_executions = report.omitted_executions.saturating_add(1);
            store.write(&report)?;
            let mut error = Error::new(
                "report_capacity",
                "This report already holds 128 executions. Hub omitted the child measurement.",
            );
            error.context.insert("report_id".into(), json!(report.id));
            return Err(error);
        }
        let lease = store.lease(&report.id)?;
        fs2::FileExt::lock_shared(&lease)?;
        report.executions.push(Execution {
            id: execution.to_owned(),
            workspace_id: workspace.to_owned(),
            parent_execution_id,
            started_at,
            ended_at: None,
            elapsed_ms: None,
            input_wait_ms: None,
            tokens: Tokens::default(),
            facets: Facets {
                evidence,
                agent,
                model: None,
                outcome: Outcome::Incomplete,
                coverage: Coverage::Unknown,
            },
        });
        // Publish the lookup before the canonical intent. The protocol process
        // cannot launch until both exist, and future children verify both.
        let owner = store.owner(execution);
        if exists(&owner)? {
            return Err(Error::new(
                "report_identity",
                "A measurement already owns this execution ID",
            ));
        }
        storage::atomic(&owner, report.id.as_bytes())?;
        store.write(&report).map_err(|mut error| {
            let _ = remove_if_present(&owner);
            error.context.insert("report_id".into(), json!(report.id));
            error
        })?;
        Ok(Some(Self {
            root: root.to_owned(),
            report: report.id,
            execution: execution.to_owned(),
            _lease: lease,
            started,
            ended: None,
            waiting_since: None,
            waiting: Duration::ZERO,
        }))
    }

    pub(crate) fn id(&self) -> &str {
        &self.report
    }

    pub(crate) fn wait_at(&mut self, waiting: bool, at: Instant) {
        match (waiting, self.waiting_since) {
            (true, None) => self.waiting_since = Some(at.max(self.started)),
            (false, Some(start)) => {
                self.waiting += at.saturating_duration_since(start);
                self.waiting_since = None;
            }
            _ => {}
        }
    }

    pub(crate) fn end_at(&mut self, at: Instant) {
        let at = *self.ended.get_or_insert(at);
        self.wait_at(false, at);
    }

    pub(crate) fn finish(
        self,
        outcome: Outcome,
        coverage: Coverage,
        tokens: Tokens,
        model: Option<String>,
    ) -> Result<()> {
        self.settle(Access::Write, outcome, coverage, tokens, model)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn finish_if_available(
        self,
        outcome: Outcome,
        coverage: Coverage,
        tokens: Tokens,
        model: Option<String>,
    ) -> Result<()> {
        self.settle(Access::TryWrite, outcome, coverage, tokens, model)
    }

    fn settle(
        mut self,
        access: Access,
        outcome: Outcome,
        coverage: Coverage,
        tokens: Tokens,
        model: Option<String>,
    ) -> Result<()> {
        let now = Instant::now();
        self.end_at(now);
        let ended = self.ended.expect("measurement ending was set");
        let elapsed = ended.saturating_duration_since(self.started);
        let ended_at = model::now().saturating_sub(now.saturating_duration_since(ended).as_secs());
        let store = Store::open(&self.root, access)?
            .ok_or_else(|| Error::new("report_missing", "The project report store is missing"))?;
        let mut report = store.read(&self.report)?;
        let row = report
            .executions
            .iter_mut()
            .find(|row| row.id == self.execution)
            .ok_or_else(|| Error::new("report_missing", "The report has no matching execution"))?;
        row.ended_at = Some(ended_at);
        row.elapsed_ms = Some(milliseconds(elapsed));
        row.input_wait_ms = Some(milliseconds(self.waiting));
        row.tokens = tokens;
        row.facets.outcome = outcome;
        row.facets.coverage = coverage;
        row.facets.model = model.filter(|model| model_label(model));
        store.write(&report)
    }
}

fn milliseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
