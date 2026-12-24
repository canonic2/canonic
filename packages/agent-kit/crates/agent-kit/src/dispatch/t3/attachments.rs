//! Caller-owned attachment uploads and transactional thread intake.
//! The host authenticates each request, checks current thread visibility,
//! serves the POST route and supplies its own durable queue.
mod claims;
mod client;
mod identity;
mod upload;

pub use claims::{Message, Receipt, Target, read, release, send};
pub use client::Upload;
pub use upload::{discard, prepare, receive, sweep};

use super::remote::access::{Scope, caller::valid};
use crate::{Error, Result, dispatch::answers::Limits, storage::hex};
use canonic_mcp_kit::{Annotations, Tool};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const PREPARE: &str = "t3_attachment_prepare_upload";
pub const DISCARD: &str = "t3_attachment_discard";
pub const SEND: &str = "t3_thread_send_attachments";
pub const ROUTE: &str = "/api/attachments/upload/";
const ROOT: &str = "agent-kit/t3/attachments/v1";
const LIMITS: Limits = Limits::t3(false);

fn invalid() -> Error {
    Error::invalid("Invalid or unavailable thread attachment")
}

fn digest(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn random() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| invalid())?;
    Ok(hex(&bytes))
}

fn text(value: &Value, max: usize) -> Result<&str> {
    value
        .as_str()
        .filter(|s| valid(s) && s.encode_utf16().count() <= max)
        .ok_or_else(invalid)
}

/// Trusted caller state for this operation. Recompute the scope under
/// the host's dispatch lock. Use a distinct namespace per principal.
#[derive(Clone, Copy)]
pub struct Actor<'a> {
    pub scope: &'a Scope<'a>,
    pub namespace: &'a str,
    pub thread: Option<&'a str>,
}

impl Actor<'_> {
    fn owner(self) -> Result<String> {
        self.scope.modes().map_err(|_| invalid())?;
        if !valid(self.namespace) || self.thread.is_some_and(|s| !valid(s)) {
            return Err(invalid());
        }
        let origin = self.scope.link();
        let key = match self.thread {
            Some(id) => json!(["thread", origin, id]),
            None => json!(["client", origin, self.namespace]),
        };
        Ok(digest(key.to_string().as_bytes()))
    }
}

fn string(max: usize) -> Value {
    json!({"type":"string","minLength":1,"maxLength":max})
}

fn object(fields: Value, required: &[&str]) -> Value {
    let mut schema = json!({"type":"object","required":required,"additionalProperties":false});
    schema["properties"] = fields;
    schema
}

fn attachment(file: bool, reference: bool) -> Value {
    let mut fields = json!({
        "type":{"const":if file {"file"}else{"image"}},
        "name":string(255),"mimeType":string(100),
        "sizeBytes":{"type":"integer","minimum":u8::from(file || !reference),
            "maximum":if file {LIMITS.file}else{LIMITS.image}}
    });
    let mut required = vec!["name", "mimeType", "sizeBytes"];
    if file || reference {
        required.push("type");
    }
    if reference {
        fields["id"] =
            json!({"type":"string","minLength":1,"maxLength":128,"pattern":"^[a-zA-Z0-9_-]+$"});
        required.push("id");
        if file {
            fields["source"] = object(json!({"type":{"const":"pasted-text"}}), &["type"]);
        }
    } else if !file {
        fields["mimeType"] = json!({"enum":["image/gif","image/jpeg","image/png","image/webp"]});
    }
    object(fields, &required)
}

fn variants(reference: bool) -> Value {
    json!({"anyOf":[attachment(false,reference),attachment(true,reference)]})
}

/// Register only the operations approved by the application. Use the
/// corresponding functions even for calls arriving over other transports.
#[must_use]
pub fn tools() -> [Tool; 3] {
    let prepare = object(json!({"upload":variants(false)}), &["upload"]);
    let discard = object(json!({"attachmentId":string(256)}), &["attachmentId"]);
    let send = object(
        json!({
            "threadId":string(1024),"clientRequestId":string(256),"message":{"type":"string","maxLength":120_000},
            "attachments":{"type":"array","minItems":1,"maxItems":8,"items":variants(true)}
        }),
        &["attachments"],
    );
    [
        Tool::new(
            PREPARE,
            "Prepare an upload URL for the exact file bytes.",
            prepare,
        ),
        Tool::new(
            DISCARD,
            "Discard a pending upload owned by this caller.",
            discard,
        ),
        Tool::new(
            SEND,
            "Send files to a thread. Reuse clientRequestId when retrying the same message.",
            send,
        ),
    ]
    .map(|tool| {
        let send = tool.name == SEND;
        tool.with_annotations(Annotations {
            destructive_hint: Some(true),
            open_world_hint: Some(send),
            ..Annotations::default()
        })
    })
}

fn validate(name: &str, args: &Value) -> Result<()> {
    use canonic_mcp_kit::schema::PreparedSchema;
    use std::sync::LazyLock;
    static SCHEMAS: LazyLock<[Option<PreparedSchema>; 3]> =
        LazyLock::new(|| tools().map(|t| PreparedSchema::new(&t.input_schema).ok()));
    let index = match name {
        PREPARE => 0,
        DISCARD => 1,
        SEND => 2,
        _ => return Err(invalid()),
    };
    SCHEMAS[index]
        .as_ref()
        .ok_or_else(invalid)?
        .validate(args)
        .map_err(|_| invalid())
}

fn normalize(row: &mut Value) -> Result<()> {
    if row.get("type").is_none() {
        row["type"] = json!("image");
    }
    let mime = text(&row["mimeType"], 100)?.to_ascii_lowercase();
    let name = text(&row["name"], 255)?;
    if row["type"] == "image" && !mime.starts_with("image/") {
        return Err(invalid());
    }
    if row["type"] == "file"
        && mime == "image/svg+xml"
        && !name.to_ascii_lowercase().ends_with(".svg")
    {
        let extended = format!("{name}.svg");
        row["name"] = json!(extended);
        text(&row["name"], 255)?;
    }
    row["mimeType"] = json!(mime);
    Ok(())
}
