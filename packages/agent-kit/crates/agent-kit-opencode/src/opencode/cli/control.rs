//! Native tooling. Creating a plan cannot start or modify a service.
use super::{Arguments, Connection, Error};
use std::{ffi::OsString, path::Path};

pub enum Plugin<'a> {
    List { builtin: bool },
    Add(&'a str),
    Remove(&'a str),
    Check,
    Update,
}

pub enum Service<'a> {
    Start,
    Status,
    Stop,
    Restart,
    Get(&'a str),
    Set { key: &'a str, value: &'a str },
    Unset(&'a str),
}

pub enum Mcp<'a> {
    List,
    Login(&'a str),
    Logout(&'a str),
    Http {
        id: &'a str,
        url: &'a str,
        global: bool,
    },
    Stdio {
        id: &'a str,
        command: &'a [OsString],
        global: bool,
    },
}

pub enum Tool<'a> {
    Models,
    Paths(Option<&'a str>),
    Reload,
    Plugin(Plugin<'a>),
    Service(Service<'a>),
    Mcp(Mcp<'a>),
    Stats {
        days: Option<u32>,
        project: Option<&'a Path>,
        models: bool,
        cost: bool,
        json: bool,
    },
}

impl Tool<'_> {
    /// Arguments can be visible to other processes. Supply only reviewed
    /// nonsecret settings. Use a private profile for credentials.
    ///
    /// # Errors
    /// Rejects invalid operands, missing MCP commands and unsafe URLs.
    pub fn arguments(&self) -> Result<Arguments, Error> {
        self.arguments_with(Connection::Configured)
    }

    /// # Errors
    /// Rejects invalid operands and connection overrides on commands
    /// that always use local configuration.
    pub fn arguments_with(&self, connection: Connection<'_>) -> Result<Arguments, Error> {
        if !matches!(connection, Connection::Configured)
            && matches!(
                self,
                Self::Paths(_)
                    | Self::Service(_)
                    | Self::Plugin(Plugin::Add(_) | Plugin::Remove(_))
                    | Self::Mcp(Mcp::Http { .. } | Mcp::Stdio { .. })
            )
        {
            return Err(Error::Argument);
        }
        let mut args = Arguments::default();
        match self {
            Self::Models => args.words(&["models"]),
            Self::Reload => args.words(&["reload"]),
            Self::Paths(selector) => {
                args.words(&["debug", "paths"]);
                if let Some(name) = *selector {
                    args.value(name.as_ref())?;
                }
            }
            Self::Plugin(plugin) => plugin.append(&mut args)?,
            Self::Service(service) => service.append(&mut args)?,
            Self::Mcp(mcp) => mcp.append(&mut args, &[])?,
            Self::Stats {
                days,
                project,
                models,
                cost,
                json,
            } => {
                args.words(&["stats"]);
                if let Some(days) = days {
                    args.words(&["--days", &days.to_string()]);
                }
                if let Some(path) = project {
                    args.words(&["--project"]);
                    args.value(path.as_os_str())?;
                }
                if *models {
                    args.words(&["--models"]);
                }
                if *cost {
                    args.words(&["--cost"]);
                }
                if *json {
                    args.words(&["--json"]);
                }
            }
        }
        args.connection(connection)?;
        Ok(args)
    }
}

impl Plugin<'_> {
    /// Limit a package check or update to one reviewed target.
    ///
    /// # Errors
    /// Rejects other plugin operations, invalid targets and invalid URLs.
    pub fn targeted(&self, target: &str, connection: Connection<'_>) -> Result<Arguments, Error> {
        if !matches!(self, Self::Check | Self::Update) {
            return Err(Error::Argument);
        }
        let mut args = Arguments::default();
        self.append(&mut args)?;
        args.value(target.as_ref())?;
        args.connection(connection)?;
        Ok(args)
    }

    fn append(&self, args: &mut Arguments) -> Result<(), Error> {
        args.words(&["plugin"]);
        match *self {
            Self::List { builtin } => {
                args.words(&["list"]);
                if builtin {
                    args.words(&["--builtin"]);
                }
            }
            Self::Add(id) | Self::Remove(id) => {
                args.words(&[if matches!(self, Self::Add(_)) {
                    "add"
                } else {
                    "remove"
                }]);
                args.value(id.as_ref())?;
            }
            Self::Check => args.words(&["check"]),
            Self::Update => args.words(&["update"]),
        }
        Ok(())
    }
}

impl Service<'_> {
    fn append(&self, args: &mut Arguments) -> Result<(), Error> {
        args.words(&["service"]);
        match *self {
            Self::Start => args.words(&["start"]),
            Self::Stop => args.words(&["stop"]),
            Self::Restart => args.words(&["restart"]),
            Self::Status => args.words(&["status"]),
            Self::Get(name) | Self::Unset(name) => {
                args.words(&[if matches!(self, Self::Get(_)) {
                    "get"
                } else {
                    "unset"
                }]);
                args.value(name.as_ref())?;
            }
            Self::Set { key, value } => {
                if key.eq_ignore_ascii_case("password") {
                    return Err(Error::Argument);
                }
                args.words(&["set"]);
                args.value(key.as_ref())?;
                args.value(value.as_ref())?;
            }
        }
        Ok(())
    }
}

impl Mcp<'_> {
    fn add(args: &mut Arguments, id: &str, global: bool) -> Result<(), Error> {
        args.words(&["add"]);
        args.value(id.as_ref())?;
        if global {
            args.words(&["--global"]);
        }
        Ok(())
    }

    pub(super) fn append(
        &self,
        args: &mut Arguments,
        fields: &[(&str, &str)],
    ) -> Result<(), Error> {
        args.words(&["mcp"]);
        match *self {
            Self::List => args.words(&["list"]),
            Self::Login(id) | Self::Logout(id) => {
                args.words(&[if matches!(self, Self::Login(_)) {
                    "auth"
                } else {
                    "logout"
                }]);
                args.value(id.as_ref())?;
            }
            Self::Http { id, url, global } => {
                Self::add(args, id, global)?;
                super::server::validate(url)?;
                args.words(&["--url", url]);
                args.pairs("--header", fields)?;
            }
            Self::Stdio {
                id,
                command,
                global,
            } => {
                Self::add(args, id, global)?;
                args.pairs("--env", fields)?;
                if command.first().is_none_or(|s| s.is_empty())
                    || command.iter().any(|s| s.as_encoded_bytes().contains(&0))
                {
                    return Err(Error::Argument);
                }
                args.words(&["--"]);
                args.0.extend_from_slice(command);
            }
        }
        Ok(())
    }
}
