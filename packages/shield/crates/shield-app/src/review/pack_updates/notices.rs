//! Nonwaiting notification receipts; serialization precedes delivery accounting.
use super::{Context, DAY_MS, cache};
use crate::review::{Error, storage::objects::Directory};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::{collections::BTreeMap, path::PathBuf};

const RECEIPT_BYTES: usize = 32 * 1024;
const WEEK_MS: u64 = 7 * DAY_MS;
pub(crate) const CLI_NEXT_STEP: &str = "Run shield pack update to review compatible updates.";
const INSTRUCTION: &str = "Updating is optional. Do not prepare or apply an update unless the user requested it. Availability does not establish compatibility or permission changes.";

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    schema_version: u32,
    last_delivery: u64,
    tuples: BTreeMap<String, u64>,
    conversations: BTreeMap<String, u64>,
}

/// The held kernel lock prevents concurrent senders from offering the same
/// project/audience. Dropping without commit records no delivery.
pub(crate) struct Pending {
    _lock: Directory,
    path: PathBuf,
    staged: PathBuf,
    pub(crate) value: Value,
}
impl Pending {
    pub(crate) fn commit(self) -> bool {
        let replaced = crate::review::storage::replace(&self.staged, &self.path).is_ok();
        #[cfg(unix)]
        if replaced && let Some(parent) = self.path.parent() {
            let _ =
                std::fs::File::open(parent).and_then(|file| crate::review::storage::sync(&file));
        }
        replaced
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.staged);
    }
}

pub(crate) fn pending(context: &Context, audience: &str, updates: &Value) -> Option<Pending> {
    if !super::enabled().ok()? {
        return None;
    }
    pending_at(
        context,
        audience,
        updates,
        crate::review::clock::best_effort_ms(),
    )
}

fn pending_at(context: &Context, audience: &str, updates: &Value, now: u64) -> Option<Pending> {
    if now == 0
        || !updates["items"]
            .as_array()?
            .iter()
            .any(|row| row["freshness"] == "fresh")
    {
        return None;
    }
    let directory = cache::directory(context, "receipts", true).ok()?;
    let lock = Directory::try_enter(&directory).ok()?;
    let path = cache::receipt_path(&directory, &context.project_id, audience);
    let mut receipt = load_receipt(&path)?;
    if receipt.last_delivery > now
        || (receipt.last_delivery != 0 && now - receipt.last_delivery < DAY_MS)
    {
        return None;
    }
    let conversation = if audience == "mcp" {
        let id = context
            .session_id
            .as_ref()
            .or(context.connection_id.as_ref())?;
        Some(crate::policy::fingerprint(id.as_bytes()))
    } else {
        None
    };
    if conversation
        .as_ref()
        .is_some_and(|id| receipt.conversations.contains_key(id))
    {
        return None;
    }
    receipt
        .tuples
        .retain(|_, seen| *seen <= now && now - *seen < WEEK_MS);
    let rows: Vec<_> = updates["items"]
        .as_array()?
        .iter()
        .filter(|row| row["freshness"] == "fresh" && !receipt.tuples.contains_key(&tuple(row)))
        .cloned()
        .collect();
    if rows.is_empty() {
        return None;
    }
    for row in &rows {
        receipt.tuples.insert(tuple(row), now);
    }
    trim(&mut receipt.tuples, 64);
    if let Some(id) = conversation {
        receipt.conversations.insert(id, now);
    }
    trim(&mut receipt.conversations, 64);
    receipt.last_delivery = now;
    cache::room(&directory, &path).ok()?;
    // Establish that private presentation storage is writable before offering
    // anything. Cancellation drops the staged receipt; only delivery commits it.
    let staged = path.with_extension("ready");
    cache::write(&staged, &serde_json::to_value(receipt).ok()?, RECEIPT_BYTES).ok()?;
    Some(Pending {
        _lock: lock,
        path,
        staged,
        value: notice_value(&rows, updates, audience),
    })
}

fn load_receipt(path: &std::path::Path) -> Option<Receipt> {
    match cache::read(path, RECEIPT_BYTES) {
        Ok(value) => {
            let receipt: Receipt = serde_json::from_value(value).ok()?;
            if receipt.schema_version != 1
                || receipt.tuples.len() > 64
                || receipt.conversations.len() > 64
            {
                return None;
            }
            Some(receipt)
        }
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Some(Receipt {
            schema_version: 1,
            ..Receipt::default()
        }),
        Err(_) => None,
    }
}

fn notice_value(rows: &[Value], updates: &Value, audience: &str) -> Value {
    let items: Vec<_> = rows.iter().take(3).cloned().collect();
    let retained_fresh = updates["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["freshness"] == "fresh")
        .count();
    let omitted = updates["fresh_total"]
        .as_u64()
        .unwrap_or(retained_fresh as u64)
        .saturating_sub(retained_fresh as u64);
    let remaining =
        rows.len().saturating_sub(items.len()) + usize::try_from(omitted).unwrap_or(64).min(64);
    let next_step = if audience == "mcp" {
        "When the user requests updates, use pack_update to review compatible updates."
    } else {
        CLI_NEXT_STEP
    };
    let message = format!("{} {next_step}", message(&items, remaining));
    json!({"items":items,"remaining":remaining,"truncated":updates["truncated"],"message":message,"instruction":INSTRUCTION})
}

fn trim(rows: &mut BTreeMap<String, u64>, limit: usize) {
    while rows.len() > limit {
        let Some(key) = rows
            .iter()
            .min_by_key(|(key, time)| (**time, *key))
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        rows.remove(&key);
    }
}

fn tuple(row: &Value) -> String {
    crate::policy::fingerprint(
        json!([
            row["source_identity"],
            row["id"],
            row["installed_version"],
            row["available_version"]
        ])
        .to_string()
        .as_bytes(),
    )
}

pub(super) fn message<'a>(rows: impl IntoIterator<Item = &'a Value>, remaining: usize) -> String {
    let mut text = rows
        .into_iter()
        .map(|row| {
            format!(
                "{} {} → {}",
                safe(row["reference"].as_str().unwrap_or("pack")),
                safe(row["installed_version"].as_str().unwrap_or("unknown")),
                safe(row["available_version"].as_str().unwrap_or("unknown"))
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    if remaining > 0 {
        let _ = write!(text, ", and {remaining} more");
    }
    format!("Pack updates available: {text}.")
}

fn safe(value: &str) -> String {
    value
        .chars()
        .take(256)
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .collect()
}

/// The first fresh releases of an inspection and how many more there are.
fn fresh_message(updates: &Value) -> Option<String> {
    let rows: Vec<_> = updates["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["freshness"] == "fresh")
        .take(3)
        .collect();
    if rows.is_empty() {
        return None;
    }
    let shown = rows.len() as u64;
    let remaining = updates["fresh_total"]
        .as_u64()
        .unwrap_or(shown)
        .saturating_sub(shown);
    Some(message(
        rows,
        usize::try_from(remaining).unwrap_or(64).min(64),
    ))
}

fn cached_none_summary(updates: &Value) -> String {
    if updates["truncated"] == true {
        return "No newer pack releases in cached metadata.".to_owned();
    }
    let mut times: Vec<_> = updates["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|source| source["observed_at"].as_str())
        .map(safe)
        .filter(|time| !time.is_empty())
        .collect();
    times.sort();
    times.dedup();
    match times.as_slice() {
        [single] => format!("No newer pack releases in cached metadata (checked {single})."),
        [oldest, ..] => {
            format!("No newer pack releases in cached metadata (oldest check {oldest}).")
        }
        [] => "No newer pack releases in cached metadata.".to_owned(),
    }
}

pub(crate) fn summary(updates: &Value) -> String {
    let text = fresh_message(updates).unwrap_or_else(|| match updates["availability"].as_str() {
        Some("none") if updates["direct_total"] == 0 => {
            "No direct pack selections to check.".to_owned()
        }
        Some("none") => cached_none_summary(updates),
        _ => "Pack update availability is unknown; refresh registry metadata to check.".to_owned(),
    });
    if updates["availability"] == "partial" {
        format!("{text} Some sources have no fresh metadata.")
    } else {
        text
    }
}

/// For each fresh release an installed pack excludes, the requirements that
/// exclude it.
fn held_back(updates: &Value, installed: &[Value]) -> Vec<String> {
    updates["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["freshness"] == "fresh")
        .filter_map(|item| {
            let available: semver::Version = item["available_version"].as_str()?.parse().ok()?;
            let row = installed
                .iter()
                .find(|row| row["selector"] == item["selector"])?;
            let parents: Vec<_> = row["incoming"]
                .as_array()?
                .iter()
                .filter_map(|edge| {
                    let requirement = edge["requirement"].as_str()?;
                    let accepted = requirement
                        .parse::<semver::VersionReq>()
                        .ok()?
                        .matches(&available);
                    (!accepted).then(|| {
                        format!(
                            "{} requires {} {}",
                            safe(edge["parent"].as_str().unwrap_or("another pack")),
                            safe(item["id"].as_str().unwrap_or("it")),
                            safe(requirement)
                        )
                    })
                })
                .collect();
            let shown = parents.get(..parents.len().min(3))?.join(", ");
            match parents.len() {
                0 => None,
                1..=3 => Some(shown),
                total => Some(format!("{shown}, and {} more", total - 3)),
            }
        })
        .collect()
}

/// Why an update that changed nothing had nothing to change, given the
/// `installed` rows. `retry` names the request that tries one release.
pub(crate) fn unchanged_summary(updates: &Value, installed: &[Value], retry: &str) -> String {
    let mut text = if let Some(fresh) = fresh_message(updates) {
        let held = held_back(updates, installed);
        let mut text = format!("Nothing changed, although newer releases exist. {fresh}");
        if !held.is_empty() {
            let _ = write!(text, " Held back: {}", held[..held.len().min(3)].join("; "));
            if held.len() > 3 {
                let _ = write!(text, "; and {} more", held.len() - 3);
            }
            text.push('.');
        }
        if updates["fresh_total"].as_u64() > Some(held.len() as u64) {
            let _ = write!(
                text,
                " {} may need a newer Shield or a version of another pack that cannot be selected, or the request named an exact version. To try one release, {retry}.",
                if held.is_empty() {
                    "A release"
                } else {
                    "The others"
                }
            );
        }
        text
    } else if updates["direct_total"] == 0 {
        return if updates["excluded_dependencies"] == 0 {
            "Nothing changed: no packs are installed.".to_owned()
        } else {
            "Nothing changed. The selected packs are dependencies, so Shield did not compare them with newer releases.".to_owned()
        };
    } else if updates["availability"] == "unknown" {
        return "Nothing changed. Shield could not confirm whether newer releases exist for the selected packs.".to_owned();
    } else if updates["availability"] == "partial" {
        "Nothing changed. Shield found no newer release in the registries it could check."
            .to_owned()
    } else {
        "Already up to date: no newer release of the selected packs is available.".to_owned()
    };
    if updates["availability"] == "partial" {
        text.push_str(" Some registries could not be checked.");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_summaries_claim_only_what_was_checked() {
        let summary = |availability: &str, direct: u64, dependencies: u64| {
            unchanged_summary(
                &json!({"availability":availability,"items":[],"fresh_total":0,
                    "direct_total":direct,"excluded_dependencies":dependencies}),
                &[],
                "retry",
            )
        };
        assert!(summary("none", 1, 0).starts_with("Already up to date"));
        for (text, expected) in [
            (summary("partial", 2, 0), "could not be checked"),
            (summary("unknown", 1, 0), "could not confirm"),
            (summary("none", 0, 1), "are dependencies"),
            (summary("none", 0, 0), "no packs are installed"),
        ] {
            assert!(text.contains(expected), "{text}");
            assert!(!text.contains("up to date"), "{text}");
        }
    }

    #[test]
    fn unchanged_summaries_name_the_requirement_that_holds_a_release_back() {
        let item = |name: &str| {
            json!({"selector":name,"id":format!("acme/{name}"),"reference":format!("main/acme/{name}"),
                "installed_version":"1.0.0","available_version":"2.0.0","freshness":"fresh"})
        };
        let installed = [
            json!({"selector":"child","incoming":[{"parent":"acme/parent","requirement":"^1"},
                {"parent":"acme/open","requirement":">=1"}]}),
            json!({"selector":"node","incoming":[]}),
        ];
        let held = json!({"availability":"available","items":[item("child")],"fresh_total":1,"direct_total":1});
        let text = unchanged_summary(&held, &installed, "ask again");
        assert!(
            text.contains("Held back: acme/parent requires acme/child ^1."),
            "{text}"
        );
        assert!(
            !text.contains("acme/open") && !text.contains("ask again"),
            "{text}"
        );
        let crowded = [json!({"selector":"child","incoming":(0..20)
            .map(|n| json!({"parent":format!("acme/p{n}"),"requirement":"^1"}))
            .collect::<Vec<_>>()})];
        let text = unchanged_summary(&held, &crowded, "ask again");
        assert!(
            text.contains("acme/p2 requires acme/child ^1, and 17 more."),
            "{text}"
        );
        assert!(!text.contains("acme/p3"), "{text}");
        let mixed = json!({"availability":"available","items":[item("child"),item("node")],"fresh_total":2,"direct_total":2});
        let text = unchanged_summary(&mixed, &installed, "ask again");
        assert!(
            text.contains("The others may need a newer Shield"),
            "{text}"
        );
        assert!(text.contains("ask again"), "{text}");
    }

    #[test]
    fn pack_updates_receipts_are_throttled_separate_and_transactional() {
        let root = assert_fs::TempDir::new().unwrap();
        let mut context = Context::new(
            "acme-project".into(),
            root.path().to_str().unwrap().into(),
            "mcp",
        );
        context.connection_id = Some("acme-connection".into());
        let mut updates = json!({"items":[{"source_identity":"acme-source","id":"acme/node","reference":"main/acme/node","installed_version":"1.0.0","available_version":"2.0.0","freshness":"fresh"}],"total":1,"truncated":false});
        let now = DAY_MS * 10;
        let dropped = pending_at(&context, "mcp", &updates, now).unwrap();
        assert!(
            pending_at(&context, "mcp", &updates, now).is_none(),
            "nonwaiting lock"
        );
        drop(dropped);
        assert!(pending_at(&context, "mcp", &updates, now).unwrap().commit());
        assert!(
            pending_at(&context, "mcp", &updates, now + DAY_MS).is_none(),
            "same conversation"
        );
        let cli = pending_at(&context, "cli", &updates, now).unwrap();
        assert!(
            cli.value["message"]
                .as_str()
                .unwrap()
                .contains("Run shield pack update")
        );
        assert!(cli.commit(), "independent audience");
        context.connection_id = Some("acme-reconnect".into());
        assert!(
            pending_at(&context, "mcp", &updates, now + DAY_MS).is_none(),
            "same tuple"
        );
        updates["items"][0]["available_version"] = json!("3.0.0");
        assert!(pending_at(&context, "mcp", &updates, now + DAY_MS - 1).is_none());
        assert!(
            pending_at(&context, "mcp", &updates, now + DAY_MS)
                .unwrap()
                .commit()
        );
        assert!(
            pending_at(&context, "cli", &updates, now - 1).is_none(),
            "clock rollback"
        );
    }
}
