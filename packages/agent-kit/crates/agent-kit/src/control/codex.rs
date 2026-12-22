//! Codex control socket handshake, inspection, start, steering and archive.
use super::{
    Error, FailureEvidence, Proxy, Reply, Request, Result, Status, proxy::definite_failure,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
#[cfg(test)]
mod tests;
pub struct Observation {
    pub status: Status,
    pub original_status: String,
    pub thread_id: String,
    pub session_id: Option<String>,
    pub workspace: Option<PathBuf>,
    pub turn_id: Option<String>,
}
pub struct CodexHost {
    rpc: Proxy,
    pub home: PathBuf,
    pub user_agent: String,
    service: String,
}
impl CodexHost {
    fn turns(&mut self, thread: &str, limit: usize) -> Result<Vec<Value>> {
        let result = self.rpc.call(
            "thread/turns/list",
            json!({"threadId":thread,"limit":limit,"sortDirection":"desc","itemsView":"notLoaded"}),
        )?;
        let turns = result["data"]
            .as_array()
            .filter(|turns| turns.len() <= limit)
            .ok_or_else(|| {
                Error::new(
                    "agent_unavailable",
                    "Codex omitted a bounded turn metadata page",
                )
            })?;
        Ok(turns.clone())
    }

    /// Open the selected Codex socket and initialize the app-server protocol.
    ///
    /// # Errors
    /// Returns an error for an invalid host, inaccessible socket or failed handshake.
    pub fn connect(host: &str, service: &str, title: &str, version: &str) -> Result<Self> {
        let socket = host
            .strip_prefix("unix://")
            .filter(|path| Path::new(path).is_absolute() && !path.chars().any(char::is_control))
            .ok_or_else(|| {
                Error::new(
                    "agent_unavailable",
                    "Codex host must be an explicit unix:///absolute/control.sock locator",
                )
            })?;
        let mut rpc = Proxy::codex(Path::new(socket))?;
        let reply = rpc.call(
            "initialize",
            json!({"clientInfo":{"name":service,"title":title,"version":version}}),
        )?;
        let home = reply["codexHome"]
            .as_str()
            .filter(|path| Path::new(path).is_absolute())
            .ok_or_else(|| {
                Error::new(
                    "agent_unavailable",
                    "Codex handshake omitted its profile identity",
                )
            })?;
        let identity = Path::new(home).canonicalize()?;
        let user_agent = reply["userAgent"]
            .as_str()
            .ok_or_else(|| Error::new("agent_unavailable", "Codex handshake omitted userAgent"))?
            .to_owned();
        rpc.notify("initialized", json!({}))?;
        Ok(Self {
            rpc,
            home: identity,
            user_agent,
            service: service.to_owned(),
        })
    }
    fn observed(thread: &Value, expected: Option<&str>) -> Result<Observation> {
        let id = thread["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 512)
            .ok_or_else(|| {
                Error::new(
                    "agent_unavailable",
                    "Codex thread metadata omitted identity",
                )
            })?;
        if expected.is_some_and(|expected| expected != id) {
            return Err(Error::new(
                "agent_unverified",
                "host returned another thread identity",
            ));
        }
        let workspace = thread["cwd"].as_str().map(std::path::PathBuf::from);
        if workspace.as_ref().is_none_or(|path| !path.is_absolute()) {
            return Err(Error::new(
                "agent_unavailable",
                "Codex thread metadata omitted an absolute workspace",
            ));
        }
        let original = thread["status"]["type"].as_str().unwrap_or("unknown");
        let flags = thread["status"]["activeFlags"].as_array();
        let waiting =
            |flag: &str| flags.is_some_and(|flags| flags.iter().any(|value| value == flag));
        let status = match original {
            "idle" => Status::Idle,
            "active" if waiting("waitingOnApproval") => Status::WaitingApproval,
            "active" if waiting("waitingOnUserInput") => Status::WaitingUser,
            "active" => Status::Working,
            "systemError" => Status::Failed,
            _ => Status::Unknown,
        };
        Ok(Observation {
            status,
            original_status: original.into(),
            thread_id: id.into(),
            session_id: thread["sessionId"].as_str().map(str::to_owned),
            workspace,
            turn_id: None,
        })
    }
    /// Send a thread request and collect its delivery evidence.
    ///
    /// # Errors
    /// Returns an error if the request cannot be dispatched or the reply cannot be interpreted.
    pub fn request(&mut self, request: Request) -> Result<Reply<Observation>> {
        match request {
            Request::Inspect { thread_id } => {
                let result = self.rpc.call(
                    "thread/read",
                    json!({"threadId":thread_id,"includeTurns":false}),
                )?;
                let mut proof = Self::observed(&result["thread"], Some(&thread_id))?;
                if proof.status.active() {
                    let turns = self.turns(&thread_id, 1)?;
                    proof.turn_id = turns
                        .first()
                        .filter(|turn| turn["status"] == "inProgress")
                        .and_then(|turn| turn["id"].as_str())
                        .filter(|id| !id.is_empty() && id.len() <= 512)
                        .map(str::to_owned);
                }
                Ok(Reply::Observation(proof))
            }
            Request::LookupTurn { thread_id, turn_id } => {
                let found = self.turns(&thread_id, 32)?.iter().any(|turn| {
                    turn["id"] == turn_id
                        && matches!(
                            turn["status"].as_str(),
                            Some("inProgress" | "completed" | "failed" | "interrupted")
                        )
                });
                Ok(Reply::TurnFound {
                    thread_id,
                    turn_id,
                    found,
                })
            }
            Request::Start {
                workspace,
                context,
                model,
            } => {
                let mut params = json!({"cwd":workspace,"serviceName":self.service,"developerInstructions":context});
                if let Some(model) = model {
                    params["model"] = json!(model);
                }
                let result = self.rpc.call("thread/start", params)?;
                Ok(Reply::Observation(Self::observed(&result["thread"], None)?))
            }
            Request::Send {
                thread_id,
                prompt,
                model,
                turn_id,
            } => {
                if turn_id.is_some() && model.is_some() {
                    return Err(definite_failure(
                        Error::new(
                            "agent_capability",
                            "Codex cannot change model while steering an active turn",
                        ),
                        FailureEvidence::NotSent,
                    ));
                }
                let mut params = json!({"threadId":thread_id,"input":[{"type":"text","text":prompt,"text_elements":[]}]});
                let method = if let Some(turn) = turn_id {
                    params["expectedTurnId"] = json!(turn);
                    "turn/steer"
                } else {
                    "turn/start"
                };
                if let Some(model) = model {
                    params["model"] = json!(model);
                }
                let result = self.rpc.call(method, params)?;
                let turn = result["turn"]["id"]
                    .as_str()
                    .or_else(|| result["turnId"].as_str())
                    .ok_or_else(|| {
                        Error::new(
                            "agent_unavailable",
                            "Codex omitted the accepted turn identity",
                        )
                    })?;
                Ok(Reply::Turn {
                    thread_id,
                    turn_id: turn.into(),
                    delivery: if method == "turn/steer" {
                        "steered"
                    } else {
                        "started"
                    }
                    .into(),
                })
            }
            Request::Archive { thread_id } => {
                self.rpc
                    .call("thread/archive", json!({"threadId":thread_id}))?;
                Ok(Reply::Archived)
            }
        }
    }
}
