//! Borrowed MCP variables for a host to review. No environment or
//! credential store is read, and no values are interpolated.
use super::{Error, Fields, Result, Server, Transport, Value, flag, invalid, name};
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field<'a> {
    Environment(&'a str),
    Header(&'a str),
    ClientSecret,
}

/// A prior storage name is a hint for review, never authority to read
/// or move a private value between servers.
pub struct Previous<'a> {
    pub server: &'a str,
    pub variable: Option<&'a str>,
}

pub struct Variable<'a> {
    pub field: Field<'a>,
    /// None means a redacted placeholder. Some("") is a literal empty string.
    pub value: Option<&'a str>,
    pub sensitive: bool,
    pub previous: Option<Previous<'a>>,
}

fn text<'a>(fields: &'a Fields, key: &str) -> Result<&'a str> {
    name(
        fields
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(invalid)?,
    )
}

fn field(key: &str, transport: Transport) -> Result<Field<'_>> {
    name(key)?;
    match transport {
        Transport::Http
            if key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c)) =>
        {
            Ok(Field::Header(key))
        }
        Transport::Stdio if !key.contains('=') => Ok(Field::Environment(key)),
        _ => Err(invalid()),
    }
}

impl<'a> Variable<'a> {
    fn read(field: Field<'a>, value: &'a Value) -> Result<Self> {
        let mut previous = None;
        let mut redacted = false;
        let mut sensitive = field == Field::ClientSecret;
        let raw = if let Some(row) = value.as_object() {
            redacted = flag(row, "valueRedacted")?.unwrap_or(false);
            sensitive |= flag(row, "sensitive")?.unwrap_or(false) || redacted;
            if let Some(saved) = row.get("storedAs") {
                let keys = saved.as_object().ok_or_else(invalid)?;
                previous = Some(Previous {
                    server: text(keys, "server")?,
                    variable: if field == Field::ClientSecret {
                        None
                    } else {
                        Some(text(keys, "variable")?)
                    },
                });
            }
            row.get("value")
                .map(|v| v.as_str().ok_or_else(invalid))
                .transpose()?
                .unwrap_or("")
        } else {
            value.as_str().ok_or_else(invalid)?
        };
        if raw.contains('\0') || (matches!(field, Field::Header(_)) && raw.contains(['\r', '\n'])) {
            return Err(invalid());
        }
        Ok(Self {
            field,
            value: (!redacted || !raw.is_empty()).then_some(raw),
            sensitive,
            previous,
        })
    }
}

impl Server<'_> {
    /// Inspect variable, header and OAuth secret fields before choosing
    /// an authorized connection. No scopes or values are inherited from
    /// an overridden server.
    ///
    /// # Errors
    /// Rejects ambiguous names, malformed values and invalid header lines.
    pub fn variables(&self) -> Result<Vec<Variable<'_>>> {
        let config = self.raw.get("transport").unwrap_or(self.raw);
        let mut variables = Vec::new();
        let mut seen = BTreeSet::new();
        let mut record = |key, value| -> Result<()> {
            let canonical = match self.transport {
                Transport::Http => str::to_ascii_lowercase(key),
                Transport::Stdio => String::from(key),
            };
            if !seen.insert(canonical) {
                return Err(Error::invalid("Duplicate MCP variable"));
            }
            variables.push(Variable::read(field(key, self.transport)?, value)?);
            Ok(())
        };
        let group = if self.transport == Transport::Http {
            "headers"
        } else {
            "env"
        };
        match config.get(group) {
            Some(Value::Array(rows)) => {
                for row in rows {
                    let object = row.as_object().ok_or_else(invalid)?;
                    record(text(object, "name")?, row)?;
                }
            }
            Some(Value::Object(map)) => {
                for (key, value) in map {
                    record(key, value)?;
                }
            }
            Some(_) => return Err(invalid()),
            None => {}
        }
        if let Some(oauth) = config.get("oauth") {
            let fields = oauth.as_object().ok_or_else(invalid)?;
            text(fields, "clientId")?;
            if let Some(secret) = fields.get("clientSecret") {
                variables.push(Variable::read(Field::ClientSecret, secret)?);
            }
        }
        Ok(variables)
    }
}
