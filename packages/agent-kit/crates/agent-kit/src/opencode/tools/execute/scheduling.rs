//! Release-specific execute and cancellation offers. Hosts can also
//! choose either mode directly, independently of file and agent access.
use super::{Catalog, Error, Program, Value, json};
use crate::opencode::{api::automation::cancel, config::Release};

const PREFIX: &str = "// @options:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheduling {
    Foreground,
    Jobs,
}

impl Scheduling {
    /// Match a server's advertised capabilities. Development supports
    /// jobs even when the file global and full Code Mode are disabled.
    #[must_use]
    pub fn native(release: Release, full: bool) -> Self {
        if full || release == Release::Development {
            Self::Jobs
        } else {
            Self::Foreground
        }
    }

    /// Optional native SDK offer. A freeform request lets the provider
    /// SDK describe and constrain the options line where supported.
    /// The host supplies the description and decides whether to offer it.
    #[must_use]
    pub fn execute(self, description: &str, freeform: bool) -> Value {
        let schema = match self {
            Self::Jobs => Program::schema(),
            Self::Foreground => Catalog::schema(),
        };
        let mut tool = json!({"name":"execute","description":description,"inputSchema":schema});
        if freeform {
            tool["freeform"] = json!({"type":"text","field":"code"});
        }
        tool
    }

    /// Offer independently of the execute tool. Use the normal permission
    /// and direct-child checks at dispatch through [`cancel::run`].
    #[must_use]
    pub fn cancel(self, description: &str) -> Option<Value> {
        (self == Self::Jobs).then(
            || json!({"name":"cancel","description":description,"inputSchema":cancel::schema()}),
        )
    }

    /// Split a completed raw call into the SDK argument object and the
    /// original first line. Host approval and parsing remain separate.
    ///
    /// # Errors
    /// Rejects excess bytes, malformed headers and an options payload
    /// attempting to replace the script.
    pub fn decode(self, raw: &str, max_bytes: usize) -> Result<(Value, Option<&str>), Error> {
        if raw.len() > max_bytes {
            return Err(Error::Limit);
        }
        if self == Self::Jobs
            && raw.starts_with(PREFIX)
            && let Some((header, code)) = raw.split_once('\n')
        {
            let mut options: serde_json::Map<String, Value> =
                serde_json::from_str(&header[PREFIX.len()..]).map_err(|_| Error::Input)?;
            if options.insert("code".into(), Value::from(code)).is_some() {
                return Err(Error::Input);
            }
            return Ok((Value::Object(options), Some(header)));
        }
        Ok((json!({"code":raw}), None))
    }

    /// Validate decoded or structured arguments before review.
    ///
    /// # Errors
    /// Enforces the selected schema and [`Program::parse`] limits.
    pub fn parse<'a>(
        self,
        session: &'a str,
        args: &'a Value,
        max_bytes: usize,
    ) -> Result<Program<'a>, Error> {
        if self == Self::Foreground && args.as_object().is_none_or(|o| o.len() != 1) {
            return Err(Error::Input);
        }
        Program::parse(session, args, max_bytes)
    }

    /// Preserve an unchanged options header on replay. Changed settings
    /// get a new line. This method never runs or schedules the script.
    ///
    /// # Errors
    /// Rejects invalid arguments and ambiguous raw code that would be
    /// reinterpreted as a scheduling request.
    pub fn replay(
        self,
        session: &str,
        args: &Value,
        header: Option<&str>,
        max_bytes: usize,
    ) -> Result<String, Error> {
        self.parse(session, args, max_bytes)?;
        let code = args["code"].as_str().ok_or(Error::Input)?;
        let mut options = args.as_object().ok_or(Error::Input)?.clone();
        options.remove("code");
        if options.is_empty() {
            if self == Self::Jobs && code.starts_with(PREFIX) && code.contains('\n') {
                return Err(Error::Input);
            }
            return Ok(code.to_owned());
        }
        let same = header.filter(|s| {
            s.len() <= max_bytes
                && !s.contains('\n')
                && s.strip_prefix(PREFIX).is_some_and(|payload| {
                    serde_json::from_str::<Value>(payload)
                        .is_ok_and(|v| v.as_object() == Some(&options))
                })
        });
        let line = same.map_or_else(
            || format!("{PREFIX} {}", Value::Object(options)),
            str::to_owned,
        );
        if line.len().saturating_add(1).saturating_add(code.len()) > max_bytes {
            return Err(Error::Limit);
        }
        Ok(format!("{line}\n{code}"))
    }
}
