use super::{Claim, Source};
use crate::opencode::api::{Error, session::Session};
use serde_json::{Value, json};

/// A freshly authorized target. For a child, check the current parent
/// and the returned session against the independently approved selection.
#[derive(Clone, Copy)]
pub enum Target<'a> {
    Session(&'a Value),
    Child {
        creator: &'a Value,
        child: &'a Value,
        agent: &'a str,
        model: Option<&'a Value>,
    },
}

pub enum Admission {
    /// Submit this synthetic message once under its stable ID.
    Submit(Value),
    /// Keep the previous inbox item. Only wake an unreverted session.
    Pending {
        wake: bool,
    },
    Oversized,
}

impl Claim {
    #[must_use]
    pub fn child_id(&self) -> String {
        format!("ses_{}_{}", self.record().0.id, self.number())
    }

    fn check<'a>(&self, target: Target<'a>) -> Result<&'a Value, Error> {
        let row = &self.record().0;
        let code = row.action["type"] == "code";
        if !code && row.action["type"] != "prompt" {
            return Err(Error::Parameters);
        }
        let to = &row.action["to"];
        let info = match target {
            Target::Session(info) => {
                let key = if code {
                    row.session_id.as_deref()
                } else {
                    to["session"].as_str()
                }
                .ok_or(Error::Parameters)?;
                Session::check_owner(info, Some(key))?;
                info
            }
            Target::Child {
                creator,
                child,
                agent,
                model,
            } => {
                let parent = row.session_id.as_deref().ok_or(Error::Parameters)?;
                Session::check_owner(creator, Some(parent))?;
                Session::check_owner(child, Some(&self.child_id()))?;
                if (!code
                    && (to["subagent"] != agent || (to.get("model").is_some() && model.is_none())))
                    || agent.is_empty()
                    || creator["projectID"] != row.project_id
                    || child["parentID"] != parent
                    || child["agent"] != agent
                    || child["location"] != creator["location"]
                    || child["permissions"] != creator["permissions"]
                    || model.is_some_and(|expected| {
                        !crate::opencode::api::session::same_model(&child["model"], expected)
                    })
                {
                    return Err(Error::Response);
                }
                child
            }
        };
        if info["projectID"] != row.project_id {
            return Err(Error::Response);
        }
        Ok(info)
    }

    /// Prepare a reviewed prompt or accepted code handoff. The host
    /// checks liveness, model resolution, grants and current permissions,
    /// supplies all wording and chooses whether to include any event data.
    /// Pass the current inbox of the selected session under the same lock
    /// as message admission. Check the exact target against a code return.
    ///
    /// # Errors
    /// Rejects unrelated targets, empty prompts and inconsistent inboxes.
    pub fn prompt(
        &self,
        target: Target<'_>,
        text: &str,
        description: Option<&str>,
        inbox: &[Value],
        late_after_ms: u64,
    ) -> Result<Admission, Error> {
        let direct = matches!(target, Target::Session(_));
        let session = self.check(target)?;
        if text.trim().is_empty() || inbox.iter().any(|item| item["sessionID"] != session["id"]) {
            return Err(Error::Parameters);
        }
        let row = &self.record().0;
        let code = row.action["type"] == "code";
        let event = matches!(self.source, Source::Event { .. });
        if !code && event && text.len() > 32 * 1024 {
            return Ok(Admission::Oversized);
        }
        if direct
            && !event
            && !code
            && row
                .last_message_id
                .as_deref()
                .is_some_and(|id| inbox.iter().any(|item| item["id"] == id))
        {
            return Ok(Admission::Pending {
                wake: session["revert"].is_null(),
            });
        }
        let number = self.number();
        let suffix = if code { "_send" } else { "" };
        let mut context = json!({"id":row.id,"name":row.name,"run":number,"dueAt":self.due(),"late":self.late(late_after_ms)});
        match self.source {
            Source::Manual => context["trigger"] = "manual".into(),
            Source::Scheduled => context["trigger"] = "schedule".into(),
            Source::Event { .. } => {
                context["trigger"] = "event".into();
                context["server"].clone_from(&row.trigger["server"]);
                context["event"].clone_from(&row.trigger["event"]);
            }
        }
        let mut request = json!({
            "sessionID":session["id"],"id":format!("msg_{}_{number}{suffix}",row.id),
            "text":text,"delivery":"steer","metadata":{"source":"automation","automation":context}
        });
        if let Some(label) = description {
            request["description"] = label.into();
        }
        Ok(Admission::Submit(request))
    }
}
