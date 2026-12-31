//! Rank only the caller's current view. Stable ties keep registration order.
use canonic_mcp_kit::Tool;
use serde_json::{Value, json};
use std::cmp::Reverse;

const LIMIT: usize = 10;
const BUDGET: usize = 8_000;

fn rank(tool: &Tool, terms: &[&str]) -> (usize, bool) {
    let name = tool.name.to_lowercase();
    let description = tool.description.to_lowercase();
    let mut score = 0;
    let mut prefix = false;
    for &term in terms {
        prefix |= name.starts_with(term);
        score += if term == name {
            100
        } else if name.contains(term) {
            3
        } else {
            usize::from(description.contains(term))
        };
    }
    (score, prefix)
}

fn matches<'a>(tools: impl Iterator<Item = &'a Tool>, query: &str, proxy: bool) -> Vec<&'a Tool> {
    let query = query.to_lowercase();
    let mut terms: Vec<_> = query
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .filter(|s| !s.is_empty())
        .collect();
    if proxy
        && terms
            .iter()
            .any(|term| matches!(*term, "remind" | "reminder" | "reminders"))
    {
        terms.push("schedule_task");
    }
    let mut hits: Vec<_> = tools
        .filter(|t| !super::helper(&t.name))
        .map(|t| (rank(t, &terms), t))
        .filter(|((score, _), _)| *score > 0)
        .collect();
    hits.sort_by_key(|(rank, _)| Reverse(*rank));
    hits.into_iter().map(|(_, t)| t).collect()
}

fn notice(omitted: usize) -> String {
    format!("More tools matched than shown ({omitted} omitted). Search a more specific name.")
}

fn abbreviated(description: &str) -> String {
    let mut left: usize = 200;
    let mut short: String = description
        .chars()
        .take_while(|ch| {
            if let Some(rest) = left.checked_sub(ch.len_utf16()) {
                left = rest;
                true
            } else {
                false
            }
        })
        .collect();
    short.push_str(" (Truncated: exceeds response budget.)");
    short
}

fn bytes(value: &Value) -> usize {
    value.to_string().len()
}

pub(super) fn find<'a>(tools: impl Iterator<Item = &'a Tool>, query: &str, proxy: bool) -> Value {
    let matches = matches(tools, query, proxy);
    let mut rows = Vec::new();
    let mut used = bytes(&json!({"tools":[]}));
    for tool in matches.iter().take(LIMIT) {
        let mut row = json!({"name":tool.name, "description":tool.description});
        if proxy {
            let omitted = matches.len() - rows.len() - 1;
            let extra = if omitted > 0 {
                bytes(&json!({"notice":notice(omitted)})) - 1
            } else {
                0
            };
            let available = BUDGET.saturating_sub(used + usize::from(!rows.is_empty()) + extra);
            row["inputSchema"].clone_from(&tool.input_schema);
            if bytes(&row) > available {
                row = json!({"name":tool.name, "description":tool.description});
            }
            if bytes(&row) > available {
                if rows.is_empty() {
                    rows.push(
                        json!({"name":tool.name,"description":abbreviated(&tool.description)}),
                    );
                }
                break;
            }
            used += bytes(&row) + usize::from(!rows.is_empty());
        }
        rows.push(row);
    }
    let omitted = matches.len() - rows.len();
    let mut result = json!({"tools":rows});
    if omitted > 0 {
        result["notice"] = json!(notice(omitted));
    }
    result
}
