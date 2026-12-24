//! Project a confirmed session move into other location-bound services.
//! Feed authenticated events in order, once per local projection.
use super::{Error, Value, identifier};

/// Destination from the event data. The envelope can describe the source.
pub struct Move<'a> {
    session: &'a str,
    project: Option<&'a str>,
    directory: String,
    reported: &'a str,
    workspace: Option<&'a str>,
}

fn optional<'a>(value: &'a Value, key: &str) -> Result<Option<&'a str>, Error> {
    value
        .get(key)
        .map(|s| {
            s.as_str()
                .filter(|v| !v.trim().is_empty() && !v.chars().any(char::is_control))
                .ok_or(Error::Response)
        })
        .transpose()
}

fn workspace(location: &Value) -> Result<Option<&str>, Error> {
    let id = optional(location, "workspaceID")?;
    if id.is_some_and(|s| !super::super::location::workspace_id(s)) {
        return Err(Error::Response);
    }
    Ok(id)
}

// Match the service key on the server without consulting this machine's
// filesystem. Preserve drive spelling, UNC share roots and case.
fn directory(location: &Value) -> Result<String, Error> {
    let path = optional(location, "directory")?.ok_or(Error::Response)?;
    let windows = !path.starts_with('/');
    let path = if windows {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    };
    let mut parts = path.split('/').filter(|s| !s.is_empty() && *s != ".");
    let root = if !windows {
        "/".to_owned()
    } else if path.starts_with("//") {
        let host = parts.next().ok_or(Error::Response)?;
        let share = parts.next().ok_or(Error::Response)?;
        if host == ".." || share == ".." {
            return Err(Error::Response);
        }
        format!("//{host}/{share}/")
    } else if matches!(path.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', b'/', ..]) {
        let _ = parts.next();
        path[..3].to_owned()
    } else {
        return Err(Error::Response);
    };
    let mut stack = Vec::new();
    for part in parts {
        if part == ".." {
            let _ = stack.pop();
        } else {
            stack.push(part);
        }
    }
    Ok(root + &stack.join("/"))
}

impl<'a> Move<'a> {
    /// Decode a native `session.moved` event. Older records may omit the project.
    ///
    /// # Errors
    /// Rejects malformed identities and non-absolute locations.
    pub fn from_event(event: &'a Value) -> Result<Self, Error> {
        if event["type"] != "session.moved" {
            return Err(Error::Response);
        }
        let data = &event["data"];
        Ok(Self {
            session: identifier(&data["sessionID"], "ses")?,
            project: optional(data, "projectID")?,
            directory: directory(&data["location"])?,
            reported: data["location"]["directory"]
                .as_str()
                .ok_or(Error::Response)?,
            workspace: workspace(&data["location"])?,
        })
    }

    #[must_use]
    pub fn session(&self) -> &str {
        self.session
    }

    /// Match the destination service, including its workspace identity.
    /// This is a lexical comparison only. Never use it to authorize access.
    ///
    /// # Errors
    /// Rejects an invalid current service location.
    pub fn arrives_at(&self, location: &Value) -> Result<bool, Error> {
        let current = workspace(location)?;
        Ok(self.directory == directory(location)? && self.workspace == current)
    }

    /// Retarget a batch of local automation snapshots atomically. Review
    /// permissions again before executing in the new project. Remote rows,
    /// timestamps, target sessions and schedules are untouched. Local
    /// timers follow the directory except for fixed shell commands.
    ///
    /// # Errors
    /// Rejects malformed actions on this session before changing any row.
    pub fn retarget(&self, rows: &mut [Value]) -> Result<usize, Error> {
        if self.project.is_none() && self.workspace.is_some() {
            return Ok(0);
        }
        let mut changes = Vec::new();
        for row in rows {
            if row["sessionID"] != self.session {
                continue;
            }
            let action = &row["action"];
            match action["type"].as_str() {
                Some("prompt") => {
                    let to = &action["to"];
                    match (optional(to, "session")?, optional(to, "subagent")?) {
                        (Some(id), None) if id != self.session => continue,
                        (Some(_), None) | (None, Some(_)) => {}
                        _ => return Err(Error::Response),
                    }
                }
                Some("code" | "shell") => {}
                _ => return Err(Error::Response),
            }
            let project = self.project.filter(|id| row["projectID"] != *id);
            let relocate = self.workspace.is_none()
                && action["type"] != "shell"
                && match row["trigger"]["type"].as_str() {
                    Some("event") => false,
                    Some("at" | "every" | "cron") => row["directory"] != self.reported,
                    _ => return Err(Error::Response),
                };
            if relocate || project.is_some() {
                changes.push((row, project, relocate));
            }
        }
        let count = changes.len();
        for (row, project, relocate) in changes {
            if let Some(id) = project {
                row["projectID"] = id.into();
            }
            if relocate {
                row["directory"] = self.reported.into();
            }
        }
        Ok(count)
    }
}
