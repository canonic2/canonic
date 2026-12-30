//! MCP skill manifests and opt-in generated content. Route each read
//! through the same authorized connection and a fresh metadata check.
use super::{Action, Context, Effect, Invalid, Summary, decision, frontmatter, metadata, storage};
mod server;
use crate::mcp::{Client, Transport};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
pub use server::{ApprovalKey, Child, Consent, Origin, Reader, Server, Skill, Stack};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

struct File {
    size: u64,
    digest: String,
}

struct Definition {
    server: String,
    summary: Summary,
    advertised: bool,
    uri: String,
    snapshot: Value,
}

fn valid_label(server: &str) -> bool {
    !server.trim().is_empty()
        && !server.contains([':', '@', '*', '?'])
        && !server.chars().any(char::is_control)
}

fn root(uri: &str) -> Result<&str, Invalid> {
    canonic_mcp_kit::resource::validate_uri(uri).map_err(|_| Invalid)?;
    if uri.contains(['?', '#', '\\', '%']) || uri.split('/').any(|s| matches!(s, "." | "..")) {
        return Err(Invalid);
    }
    uri.strip_suffix("/SKILL.md")
        .filter(|s| !s.is_empty() && !s.ends_with('/'))
        .ok_or(Invalid)
}

const RESERVED: percent_encoding::AsciiSet = percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn safe_part(part: &str) -> bool {
    if matches!(part, "" | "." | "..") || part.contains(['?', '#', '\\']) {
        return false;
    }
    if !part.contains('%') {
        return true;
    }
    let Ok(decoded) = percent_encoding::percent_decode_str(part).decode_utf8() else {
        return false;
    };
    if decoded.contains(['/', '\\', '%']) || decoded.chars().any(char::is_control) {
        return false;
    }
    // Accept only canonical escaping of supporting filenames.
    percent_encoding::utf8_percent_encode(&decoded, &RESERVED).to_string() == part
}

fn relative<'a>(base: &str, uri: &'a str) -> Result<&'a str, Invalid> {
    canonic_mcp_kit::resource::validate_uri(uri).map_err(|_| Invalid)?;
    let suffix = uri
        .strip_prefix(base)
        .and_then(|s| s.strip_prefix('/'))
        .ok_or(Invalid)?;
    if !suffix.split('/').all(safe_part) {
        return Err(Invalid);
    }
    Ok(suffix)
}

// A reference can spell a filename differently from its manifest. Decode
// once per segment so separators cannot change the directory being read.
fn file_key(path: &str) -> Result<String, Invalid> {
    let mut key = String::new();
    for segment in path.split('/') {
        let decoded = percent_encoding::percent_decode_str(segment)
            .decode_utf8()
            .map_err(|_| Invalid)?;
        if matches!(decoded.as_ref(), "" | "." | "..")
            || decoded.contains(['/', '\\', '%'])
            || decoded.chars().any(char::is_control)
        {
            return Err(Invalid);
        }
        if !key.is_empty() {
            key.push('/');
        }
        key.extend(percent_encoding::utf8_percent_encode(&decoded, &RESERVED));
    }
    Ok(key)
}

fn reference_key(base: &str, reference: &str) -> Result<String, Invalid> {
    if reference.len() > canonic_mcp_kit::resource::MAX_URI_BYTES {
        return Err(Invalid);
    }
    let path = reference.split('#').next().ok_or(Invalid)?;
    let path = if let Some(suffix) = path.strip_prefix(base).and_then(|s| s.strip_prefix('/')) {
        suffix
    } else {
        let path = path.strip_prefix("./").unwrap_or(path);
        if path.split('/').next().ok_or(Invalid)?.contains(':') {
            return Err(Invalid);
        }
        path
    };
    if path.contains('?') {
        return Err(Invalid);
    }
    file_key(path)
}

impl Definition {
    fn parse(server: &str, entry: &Value) -> Result<Self, Invalid> {
        let fields = &entry["frontmatter"];
        let name = fields["name"].as_str().ok_or(Invalid)?;
        let uri = entry["uri"].as_str().ok_or(Invalid)?;
        if name.is_empty()
            || name.len() > 64
            || name.split('-').any(|s| {
                s.is_empty()
                    || !s
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            })
            || fields["description"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 1024)
            || root(uri)?.rsplit('/').next() != Some(name)
            || !valid_label(server)
        {
            return Err(Invalid);
        }
        let (summary, advertised) = metadata(
            &format!("{server}:{name}"),
            fields,
            super::Discovery::Strict,
        )?;
        Ok(Self {
            server: server.into(),
            summary,
            advertised,
            uri: uri.into(),
            snapshot: entry.clone(),
        })
    }

    fn effect(&self, context: &Context<'_>, agent: &str) -> Result<Effect, Invalid> {
        if context
            .settings
            .policies()
            .blocked(Action::Mcp, &self.server)
        {
            return Ok(Effect::Deny);
        }
        decision(context, agent, &self.summary.id)
    }

    fn verify(&self, uri: &str, reply: &Value, file: Option<&File>) -> Result<Vec<u8>, Invalid> {
        let [resource] = reply["contents"].as_array().ok_or(Invalid)?.as_slice() else {
            return Err(Invalid);
        };
        if resource["uri"] != uri {
            return Err(Invalid);
        }
        let bytes = match (resource.get("text"), resource.get("blob")) {
            (Some(Value::String(text)), None) => text.as_bytes().to_vec(),
            (None, Some(Value::String(blob))) => STANDARD.decode(blob).map_err(|_| Invalid)?,
            _ => return Err(Invalid),
        };
        if let Some(file) = file
            && (bytes.len() as u64 != file.size
                || storage::hex(&Sha256::digest(&bytes)) != file.digest)
        {
            return Err(Invalid);
        }
        if uri == self.uri {
            let (fields, _) = frontmatter(std::str::from_utf8(&bytes).map_err(|_| Invalid)?)?;
            if fields != self.snapshot["frontmatter"] {
                return Err(Invalid);
            }
        }
        Ok(bytes)
    }
}

/// A versioned skill uses a digest of its ordered file identities, sizes
/// and digests. The value is local to this permission store.
pub struct Manifest {
    definition: Definition,
    versioned: String,
    files: BTreeMap<String, File>,
    references: BTreeMap<String, String>,
}

impl Manifest {
    /// Build from an entry in the selected client's skills catalog.
    ///
    /// # Errors
    /// Requires static resources, bounded files, unique URIs and SHA-256
    /// digests. Dynamic skills need an independent host trust policy.
    pub fn parse(server: &str, entry: &Value) -> Result<Self, Invalid> {
        let definition = Definition::parse(server, entry)?;
        let uri = definition.uri.as_str();
        let base = root(uri)?;
        let mut files = BTreeMap::new();
        let mut keys = BTreeMap::new();
        let resources = entry["resources"].as_array().ok_or(Invalid)?;
        if resources.len() > canonic_mcp_kit::skill::MAX_FILES {
            return Err(Invalid);
        }
        let mut left = storage::LIMIT;
        for item in resources {
            let path = item["uri"].as_str().ok_or(Invalid)?;
            let key = file_key(relative(base, path)?)?;
            if keys.insert(key, path.to_owned()).is_some() {
                return Err(Invalid);
            }
            let size = item["size"].as_u64().ok_or(Invalid)?;
            left = left.checked_sub(size).ok_or(Invalid)?;
            let digest = item["digest"]
                .as_str()
                .and_then(|s| s.strip_prefix("sha256:"))
                .ok_or(Invalid)?;
            if digest.len() != 64
                || !digest
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            {
                return Err(Invalid);
            }
            files.insert(
                path.to_owned(),
                File {
                    size,
                    digest: digest.to_owned(),
                },
            );
        }
        if !files.contains_key(uri) {
            return Err(Invalid);
        }
        let mut hash = Sha256::new();
        for (path, file) in &files {
            hash.update((path.len() as u64).to_be_bytes());
            hash.update(path);
            hash.update(file.size.to_be_bytes());
            hash.update(&file.digest);
        }
        let id = &definition.summary.id;
        let versioned = format!("{id}@sha256:{}", storage::hex(&hash.finalize()));
        Ok(Self {
            definition,
            versioned,
            files,
            references: keys,
        })
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.definition.summary.id
    }

    #[must_use]
    pub fn versioned(&self) -> &str {
        &self.versioned
    }

    pub fn files(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    /// Check both bare and versioned identities before any network access.
    /// The host may save an approval for the exact version. Inspect `uri`
    /// and the bound server before starting a request.
    ///
    /// # Errors
    /// Refuses unregistered files, stale manifests, denials and mismatched
    /// sizes, payloads or resource identities. Never returns partial data.
    pub fn read<T: Transport>(
        &self,
        client: &mut Client<T>,
        uri: &str,
        context: &Context<'_>,
        agent: &str,
        approve: impl FnOnce(&str) -> bool,
    ) -> Result<Vec<u8>, Invalid> {
        let file = self.files.get(uri).ok_or(Invalid)?;
        match self.effect(context, agent)? {
            Effect::Deny => return Err(Invalid),
            Effect::Ask if !approve(&self.versioned) => return Err(Invalid),
            _ => {}
        }
        let entry = &self.definition;
        if client.skill(&entry.uri).map_err(|_| Invalid)? != &entry.snapshot {
            return Err(Invalid);
        }
        let reply = client.contents(uri).map_err(|_| Invalid)?;
        entry.verify(uri, &reply, Some(file))
    }

    fn effect(&self, context: &Context<'_>, agent: &str) -> Result<Effect, Invalid> {
        Ok(combine(&[
            self.definition.effect(context, agent)?,
            decision(context, agent, &self.versioned)?,
        ]))
    }
}

fn combine(effects: &[Effect]) -> Effect {
    if effects.contains(&Effect::Deny) {
        Effect::Deny
    } else if effects.contains(&Effect::Ask) {
        Effect::Ask
    } else {
        Effect::Allow
    }
}
