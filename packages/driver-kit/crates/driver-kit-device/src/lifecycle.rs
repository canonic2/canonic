//! App launch, restart and observed readiness: stage records and readiness rules.
//!
//! Restart is terminate then launch. Each stage is recorded as it finishes, and
//! a failure reports the stages that completed; nothing here repeats a stage.
//! Readiness is an observed condition (the app's window in the foreground and,
//! optionally, a matching accessibility element), never process creation.
use crate::ui::Query;
use canonic_driver_kit_core::error::{Error, Result};
use serde_json::{Map, Value, json};
use std::{future::Future, time::Duration};
use tokio::time::Instant;

pub const DEFAULT_READINESS: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(250);

/// A caller's request to observe readiness after launch.
pub struct Readiness {
    element: Option<Query>,
    pub timeout: Duration,
}

impl Readiness {
    /// Parses the optional `readiness` argument; absence means no observation.
    /// # Errors
    /// Rejects invalid deadlines and element queries.
    pub fn parse(args: &Value) -> Result<Option<Self>> {
        let Some(value) = args.get("readiness") else {
            return Ok(None);
        };
        let object = value
            .as_object()
            .ok_or_else(|| Error::invalid("readiness must be an object"))?;
        if let Some(key) = object
            .keys()
            .find(|key| !matches!(key.as_str(), "element" | "timeoutMs"))
        {
            return Err(Error::invalid(format!(
                "readiness.{key} is not supported; use element and timeoutMs"
            )));
        }
        let timeout = match object.get("timeoutMs") {
            None => DEFAULT_READINESS,
            Some(value) => Duration::from_millis(
                value
                    .as_u64()
                    .filter(|ms| (100..=30_000).contains(ms))
                    .ok_or_else(|| Error::invalid("readiness.timeoutMs must be 100..30000"))?,
            ),
        };
        let element = object
            .get("element")
            .map(|query| {
                let query: Query = serde_json::from_value(query.clone())
                    .map_err(|_| Error::invalid("Invalid readiness.element query"))?;
                query.validate()?;
                Ok::<_, Error>(query)
            })
            .transpose()?;
        Ok(Some(Self { element, timeout }))
    }
    #[must_use]
    pub fn condition(&self) -> &'static str {
        if self.element.is_some() {
            "foreground_element"
        } else {
            "foreground"
        }
    }
    /// Whether observations must include the accessibility tree.
    #[must_use]
    pub fn needs_tree(&self) -> bool {
        self.element.is_some()
    }
}

/// Launch arguments are data passed to the app, at most 64 of 4096 bytes each.
/// # Errors
/// Reject arguments outside these bounds or containing NUL.
pub fn launch_arguments(args: &Value) -> Result<Vec<String>> {
    let values: Vec<String> = match args.get("args") {
        Some(values) => serde_json::from_value(values.clone())
            .map_err(|_| Error::invalid("args must be an array of strings"))?,
        None => Vec::new(),
    };
    if values.len() > 64
        || values
            .iter()
            .any(|value| value.len() > 4096 || value.contains('\0'))
    {
        return Err(Error::invalid("Launch argument limit exceeded"));
    }
    Ok(values)
}

/// One readiness observation supplied by a platform adapter.
pub struct Observed {
    /// The launched app owns the foreground window.
    pub foreground: bool,
    /// Platform evidence for the foreground decision, such as the focused package.
    pub evidence: Value,
    /// The accessibility tree, present when [`Readiness::needs_tree`] asked for it.
    pub root: Option<Value>,
}

/// Polls `observe` until the condition holds or the readiness deadline passes.
/// Observation errors are retried within the deadline and reported if it expires.
/// # Errors
/// Returns the last observation on timeout.
pub async fn wait<F, Fut>(readiness: &Readiness, mut observe: F) -> Result<Value>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Observed>>,
{
    let result = poll(readiness.timeout, || {
        let future = observe();
        async move {
            let observed = future.await?;
            let element = match (&readiness.element, &observed.root) {
                (None, _) => Some(Value::Null),
                (Some(query), Some(root)) if observed.foreground => {
                    query.find_matches(root, 1)?.0.pop()
                }
                _ => None,
            };
            let satisfied = observed.foreground && element.is_some();
            let mut evidence = json!({"observed":observed.evidence});
            if let Some(element) = element.filter(|element| !element.is_null()) {
                evidence["element"] = element;
            }
            Ok((satisfied, evidence))
        }
    })
    .await;
    match result {
        Ok(mut report) => {
            report["state"] = json!("ready");
            report["condition"] = json!(readiness.condition());
            let evidence = report["evidence"].take();
            report["observed"] = evidence["observed"].clone();
            if let Some(element) = evidence.get("element") {
                report["element"] = element.clone();
            }
            Ok(report)
        }
        Err(error) => {
            let mut report = error.details.unwrap_or_default();
            report["state"] = json!("not_ready");
            report["condition"] = json!(readiness.condition());
            report["lastObserved"] = report["lastObserved"]["observed"].clone();
            Err(Error::new(
                "APP_NOT_READY",
                "The app did not reach the requested readiness condition before its deadline",
            )
            .details(json!({"readiness":report})))
        }
    }
}

/// Shared bounded observation loop; it never owns or repeats a mutation.
/// # Errors
/// Returns a timeout with any last error and observation.
pub async fn poll<F, Fut>(timeout: Duration, mut observe: F) -> Result<Value>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(bool, Value)>>,
{
    let start = Instant::now();
    let deadline = start
        .checked_add(timeout)
        .ok_or_else(|| Error::invalid("invalid wait timeout"))?;
    let mut attempts = 0u32;
    let mut last = Value::Null;
    let mut last_error = None;
    loop {
        attempts += 1;
        match tokio::time::timeout_at(deadline, observe()).await {
            Ok(Ok((satisfied, evidence))) => {
                last_error = None;
                if satisfied {
                    return Ok(
                        json!({"state":"satisfied","elapsedMs":start.elapsed().as_millis(),"attempts":attempts,"evidence":evidence}),
                    );
                }
                last = evidence;
            }
            Ok(Err(error)) => last_error = Some(error),
            Err(_) => break,
        }
        if Instant::now() + POLL >= deadline {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    let mut report = json!({"state":"unsatisfied","elapsedMs":start.elapsed().as_millis(),"attempts":attempts,"lastObserved":last});
    if let Some(error) = last_error {
        report["lastError"] = json!(error);
    }
    Err(Error::new(
        "TIMEOUT",
        "The requested condition was not established before its deadline",
    )
    .details(report))
}

/// Ordered stage outcomes of one launch or restart command.
pub struct Stages {
    operation: &'static str,
    stages: Map<String, Value>,
}

impl Stages {
    /// Restart records terminate, launch and readiness; launch omits terminate.
    #[must_use]
    pub fn new(restart: bool, readiness: bool) -> Self {
        let mut stages = Map::new();
        if restart {
            stages.insert("terminate".into(), json!({"state":"not_started"}));
        }
        stages.insert("launch".into(), json!({"state":"not_started"}));
        stages.insert(
            "readiness".into(),
            json!({"state":if readiness {"not_started"} else {"not_requested"}}),
        );
        Self {
            operation: if restart { "restart" } else { "launch" },
            stages,
        }
    }
    /// Records a finished stage. A failure keeps the earlier stages, marks this
    /// one failed and returns the cause's code with every stage in its details.
    /// # Errors
    /// Returns the stage failure with completed stages attached.
    pub fn record(&mut self, stage: &str, result: Result<Value>) -> Result<()> {
        match result {
            Ok(value) => {
                let mut entry = json!({"state":"completed"});
                if let Some(object) = value.as_object() {
                    for (key, value) in object {
                        entry[key] = value.clone();
                    }
                }
                if stage == "readiness" {
                    entry["state"] = json!("ready");
                }
                self.stages.insert(stage.into(), entry);
                Ok(())
            }
            Err(error) => {
                let entry = if stage == "readiness" {
                    error
                        .details
                        .as_ref()
                        .map_or_else(|| json!({"state":"not_ready"}), |d| d["readiness"].clone())
                } else {
                    json!({"state":"failed","error":{"code":error.code,"message":error.message}})
                };
                self.stages.insert(stage.into(), entry);
                let completed: Vec<_> = self
                    .stages
                    .iter()
                    .filter(|(_, value)| value["state"] == "completed")
                    .map(|(name, _)| name.as_str())
                    .collect();
                let mut details = json!({"stages":self.stages,"replayed":false});
                if stage != "readiness"
                    && let Some(cause) = &error.details
                {
                    details["cause"] = cause.clone();
                }
                Err(Error {
                    message: format!(
                        "App {} stopped at its {stage} stage (completed: {}); no stage was repeated. {}",
                        self.operation,
                        if completed.is_empty() {
                            "none".into()
                        } else {
                            completed.join(", ")
                        },
                        error.message
                    ),
                    details: Some(details),
                    ..error
                })
            }
        }
    }
    #[must_use]
    pub fn finish(self) -> Value {
        Value::Object(self.stages)
    }
}
