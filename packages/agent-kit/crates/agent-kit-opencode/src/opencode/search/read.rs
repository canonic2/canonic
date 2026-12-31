use super::{Error, Index, Value, display, json, size, string, timestamp};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    #[default]
    Around,
    Before,
    After,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Read {
    #[serde(rename = "sessionID")]
    pub session: String,
    #[serde(rename = "messageID")]
    pub message: Option<String>,
    #[serde(default)]
    pub direction: Direction,
    pub limit: Option<i64>,
    #[serde(default)]
    pub full: bool,
}

fn parts(row: &Value) -> Result<&[Value], Error> {
    row["content"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or(Error::Input)
}

pub(super) fn indexed(row: &Value) -> Result<Option<(usize, String)>, Error> {
    let pair = match string(&row["type"])? {
        "user" => (2, row["text"].as_str().ok_or(Error::Input)?.to_owned()),
        "compaction" if row["status"] == "completed" => {
            (1, row["summary"].as_str().ok_or(Error::Input)?.to_owned())
        }
        "assistant" => (
            3,
            parts(row)?
                .iter()
                .filter(|p| p["type"] == "text")
                .filter_map(|p| p["text"].as_str())
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n\n"),
        ),
        _ => return Ok(None),
    };
    Ok(Some(pair))
}

fn put(item: &mut Value, key: &str, text: Option<&str>) {
    if let Some(text) = text.filter(|s| !s.is_empty()) {
        item[key] = text.into();
    }
}

fn tool(part: &Value, full: bool) -> Result<Value, Error> {
    let name = string(&part["name"])?;
    let state = &part["state"];
    let status = string(&state["status"])?;
    let input = match state.get("input") {
        None => String::new(),
        Some(value) if status == "streaming" => value.as_str().ok_or(Error::Input)?.to_owned(),
        Some(value) => value.to_string(),
    };
    if !full {
        let length = input.encode_utf16().count();
        let brief = if length > 120 {
            let mut used = 0;
            let start = input
                .chars()
                .take_while(|c| {
                    used += c.len_utf16();
                    used <= 120
                })
                .collect::<String>();
            format!("{start}… [{} more chars]", length - 120)
        } else {
            input
        };
        let suffix = if status == "error" { " → error" } else { "" };
        return Ok(format!("{name}({brief}){suffix}").into());
    }
    let mut item = json!({"name":name,"status":status});
    put(&mut item, "input", Some(&input));
    if status == "error" {
        put(&mut item, "error", state["error"]["message"].as_str());
    }
    if matches!(status, "completed" | "error")
        && let Some(content) = state["content"].as_array()
    {
        let output = content
            .iter()
            .map(|chunk| {
                if chunk["type"] == "text" {
                    chunk["text"].as_str().unwrap_or_default().to_owned()
                } else {
                    let label = chunk["name"]
                        .as_str()
                        .or_else(|| chunk["mime"].as_str())
                        .unwrap_or_default();
                    format!("[file: {label}]")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        put(&mut item, "output", Some(&output));
    }
    Ok(item)
}

fn render(row: &Value, full: bool) -> Result<Value, Error> {
    let kind = string(&row["type"])?;
    let mut item = json!({"messageID":row["id"],"type":kind,"time":display(timestamp(&row["time"]["created"])?)?});
    match kind {
        "assistant" => {
            if let Some((_, text)) = indexed(row)? {
                put(&mut item, "text", Some(&text));
            }
            let calls = parts(row)?
                .iter()
                .filter(|p| p["type"] == "tool")
                .map(|p| tool(p, full))
                .collect::<Result<Vec<_>, _>>()?;
            if !calls.is_empty() {
                item["calls"] = Value::Array(calls);
            }
        }
        "compaction" => {
            let text = match row["status"].as_str() {
                Some("completed") => row["summary"].as_str(),
                Some("failed") => row["error"]["message"].as_str(),
                _ => Some("(compaction running)"),
            };
            put(&mut item, "text", text);
        }
        "shell" => {
            let mut text = format!("$ {}", string(&row["command"])?);
            if full && let Some(output) = row["output"]["output"].as_str().filter(|s| !s.is_empty())
            {
                text.push('\n');
                text.push_str(output);
            }
            item["text"] = text.into();
        }
        _ => put(&mut item, "text", row["text"].as_str()),
    }
    Ok(item)
}

pub(super) fn visible(row: &Value, full: bool) -> bool {
    matches!(
        row["type"].as_str(),
        Some("user" | "assistant" | "shell" | "synthetic" | "skill" | "compaction")
    ) || (full && row["type"] == "system")
}

impl Index {
    /// Read a chronological page. Require independent host approval for
    /// full tool inputs, outputs and system messages. Even short call
    /// summaries can include sensitive arguments. Only index reviewed data.
    ///
    /// # Errors
    /// Rejects unapproved detail, missing or hidden anchors, invalid
    /// messages and exhausted budgets.
    pub fn read(&self, input: &Read, allow_full: bool) -> Result<Value, Error> {
        if input.full && !allow_full {
            return Err(Error::Input);
        }
        if size(input)? > self.limits.query_bytes {
            return Err(Error::Limit);
        }
        let snapshot = self.snapshots.get(&input.session).ok_or(Error::Missing)?;
        let rows = if input.full {
            &snapshot.full
        } else {
            &snapshot.brief
        };
        let anchor = input
            .message
            .as_deref()
            .map(|id| {
                let seq = snapshot.positions.get(id).ok_or(Error::Missing)?;
                rows.binary_search(seq).map_err(|_| Error::Missing)
            })
            .transpose()?;
        let n = usize::try_from(input.limit.unwrap_or(7).clamp(1, 50)).map_err(|_| Error::Limit)?;
        let (start, end) = match (input.direction, anchor) {
            (Direction::Around, Some(i)) => {
                let before = (n - 1) / 2;
                (i.saturating_sub(before), (i + n - before).min(rows.len()))
            }
            (Direction::After, index) => {
                let start = index.map_or(0, |i| i + 1);
                (start, (start + n).min(rows.len()))
            }
            _ => {
                let end = anchor.unwrap_or(rows.len());
                (end.saturating_sub(n), end)
            }
        };
        let page = &rows[start..end];
        let mut messages = Vec::new();
        for &seq in page {
            messages.push(render(&snapshot.messages[seq], input.full)?);
        }
        let mut output = json!({"session":snapshot.summary,"messages":messages});
        let cursor = |seq: Option<&usize>| {
            seq.map_or_else(
                || json!(input.message),
                |&i| snapshot.messages[i]["id"].clone(),
            )
        };
        if start > 0 {
            output["older"] = cursor(page.first());
        }
        if end < rows.len() {
            output["newer"] = cursor(page.last());
        }
        self.bounded(output)
    }
}
