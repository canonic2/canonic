//! Semantic operations on an already admitted Driver Kit desktop session.
//! The host selects the process, isolation policy and artifact sink.
use canonic_driver_kit_desktop::{Action, Backend, Session};
use canonic_driver_kit_selectors::element::{Element, Selector};
use canonic_workflow_kit_engine::{Completion, FailureKind};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    title: String,
}

/// A step cannot launch, attach to, or change the policy of a session.
pub struct Command(Kind);

enum Kind {
    Capture(String),
    Control(Element, Option<Action>),
}

impl Command {
    /// # Errors
    /// Refuse unknown fields, non-semantic input and malformed selectors.
    pub fn decode(operation: &str, mut args: Value) -> Result<Self, &'static str> {
        let invalid = "Invalid desktop arguments";
        let fields = args.as_object_mut().ok_or(invalid)?;
        if operation == "screenshot" {
            let window: Window = serde_json::from_value(args).map_err(|_| invalid)?;
            if window.title.is_empty() {
                return Err(invalid);
            }
            return Ok(Self(Kind::Capture(window.title)));
        }
        let target: Selector = serde_json::from_value(fields.remove("element").ok_or(invalid)?)
            .map_err(|_| invalid)?;
        let element = target.element().map_err(|_| invalid)?;
        let action = if operation == "read" && fields.is_empty() {
            None
        } else {
            if fields
                .insert("kind".into(), Value::String(operation.into()))
                .is_some()
            {
                return Err(invalid);
            }
            Some(serde_json::from_value(args).map_err(|_| invalid)?)
        };
        if let Some(Action::SetValue { value }) = &action
            && (value.len() > 65_536 || value.contains('\0'))
        {
            return Err(invalid);
        }
        Ok(Self(Kind::Control(element, action)))
    }

    /// Execute on the host's bounded desktop worker. Screenshots go only to
    /// the approved sink, which returns an artifact identifier.
    pub fn execute<B: Backend>(
        self,
        session: &mut Session<B>,
        save: impl FnOnce(Vec<u8>) -> Option<String>,
    ) -> Completion {
        let failed = || {
            Completion::Failure(
                FailureKind::Failed,
                "Desktop observation unavailable".into(),
            )
        };
        match self.0 {
            Kind::Capture(title) => session
                .capture(&title)
                .ok()
                .and_then(save)
                .map_or_else(failed, |id| Completion::Success(json!({"artifact":id}))),
            Kind::Control(element, action) => {
                if let Some(action) = action {
                    // Only report a definite refusal before entering the action.
                    // The backend can lose a reply after performing the input.
                    if !matches!(session.read(&element),Ok(control) if control.enabled) {
                        return failed();
                    }
                    return match session.act(&element, &action) {
                        Ok(()) => Completion::Success(Value::Null),
                        Err(_) => Completion::Failure(
                            FailureKind::Unknown,
                            "Desktop action outcome unknown".into(),
                        ),
                    };
                }
                session.read(&element).map_or_else(|_|failed(),|c|Completion::Success(json!({
                    "role":c.role,"identifier":c.identifier,"name":c.name,"value":c.value,"enabled":c.enabled
                })))
            }
        }
    }
}
