//! Inert server inspection, usage and remote machine controls.
use super::{Arguments, Connection, Error, Format, server};

pub enum Inspection {
    Agents,
    Config,
}

impl Inspection {
    /// Review the output before disclosure, including redacted config sources.
    ///
    /// # Errors
    /// Rejects invalid server URLs.
    pub fn arguments(&self, connection: Connection<'_>) -> Result<Arguments, Error> {
        let mut args = Arguments::default();
        let name = match self {
            Self::Agents => "agents",
            Self::Config => "config",
        };
        args.words(&["debug", name]);
        args.connection(connection)?;
        Ok(args)
    }
}

#[derive(Default)]
pub enum Period {
    #[default]
    Configured,
    Days(u32),
    Year(u16),
    All,
}

pub enum Detail {
    Models,
    Tools,
    Cost,
    Full,
}

#[derive(Default)]
pub struct Statistics<'a> {
    pub period: Period,
    /// A project ID or "." for the current project.
    pub project: Option<&'a str>,
    pub details: &'a [Detail],
    pub limit: Option<u32>,
    pub format: Format,
}

impl Statistics<'_> {
    /// # Errors
    /// Rejects invalid server URLs, projects, years and zero row limits.
    pub fn arguments(&self, connection: Connection<'_>) -> Result<Arguments, Error> {
        let mut args = Arguments::default();
        args.words(&["stats"]);
        match self.period {
            Period::Configured => {}
            Period::Days(days) => args.words(&["--days", &days.to_string()]),
            Period::Year(year @ 1970..=9999) => args.words(&["--year", &year.to_string()]),
            Period::Year(_) => return Err(Error::Argument),
            Period::All => args.words(&["--all"]),
        }
        args.option("--project", self.project)?;
        for detail in self.details {
            args.words(&[match detail {
                Detail::Models => "--models",
                Detail::Tools => "--tools",
                Detail::Cost => "--cost",
                Detail::Full => "--full",
            }]);
        }
        if let Some(limit) = self.limit {
            if limit == 0 {
                return Err(Error::Argument);
            }
            args.words(&["--limit", &limit.to_string()]);
        }
        if matches!(self.format, Format::Json) {
            args.words(&["--json"]);
        }
        args.connection(connection)?;
        Ok(args)
    }
}

pub enum Target<'a> {
    One(&'a str),
    AllOnline,
}

pub enum Machine<'a> {
    /// Returns a private one-time invitation. Replacing a key revokes the old one.
    Add {
        name: &'a str,
        url: Option<&'a str>,
        replace: bool,
    },
    List,
    Remove(&'a str),
    /// Forcing an update may stop active commands and port forwards.
    Update {
        target: Target<'a>,
        version: Option<&'a str>,
        force: bool,
        wait: bool,
    },
}

impl Machine<'_> {
    /// # Errors
    /// Requires a persistent server. Rejects invalid addresses and operands.
    pub fn arguments(&self, connection: Connection<'_>) -> Result<Arguments, Error> {
        if matches!(connection, Connection::Standalone) {
            return Err(Error::Argument);
        }
        let mut args = Arguments::default();
        args.words(&["machine"]);
        match self {
            Self::List => args.words(&["list"]),
            Self::Add { name, url, replace } => {
                args.words(&["add"]);
                args.value(name.as_ref())?;
                if let Some(url) = url {
                    server::validate(url)?;
                    args.words(&["--url", url]);
                }
                if *replace {
                    args.words(&["--replace"]);
                }
            }
            Self::Remove(name) => {
                args.words(&["remove"]);
                args.value(name.as_ref())?;
            }
            Self::Update {
                target,
                version,
                force,
                wait,
            } => {
                args.words(&["update"]);
                match target {
                    Target::One(name) => args.value(name.as_ref())?,
                    Target::AllOnline => args.words(&["--all"]),
                }
                args.option("--to", *version)?;
                if *force {
                    args.words(&["--force"]);
                }
                if *wait {
                    args.words(&["--wait"]);
                }
            }
        }
        args.connection(connection)?;
        Ok(args)
    }
}
