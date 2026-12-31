//! Keep branch links for every entry, including non-message entries.
//! File imports follow the last entry. Live RPC provides an explicit leaf.
use super::{Error, Message, Result, Role, Value, Window, content, field, message, title};
use std::collections::BTreeMap;

mod live;
pub(crate) use live::LivePi;

#[derive(Clone, Default)]
struct Node {
    parent: Option<usize>,
    message: Option<Message>,
    model: Option<String>,
}

#[derive(Default)]
pub(super) struct Session {
    nodes: Vec<Node>,
    positions: BTreeMap<String, usize>,
    bytes: usize,
}

impl Session {
    pub(super) fn observe(&mut self, row: &Value, window: &mut Window) -> Result<()> {
        let kind = field(row, "type");
        if kind == Some("session") {
            return Ok(());
        }
        if kind == Some("session_info") {
            window.title = field(row, "name").map(str::to_owned);
        }
        let id = field(row, "id");
        let parent = if let Some(id) = id {
            if self.positions.len() != self.nodes.len() || self.positions.contains_key(id) {
                return Err(Error::Malformed);
            }
            let parent = match row.get("parentId") {
                None | Some(Value::Null) => None,
                Some(Value::String(key)) => Some(*self.positions.get(key).ok_or(Error::Malformed)?),
                _ => return Err(Error::Malformed),
            };
            self.bytes = self.bytes.saturating_add(id.len());
            self.positions.insert(id.to_owned(), self.nodes.len());
            parent
        } else {
            // Linear sessions predate entry links.
            if !self.positions.is_empty() || row.get("parentId").is_some() {
                return Err(Error::Malformed);
            }
            self.nodes.len().checked_sub(1)
        };
        let body = &row["message"];
        let visible = match (kind, field(body, "role")) {
            (Some("message"), Some("user")) => message(row, Role::User, content(&body["content"])),
            (Some("message"), Some("assistant")) => {
                message(row, Role::Assistant, content(&body["content"]))
            }
            _ => None,
        };
        let model = match kind {
            Some("model_change") => field(row, "modelId"),
            Some("message") if body["role"] == "assistant" => field(body, "model"),
            _ => None,
        };
        self.bytes = self
            .bytes
            .saturating_add(visible.as_ref().map_or(0, Message::cost))
            .saturating_add(model.map_or(0, str::len));
        window.check(self.bytes)?;
        self.nodes.push(Node {
            parent,
            message: visible,
            model: model.map(str::to_owned),
        });
        Ok(())
    }

    fn branch(&self, mut cursor: Option<usize>) -> Vec<usize> {
        let mut branch = Vec::new();
        while let Some(index) = cursor {
            branch.push(index);
            cursor = self.nodes[index].parent;
        }
        branch.reverse();
        branch
    }

    pub(super) fn finish(mut self, window: &mut Window) -> Result<()> {
        for index in self.branch(self.nodes.len().checked_sub(1)) {
            std::mem::take(&mut self.nodes[index]).push(window)?;
        }
        Ok(())
    }
}

impl Node {
    fn push(self, window: &mut Window) -> Result<()> {
        if self.model.is_some() {
            window.model = self.model;
        }
        if let Some(item) = self.message {
            if item.role == Role::User && window.title.is_none() {
                window.title = title(&item.text, &["file", "skill"]);
            }
            window.push(item)?;
        }
        Ok(())
    }
}
