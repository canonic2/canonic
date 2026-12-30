//! Inert native configuration and private transfer plans.
use super::{Account, Arguments, Connection, Error, Mcp, server};
use std::path::Path;

/// Each export contains live credential values. The application must
/// authorize the source and destination and protect all input and output.
pub enum Transfer<'a> {
    ImportStdin,
    ImportFile(&'a Path),
    ExportIntegration(&'a str),
    ExportAll,
}

impl Transfer<'_> {
    /// # Errors
    /// Rejects invalid server addresses and ambiguous integration IDs or paths.
    pub fn arguments(&self, connection: Connection<'_>) -> Result<Arguments, Error> {
        let mut args = Arguments::default();
        args.words(&["auth"]);
        match self {
            Self::ImportStdin => args.words(&["import"]),
            Self::ImportFile(path) => {
                args.words(&["import"]);
                args.value(path.as_os_str())?;
            }
            Self::ExportIntegration(provider) => {
                args.words(&["export"]);
                if provider.trim().is_empty() {
                    return Err(Error::Argument);
                }
                args.value(provider.as_ref())?;
            }
            Self::ExportAll => args.words(&["export"]),
        }
        args.connection(connection)?;
        Ok(args)
    }
}

impl Account<'_> {
    /// Supply nonsecret setup-form answers to a native login. The process
    /// arguments may be visible to other users. Answer secret fields in
    /// the private login interface.
    ///
    /// # Errors
    /// Refuses other operations, invalid fields or more than 100 answers.
    pub fn login_with_answers(
        &self,
        connection: Connection<'_>,
        answers: &[(&str, &str)],
    ) -> Result<Arguments, Error> {
        if !matches!(self, Self::Login { .. }) || answers.len() > 100 {
            return Err(Error::Argument);
        }
        let mut args = self.arguments_with(connection)?;
        args.pairs("--answer", answers)?;
        Ok(args)
    }
}

impl Mcp<'_> {
    /// Supply reviewed nonsecret headers for an HTTP server or environment
    /// entries for a local server. These appear in the process arguments.
    ///
    /// # Errors
    /// Refuses invalid pairs and non-registration commands.
    pub fn register(&self, fields: &[(&str, &str)]) -> Result<Arguments, Error> {
        let mut args = Arguments::default();
        if !matches!(self, Self::Http { .. } | Self::Stdio { .. }) {
            return Err(Error::Argument);
        }
        self.append(&mut args, fields)?;
        Ok(args)
    }
}

/// Selecting a remote address can enable network access on the server.
/// Only the explicit confirmation variant supplies noninteractive consent.
pub enum Pairing<'a> {
    Configured,
    Address(&'a str),
    RemoteInteractive,
    RemoteConfirmed,
}

impl Pairing<'_> {
    /// Treat all returned links as private, one-time invitations.
    ///
    /// # Errors
    /// Rejects malformed or credential-bearing addresses.
    pub fn arguments(&self) -> Result<Arguments, Error> {
        let mut args = Arguments::default();
        args.words(&["pair"]);
        match self {
            Self::Configured => {}
            Self::Address(url) => {
                server::validate(url)?;
                args.words(&["--url", url]);
            }
            Self::RemoteInteractive => args.words(&["--remote"]),
            Self::RemoteConfirmed => args.words(&["--remote", "--yes"]),
        }
        Ok(args)
    }
}

impl Arguments {
    pub(super) fn pairs(&mut self, option: &str, fields: &[(&str, &str)]) -> Result<(), Error> {
        for (index, &(key, value)) in fields.iter().enumerate() {
            if key.trim().is_empty()
                || key.contains(['=', '\0', '\r', '\n'])
                || value.contains(['\0', '\r', '\n'])
                || fields[..index].iter().any(|(prior, _)| *prior == key)
            {
                return Err(Error::Argument);
            }
            self.words(&[option]);
            self.value(format!("{key}={value}").as_ref())?;
        }
        Ok(())
    }
}
