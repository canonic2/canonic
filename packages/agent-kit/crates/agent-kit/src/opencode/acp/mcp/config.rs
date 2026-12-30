//! Convert an ACP declaration into a proposal for explicit host review.
use super::{Error, Value, id};
use serde_json::{Map, json};
use std::collections::BTreeSet;
use url::Url;

fn text(value: &Value) -> Result<&str, Error> {
    value
        .as_str()
        .filter(|s| !s.contains('\0'))
        .ok_or(Error::Invalid)
}

fn pairs(entries: &Value, headers: bool) -> Result<Map<String, Value>, Error> {
    let mut keys = BTreeSet::new();
    let mut values = Map::new();
    for entry in entries.as_array().ok_or(Error::Invalid)? {
        let name = id(&entry["name"])?;
        let value = text(&entry["value"])?;
        let key = if headers {
            if !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c))
                || value.chars().any(|c| c.is_control() && c != '\t')
            {
                return Err(Error::Invalid);
            }
            name.to_ascii_lowercase()
        } else {
            if name.contains('=') {
                return Err(Error::Invalid);
            }
            name.to_owned()
        };
        if !keys.insert(key) {
            return Err(Error::Invalid);
        }
        values.insert(name.into(), value.into());
    }
    Ok(values)
}

fn entries(map: Option<&Value>) -> Result<Vec<Value>, Error> {
    let Some(map) = map else {
        return Ok(Vec::new());
    };
    Ok(map
        .as_object()
        .ok_or(Error::Invalid)?
        .iter()
        .map(|(name, value)| json!({"name":name,"value":value}))
        .collect())
}

/// Project an approved runtime server into an ACP v1 declaration for
/// `Session::servers`. No program is launched or environment consulted.
/// The result may contain private headers or environment values.
///
/// # Errors
/// Refuses disabled servers, remote servers without explicit
/// `oauth: false`, malformed input and settings ACP cannot convey.
pub fn declaration(name: &str, config: &Value) -> Result<Value, Error> {
    let object = config.as_object().ok_or(Error::Invalid)?;
    if object.get("enabled").is_some_and(|v| v != true) {
        return Err(Error::Capability);
    }
    let allowed = |fields: &[&str]| {
        object
            .keys()
            .all(|k| matches!(k.as_str(), "type" | "enabled") || fields.contains(&k.as_str()))
    };
    let server = match config["type"].as_str() {
        Some("local") if allowed(&["command", "environment"]) => {
            let (command, args) = config["command"]
                .as_array()
                .and_then(|a| a.split_first())
                .ok_or(Error::Invalid)?;
            // The v1 stdio wire form omits the transport discriminator.
            json!({"name":name,"command":command,"args":args,"env":entries(config.get("environment"))?})
        }
        Some("remote") if allowed(&["url", "headers", "oauth"]) && config["oauth"] == false => {
            json!({"name":name,"type":"http","url":config["url"],"headers":entries(config.get("headers"))?})
        }
        _ => return Err(Error::Capability),
    };
    configuration(&server)?;
    Ok(server)
}

/// Convert a v1 stdio or HTTP MCP declaration. The caller still reviews
/// the name, executable, arguments, environment and destination. HTTP
/// uses only the supplied headers and requests no OAuth flow.
///
/// # Errors
/// Refuses unsupported transports, duplicate keys and malformed declarations.
pub fn configuration(server: &Value) -> Result<(&str, Value), Error> {
    let name = id(&server["name"])?;
    let config = match server.get("type").map(text).transpose()? {
        None | Some("stdio") => {
            let mut command = vec![id(&server["command"])?];
            for arg in server["args"].as_array().ok_or(Error::Invalid)? {
                command.push(text(arg)?);
            }
            json!({"type":"local","command":command,"environment":pairs(&server["env"], false)?})
        }
        Some("http") => {
            let raw = text(&server["url"])?;
            let url = Url::parse(raw).map_err(|_| Error::Invalid)?;
            if !matches!(url.scheme(), "http" | "https")
                || !url.has_host()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
                || raw.chars().any(char::is_control)
            {
                return Err(Error::Invalid);
            }
            json!({"type":"remote","url":raw,"headers":pairs(&server["headers"], true)?,"oauth":false})
        }
        Some(_) => return Err(Error::Capability),
    };
    Ok((name, config))
}
