//! Claude Code records UI actions and queued prompts alongside API messages.
use super::{
    Context, Error, Result, Role, Value, Window, block, content, field, len, message, title,
};
use crate::claude::context::Reading;

fn context(row: &Value) -> Option<Context> {
    if !row["parentToolUseId"].is_null() || !row["parent_tool_use_id"].is_null() {
        return None;
    }
    if row["type"] == "system" && row["subtype"] == "compact_boundary" {
        let after = row["compactMetadata"]["postTokens"]
            .as_u64()
            .or_else(|| row["compact_metadata"]["post_tokens"].as_u64());
        return Some(Context::Compacted(after));
    }
    if row["type"] != "assistant"
        || row["message"]["model"] == "<synthetic>"
        || row["isApiErrorMessage"] == true
    {
        return None;
    }
    let sample = Reading::read(
        &row["message"]["usage"],
        crate::claude::context::Window::default(),
        None,
    )
    .ok()??;
    Some(Context::Reply(sample.used))
}

pub(super) fn hidden(row: &Value) -> bool {
    let flagged = |value: &Value| !matches!(value, Value::Null | Value::Bool(false));
    ["isSidechain", "isMeta", "isCompactSummary"]
        .iter()
        .any(|key| flagged(&row[*key]))
        || flagged(&row["attachment"]["isMeta"])
}

fn command(mut text: &str) -> Option<(String, Option<String>)> {
    let mut name = None;
    let mut label = None;
    let mut args = "";
    while !text.trim().is_empty() {
        let (tag, value, rest) = block(text, &["command-name", "command-message", "command-args"])?;
        match tag {
            "command-name" => name = Some(value.trim()),
            "command-message" => label = Some(value.trim()),
            _ => args = value.trim(),
        }
        text = rest;
    }
    let name = name.or(label)?.trim_start_matches('/');
    if name.is_empty() {
        return None;
    }
    let line = if args.is_empty() {
        format!("/{name}")
    } else {
        format!("/{name} {args}")
    };
    Some((line, title(args, &[])))
}

fn prompt(mut text: String) -> Option<(String, Option<String>)> {
    if text.starts_with("<task-notification>")
        || matches!(
            text.as_str(),
            "[Request interrupted by user]" | "[Request interrupted by user for tool use]"
        )
    {
        return None;
    }
    if let Some((_, reminder, rest)) = block(&text, &["system-reminder"])
        && reminder.contains("scratch workspace")
        && reminder.contains("without choosing a project folder")
    {
        text = rest.trim_start_matches(['\r', '\n']).to_owned();
    }
    if let Some(shell) = text
        .strip_prefix("<bash-input>")
        .and_then(|s| s.strip_suffix("</bash-input>"))
    {
        return Some((format!("!{shell}"), None));
    }
    if text.starts_with("<command-")
        && let Some(typed) = command(&text)
    {
        return Some(typed);
    }
    let mut request = text.as_str();
    while let Some((_, _, rest)) = block(
        request,
        &[
            "local-command-stdout",
            "local-command-stderr",
            "local-command-caveat",
            "bash-stdout",
            "bash-stderr",
        ],
    ) {
        request = rest;
    }
    if request.trim().is_empty()
        || (text.starts_with("<bash-stdout>") && text.ends_with("</bash-stdout>"))
        || (text.starts_with("<bash-stderr>") && text.ends_with("</bash-stderr>"))
    {
        return None;
    }
    let derived = title(
        request,
        &[
            "system-reminder",
            "ide_opened_file",
            "ide_selection",
            "project",
        ],
    );
    Some((text, derived))
}

#[derive(Default)]
pub(super) struct Session {
    custom: Option<String>,
    generated: Option<String>,
    fallback: Option<String>,
    synthetic: bool,
    answered: bool,
}

impl Session {
    pub(super) fn observe(&mut self, row: &Value, window: &mut Window) -> Result<()> {
        if hidden(row) {
            return Ok(());
        }
        if let Some(change) = context(row) {
            window.context = Some(change);
        }
        if row.get("customTitle").is_some() {
            self.custom = field(row, "customTitle").map(str::to_owned);
        }
        if let Some(name) = field(row, "aiTitle") {
            self.generated = Some(name.to_owned());
        }
        let body = &row["message"];
        let model = field(body, "model");
        if let Some(model) = model.filter(|id| *id != "<synthetic>") {
            window.model = Some(model.to_owned());
        }
        let attachment = &row["attachment"];
        let item = match field(row, "type") {
            Some("assistant") => message(row, Role::Assistant, content(&body["content"])),
            Some("user") => message(row, Role::User, content(&body["content"])),
            Some("attachment")
                if attachment["type"] == "queued_command"
                    && attachment["commandMode"] == "prompt" =>
            {
                message(row, Role::User, content(&attachment["prompt"]))
            }
            _ => None,
        };
        if let Some(mut item) = item {
            if item.role == Role::User {
                if let Some((typed, derived)) = prompt(item.text) {
                    if self.fallback.is_none() {
                        self.fallback = title(&typed, &[]);
                    }
                    if window.title.is_none() {
                        window.title = derived;
                    }
                    item.text = typed;
                    window.push(item)?;
                }
            } else {
                self.synthetic |= model == Some("<synthetic>");
                self.answered |= model != Some("<synthetic>");
                window.push(item)?;
            }
        }
        window.check(
            len(self.custom.as_deref())
                .saturating_add(len(self.generated.as_deref()))
                .saturating_add(len(self.fallback.as_deref())),
        )
    }

    pub(super) fn finish(self, window: &mut Window) -> Result<()> {
        if !self.answered && (self.synthetic || window.title.is_none()) {
            return Err(Error::Empty);
        }
        window.title = self
            .custom
            .or(self.generated)
            .or_else(|| window.title.take())
            .or(self.fallback);
        Ok(())
    }
}
