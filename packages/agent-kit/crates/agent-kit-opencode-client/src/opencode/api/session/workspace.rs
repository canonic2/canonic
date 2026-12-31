//! Direct and Code Mode utilities for sessions and recorded worktrees.
//! Keep one dispatcher per actor. Serialize calls with that actor's other
//! location-dependent work. Stop a batch after a move, even on reply loss.
use super::{Action, Api, Delivery, Error, Request, Response, Session, Value, json};
use crate::opencode::{api::project::Project, approval::Check, definitions::Resource};

pub mod cross;
mod directories;
mod tools;
pub use directories::Directories;
pub use tools::Tool;

pub struct Inspection {
    /// Canonical directory, verified on the server against the listed
    /// strategy, project and filesystem identity.
    pub directory: String,
    /// Use the execution host’s path rules for edit permissions.
    pub windows: bool,
    pub dirty: bool,
    pub active: bool,
}

/// The application reviews all operations, including access to another
/// session before looking it up. Evaluate each permission check against
/// the caller's policy. Saving a proposed pattern requires separate consent.
pub enum Review<'a> {
    Select {
        actor: &'a str,
        target: &'a str,
    },
    Rename {
        session: &'a Value,
        title: &'a str,
        check: Check<'a>,
    },
    Move {
        session: &'a Value,
        directory: &'a str,
        check: Check<'a>,
    },
    List {
        project: &'a Value,
    },
    Create {
        project: &'a Value,
        name: &'a str,
        check: Check<'a>,
    },
    Remove {
        project: &'a Value,
        entry: &'a Value,
        check: Check<'a>,
        dirty: bool,
        force: bool,
    },
}

pub trait Host {
    fn approve(&mut self, review: Review<'_>) -> bool;
    /// Resolve a proposed path relative to the selected session on the
    /// server. Verify access to external directories, including any
    /// exceptions for this project's registered worktrees. Return a
    /// canonical absolute directory on that platform. On the server
    /// use [`Directories::resolve`] with verified project roots.
    ///
    /// # Errors
    /// Reject an invalid, inaccessible or ambiguous location.
    fn resolve(&mut self, base: &str, input: &str) -> Result<String, Error>;
    /// Check the listed checkout on the server and detect active users.
    ///
    /// # Errors
    /// Reject missing, replaced, canonical or unverifiable checkouts.
    fn inspect(&mut self, project: &Value, entry: &Value) -> Result<Inspection, Error>;
    /// Send on the authenticated server. Recheck permissions and file
    /// identity at the point of mutation. Never replay a lost write.
    ///
    /// # Errors
    /// Propagate cancellation, authorization and transport failures.
    fn send(&mut self, request: Request) -> Result<Response, Error>;
}

pub struct Workspace<'a> {
    api: &'a Api<'a>,
    actor: String,
    project: String,
    directory: String,
    pending: Option<(String, String)>,
}

fn directory<'a>(session: &'a Session<'_>) -> Result<&'a str, Error> {
    session.info()["location"]["directory"]
        .as_str()
        .ok_or(Error::Response)
}

fn permit(host: &mut impl Host, review: Review<'_>) -> Result<(), Error> {
    if host.approve(review) {
        Ok(())
    } else {
        Err(Error::Parameters)
    }
}

fn session_check<'a>(action: &'static str, resource: Resource<'a>) -> Check<'a> {
    Check {
        action,
        resource,
        remember: Some("*"),
    }
}

// Interpret paths on the server, which can run a different OS.
fn path_resource(path: &str) -> Result<Resource<'_>, Error> {
    if path.chars().any(char::is_control) {
        return Err(Error::Parameters);
    }
    let unc = path.starts_with(r"\\") || path.starts_with("//");
    if !unc && path.starts_with('/') {
        if path.split('/').any(|part| matches!(part, "." | "..")) {
            return Err(Error::Parameters);
        }
        return Ok(Resource::Path(path));
    }
    let drive = matches!(
        path.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
    );
    let mut parts = path.split(['/', '\\']);
    if !(drive || unc && parts.clone().skip(2).take_while(|s| !s.is_empty()).count() >= 2)
        || parts.any(|part| matches!(part, "." | ".."))
    {
        return Err(Error::Parameters);
    }
    Ok(Resource::WindowsPath(path))
}

fn field<'a>(args: &'a Value, name: &str) -> Result<&'a str, Error> {
    args[name]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
        .ok_or(Error::Parameters)
}

impl<'a> Session<'a> {
    /// Start a batch from the last confirmed session location. Reopen current
    /// state after a restart, including any unresolved move receipts.
    ///
    /// # Errors
    /// Rejects an incomplete session binding.
    pub fn workspace(&self) -> Result<Workspace<'a>, Error> {
        Ok(Workspace {
            api: self.api,
            actor: self.id().into(),
            project: field(self.info(), "projectID")?.into(),
            directory: directory(self)?.into(),
            pending: None,
        })
    }
}

impl<'a> Workspace<'a> {
    /// Save the expected destination when suspending or recovering a call.
    #[must_use]
    pub fn pending_move(&self) -> Option<(&str, &str)> {
        self.pending
            .as_ref()
            .map(|(id, dir)| (id.as_str(), dir.as_str()))
    }

    /// Restore a move barrier from the application's own trusted receipt
    /// after reopening a session. This never resends the original move.
    ///
    /// # Errors
    /// Refuses a second unresolved receipt or malformed identifiers.
    pub fn expect_move(&mut self, id: &str, destination: &str) -> Result<(), Error> {
        if self.pending.is_some()
            || !id.starts_with("ses")
            || !super::super::segment(id)
            || destination.trim().is_empty()
            || destination.contains('\0')
        {
            return Err(Error::Parameters);
        }
        self.pending = Some((id.into(), destination.into()));
        Ok(())
    }

    /// Check whether the server applied a queued move. Only a matching
    /// destination reopens dispatch. A move to a different project needs
    /// a new session binding before exposing that project's worktrees.
    ///
    /// # Errors
    /// Refuses missing pending state, a changed project or a failed read.
    pub fn confirm_move(&mut self, host: &mut impl Host) -> Result<bool, Error> {
        let (id, dir) = self.pending_move().ok_or(Error::Parameters)?;
        self.select(id, host)?;
        let target = self.api.open_session(id, |r| host.send(r))?;
        if directory(&target)? != dir {
            return Ok(false);
        }
        if id == self.actor {
            if target.info()["projectID"] != self.project {
                return Err(Error::Response);
            }
            self.directory = dir.into();
        }
        self.pending = None;
        Ok(true)
    }

    fn select(&self, id: &str, host: &mut impl Host) -> Result<(), Error> {
        if id != self.actor {
            permit(
                host,
                Review::Select {
                    actor: &self.actor,
                    target: id,
                },
            )?;
        }
        Ok(())
    }

    fn project(&self, host: &mut impl Host) -> Result<Project<'a>, Error> {
        self.api
            .projects(false, |r| host.send(r))?
            .into_iter()
            .find(|p| p.id() == self.project)
            .ok_or(Error::Response)
    }

    fn current(&self, host: &mut impl Host) -> Result<Session<'a>, Error> {
        if self.pending.is_some() {
            return Err(Error::Parameters);
        }
        let actor = self.api.open_session(&self.actor, |r| host.send(r))?;
        if directory(&actor)? != self.directory || actor.info()["projectID"] != self.project {
            return Err(Error::Response);
        }
        Ok(actor)
    }

    fn revalidate(
        &self,
        actor: &Session<'_>,
        target: &Session<'_>,
        host: &mut impl Host,
    ) -> Result<(), Error> {
        super::unchanged(actor, &self.current(host)?)?;
        if target.id() != actor.id() {
            super::unchanged(
                target,
                &self.api.open_session(target.id(), |r| host.send(r))?,
            )?;
        }
        Ok(())
    }

    /// Run the same handler for both registered names. A queued move
    /// returns a receipt. Wait for a later boundary before confirming it.
    ///
    /// # Errors
    /// Refuses unknown arguments, changed scope, an unresolved move,
    /// unavailable worktrees, denied reviews and failed service requests.
    pub fn run(&mut self, name: &str, args: &Value, host: &mut impl Host) -> Result<Value, Error> {
        let tool = Tool::parse(name, args)?;
        let actor = self.current(host)?;
        match tool {
            Tool::Rename | Tool::Move => {
                let other;
                let id = args["sessionID"].as_str().unwrap_or(&self.actor);
                let target = if id == self.actor {
                    &actor
                } else {
                    self.select(id, host)?;
                    other = self.api.open_session(id, |r| host.send(r))?;
                    &other
                };
                if tool == Tool::Rename {
                    let title = field(args, "title")?.trim();
                    permit(
                        host,
                        Review::Rename {
                            session: target.info(),
                            title,
                            check: session_check("opencode_session_rename", Resource::Literal(id)),
                        },
                    )?;
                    self.revalidate(&actor, target, host)?;
                    target.apply(Action::Update(json!({"title":title})), |r| host.send(r))?;
                    return Ok(json!({"sessionID":id,"title":title}));
                }
                let path = host.resolve(directory(target)?, field(args, "directory")?.trim())?;
                permit(
                    host,
                    Review::Move {
                        session: target.info(),
                        directory: &path,
                        check: session_check("opencode_session_move", path_resource(&path)?),
                    },
                )?;
                self.revalidate(&actor, target, host)?;
                self.pending = Some((id.into(), path.clone()));
                target.apply(Action::Move(&path, Delivery::Queue), |r| host.send(r))?;
                Ok(json!({"sessionID":id,"directory":path,"queued":true}))
            }
            Tool::Create => self.create_worktree(args, host),
            Tool::List => {
                let project = self.project(host)?;
                permit(
                    host,
                    Review::List {
                        project: project.info(),
                    },
                )?;
                let rows = project.worktrees(|r| host.send(r))?;
                let mut entries = Vec::new();
                for row in rows {
                    let mut result = json!({"directory":row.info()["directory"]});
                    if let Some(strategy) = row.info().get("strategy") {
                        if !strategy.is_string() {
                            return Err(Error::Response);
                        }
                        result["strategy"].clone_from(strategy);
                    }
                    entries.push(result);
                }
                Ok(Value::Array(entries))
            }
            Tool::Remove => self.remove(args, host),
        }
    }

    fn project_root(&self, project: &Project<'_>, host: &mut impl Host) -> Result<String, Error> {
        let location = self.api.location(Some(&self.directory), |r| host.send(r))?;
        if location.directory() != self.directory
            || location.project()["id"] != self.project
            || location.project()["canonical"] != project.info()["canonical"]
        {
            return Err(Error::Response);
        }
        Ok(field(location.project(), "directory")?.into())
    }

    fn create_worktree(&self, args: &Value, host: &mut impl Host) -> Result<Value, Error> {
        let project = self.project(host)?;
        let name = field(args, "name")?;
        let root = self.project_root(&project, host)?;
        permit(
            host,
            Review::Create {
                project: project.info(),
                name,
                check: Check {
                    action: "edit",
                    resource: path_resource(&root)?,
                    remember: None,
                },
            },
        )?;
        self.current(host)?;
        if self.project_root(&project, host)? != root {
            return Err(Error::Response);
        }
        let directory = project.create_worktree(json!({"name":name}), |r| host.send(r))?;
        Ok(json!({"directory":directory}))
    }

    fn remove(&self, args: &Value, host: &mut impl Host) -> Result<Value, Error> {
        let project = self.project(host)?;
        let dir = host.resolve(&self.directory, field(args, "directory")?)?;
        let force = args["force"].as_bool().unwrap_or(false);
        if dir == self.directory || project.info()["canonical"] == dir {
            return Err(Error::Parameters);
        }
        let rows = project.worktrees(|r| host.send(r))?;
        let entry = rows
            .iter()
            .find(|row| row.info()["directory"] == dir)
            .ok_or(Error::Response)?;
        let snapshot = host.inspect(project.info(), entry.info())?;
        if snapshot.directory != dir || snapshot.active || (snapshot.dirty && !force) {
            return Err(Error::Parameters);
        }
        let resource = if snapshot.windows {
            Resource::WindowsPath(&dir)
        } else {
            Resource::Path(&dir)
        };
        let check = Check {
            action: "edit",
            resource,
            remember: None,
        };
        permit(
            host,
            Review::Remove {
                project: project.info(),
                entry: entry.info(),
                check,
                dirty: snapshot.dirty,
                force,
            },
        )?;
        let fresh = self.project(host)?;
        if fresh.info() != project.info() {
            return Err(Error::Response);
        }
        let verified = fresh
            .worktrees(|r| host.send(r))?
            .into_iter()
            .find(|row| row.info() == entry.info())
            .ok_or(Error::Response)?;
        let latest = host.inspect(fresh.info(), verified.info())?;
        if latest.directory != dir
            || latest.windows != snapshot.windows
            || latest.dirty != snapshot.dirty
            || latest.active
        {
            return Err(Error::Response);
        }
        verified.remove(force, |r| host.send(r))?;
        Ok(json!({"directory":dir,"removed":true}))
    }
}
