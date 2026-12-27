//! User-facing confirmation from a validated retained proposal, never model prose.
mod arguments;
mod scope;
use crate::review::{changes::diff::access_path, model::Proposal};
use serde_json::Value;

fn text(value: &Value) -> String {
    let value = match value {
        Value::String(value) => value.clone(),
        Value::Null => "not set".into(),
        Value::Bool(true) => "enabled".into(),
        Value::Bool(false) => "disabled".into(),
        Value::Number(value) => value.to_string(),
        Value::Array(values) => values.iter().map(text).collect::<Vec<_>>().join(", "),
        Value::Object(values) => values
            .iter()
            .map(|(key, value)| format!("{key}: {}", text(value)))
            .collect::<Vec<_>>()
            .join("; "),
    };
    let mut result: String = value
        .chars()
        .filter(|c| !c.is_control())
        .take(180)
        .collect();
    if result.len() < value.len() {
        // Shorten at a word boundary when one is close, so words stay whole.
        if let Some(end) = result.rfind(' ').filter(|end| *end >= 120) {
            result.truncate(end);
            result.truncate(result.trim_end_matches([',', ';', ':']).len());
        }
        result.push('…');
    }
    result
}

fn override_review(comparison: &Value) -> Option<String> {
    let overrides = &comparison["override_permission_review"];
    overrides.as_object()?;
    let effect = if overrides["complete"] == true {
        match overrides["relation"].as_str() {
            Some("expansive" | "mixed") => "includes a proven expansion in the compared domain",
            Some("restrictive") => "is restrictive in the compared domain",
            Some("equivalent") => "has unchanged decisions in the compared domain",
            _ => "unknown",
        }
    } else {
        "unknown because the comparison is incomplete"
    };
    Some(format!(
        "Proposal with overrides: {effect}. This describes the whole proposal, without attributing the result to one override."
    ))
}

fn name(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or("pack")
        .rsplit('/')
        .next()
        .unwrap_or("pack")
        .to_owned()
}

/// The complete form message: a question, the summary and what each answer does.
pub(super) fn message(proposal: &Proposal, args: &Value) -> String {
    format!(
        "Approve this Shield policy change?\n\n{}\nAccept applies this change to this project. Decline leaves its policy unchanged.",
        summary(proposal, args)
    )
}

/// Ends a shortened one-change headline, so it never reads as the whole change.
const HEADLINE_MORE: &str = "More details are in the confirmation form.";

/// One line naming the changes, for a short tool-result preview. A single
/// change keeps every folder it changes, which `access_path_lines` bounds;
/// other long descriptions keep their first two lines and say more follows.
pub(super) fn headline(changes: &Value) -> Option<String> {
    let changes = changes.as_array().filter(|changes| !changes.is_empty())?;
    let [change] = changes.as_slice() else {
        return Some(batch_line(changes));
    };
    let lines = change_lines(change);
    if change["kind"] == "access_paths" {
        return Some(lines.join(" "));
    }
    Some(shortened(lines).join(" "))
}

/// Keeps the first two lines and marks the rest as left to the form.
fn shortened(mut lines: Vec<String>) -> Vec<String> {
    if lines.len() > 2 {
        lines.truncate(2);
        lines.push(HEADLINE_MORE.into());
    }
    lines
}

/// The plain-language change summary, without a question or answer labels, for
/// hosts whose own prompt supplies them.
pub(super) fn summary(proposal: &Proposal, args: &Value) -> String {
    captured_summary(&proposal.candidate, proposal.reviewed_files.is_some(), args)
}
pub(super) fn captured_summary(candidate: &Value, reviewed_files: bool, args: &Value) -> String {
    let mut lines = Vec::new();
    let comparison = &args["review"]["comparison"];
    // Codex shows only a short preview of each approval argument.
    // Lead with the host-access change and the exact prefix it covers.
    for (change, heading) in [
        ("added", "Grant Codex host access outside its sandbox."),
        ("removed", "Remove Codex host access for these prefixes."),
    ] {
        let Some(prefixes) = comparison["codex_prefixes"][change]
            .as_array()
            .filter(|rows| !rows.is_empty())
        else {
            continue;
        };
        if change == "added"
            && prefixes
                .iter()
                .any(|prefix| prefix["trust_project_node_scripts"] == true)
        {
            lines.push(
                "Trust project Node scripts and grant Codex host access outside its sandbox."
                    .into(),
            );
        } else {
            lines.push(heading.into());
        }
        for prefix in prefixes {
            for pattern in crate::review::model::approval::prefix_patterns(prefix) {
                let positions = pattern.as_array().into_iter().flatten();
                let pattern = positions
                    .map(|position| match position.as_array().map(Vec::as_slice) {
                        Some([token]) => token.to_string(),
                        _ => position.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(crate::review::operator::label(&Value::String(format!(
                    "[{pattern}]"
                ))));
            }
        }
        lines.push(String::new());
    }
    if reviewed_files {
        lines.push("Adopt the current edits to this project's .shield policy files.".into());
    }
    let changes = args["changes"].as_array().map_or(&[][..], Vec::as_slice);
    // Several changes lead with one line naming them all, which is what a
    // host showing only the first line can display.
    if changes.len() > 1 {
        lines.push(batch_line(changes));
    }
    for change in changes.iter().take(6) {
        lines.extend(change_lines(change));
    }
    if changes.len() > 6 {
        lines.push(format!(
            "Plus {} additional changes in this proposal.",
            changes.len() - 6
        ));
    }
    append_pack_permissions(&mut lines, candidate, changes);
    append_command_checks(&mut lines, comparison);
    lines.push(String::new());
    if let Some(summary) = override_review(comparison) {
        lines.push(summary);
    }
    if comparison["complete"] != true {
        // Name what was not compared, and whether the examples are real changes.
        let examples = !comparison["expansion"].is_null() || !comparison["restriction"].is_null();
        let unsupported = comparison["incomplete_reason"] == "unsupported-semantic-domain";
        // Examples without a change prove nothing, so no claim is made then.
        lines.push(match (unsupported, examples) {
            (true, true) => "Shield compared example commands only; file, web and pack precondition rules are not compared, so the changes below are examples, not a complete list.",
            (true, false) => "Shield could not compare this change: rules for files, web requests and pack preconditions are not compared.",
            (false, true) => "Shield could not compare every command, so the changes below are examples, not a complete list.",
            (false, false) => "Shield could not compare every command; the summary is not a guarantee for every command.",
        }.into());
    } else if comparison["relation"] == "equivalent" {
        lines.push(if comparison["algorithm"] == "selected-permission-structure-identity-v1" {
            "The supported request domains have identical permission structure; this does not establish host effects or approve the change."
        } else {
            "No command decision changes were found in the supported comparison."
        }.into());
    }
    lines.extend(feedback_lines(comparison));
    for (kind, label) in [
        ("expansion", "More permission"),
        ("restriction", "Less permission"),
    ] {
        let witness = &comparison[kind];
        if !witness.is_null() {
            lines.push(format!(
                "{label}: {} ({} → {}).",
                command(&witness["request"]),
                text(&witness["before"]),
                text(&witness["after"])
            ));
        }
    }
    for line in comparison["formatting"].as_array().into_iter().flatten() {
        lines.push(text(line));
    }
    lines.join("\n").trim_end().to_owned()
}

fn append_command_checks(lines: &mut Vec<String>, comparison: &Value) {
    if let Some(checks) = comparison["command_checks"].as_array() {
        lines.push("Checked command variants against this proposal.".into());
        for check in checks {
            lines.push(format!(
                "{} in {} ({} → {}).",
                command(check),
                text(&check["cwd"]),
                text(&check["before"]),
                text(&check["after"])
            ));
        }
    }
}

fn append_pack_permissions(lines: &mut Vec<String>, candidate: &Value, changes: &[Value]) {
    // Permission descriptions come from the candidate's exact acquired pack bytes.
    for change in changes
        .iter()
        .filter(|c| c["kind"] == "pack" && c["change"] != "removed" && c["change"] != "disabled")
        .take(2)
    {
        let pack = candidate["packs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|source| crate::policy::parse::<Value>(source.as_str()?).ok())
            .find(|pack| pack["id"] == change["id"] && pack["version"] == change["version"]);
        if let Some(pack) = pack {
            lines.extend(pack_lines(&pack));
        }
    }
}

fn feedback_lines(comparison: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    let feedback = &comparison["feedback_changes"];
    if feedback["changed"] == true {
        lines.push("Agent guidance changes (separate from permissions):".into());
        for row in feedback["entries"].as_array().into_iter().flatten() {
            lines.push(format!(
                "{} / {}: {} → {}",
                text(&row["owner"]),
                text(&row["entry_id"]),
                row["before"],
                row["after"]
            ));
        }
    }
    if feedback["complete"] == false {
        lines.push(
            "The agent guidance summary is incomplete; its entry, byte or work budget was reached."
                .into(),
        );
    }
    lines
}

fn change_lines(change: &Value) -> Vec<String> {
    if crate::review::changes::diff::is_mcp_tool_change(change) {
        return crate::review::changes::diff::mcp_tool_lines(change, text);
    }
    let local = if change["layer"] == "local" {
        " (local only)"
    } else {
        ""
    };
    let line = match change["kind"].as_str() {
        Some("pack") if change["change"] == "disabled" => format!(
            "Disable the {} rule pack, version {}{local}.",
            name(&change["id"]),
            text(&change["version"])
        ),
        Some("pack") if change["change"] == "mode" || change["change"] == "role" => {
            let to = if change["change"] == "role" {
                format!("a {} selection", text(&change["role"]))
            } else {
                text(&change["mode"])
            };
            format!(
                "Change the {} rule pack to {to} (was {}){local}.",
                name(&change["id"]),
                text(&change["from"])
            )
        }
        Some("pack") => {
            let action = match change["change"].as_str() {
                Some("added") => "Add",
                Some("removed") => "Remove",
                _ => "Update",
            };
            let from = if change["change"] == "updated" {
                format!(" (was version {})", text(&change["from"]))
            } else {
                String::new()
            };
            let selection = if change["dependency"] == true {
                " · dependency"
            } else if change["mode"] == "pinned" {
                " · pinned"
            } else if change["mode"] == "tracking" {
                " · tracking"
            } else {
                ""
            };
            format!(
                "{action} the {} rule pack — version {}{from}{selection}{local}.",
                name(&change["id"]),
                text(&change["version"])
            )
        }
        Some("rule") => return scope::rule_lines(change, local),
        Some("mcp") => format!(
            "Change MCP connection {}{local}. Shield shows its captured settings in the confirmation form and publishes owned connection entries for registered agents.",
            text(&change["id"])
        ),
        Some("access_paths") => return access_path_lines(change, local),
        Some("policy_contract") => {
            return crate::review::changes::diff::migration_lines(change, text);
        }
        Some("setting" | "override") => format!(
            "{}: {} {} for the {} rule pack{local} ({} → {}).{}",
            if change["kind"] == "setting" {
                "Setting"
            } else {
                "Rule override"
            },
            text(&change["name"]),
            text(&change["change"]),
            name(&change["id"]),
            text(&change["before"]),
            text(&change["after"]),
            if change["widens"] == true {
                " This entry may broaden permission."
            } else {
                ""
            }
        ),
        _ => "Additional policy configuration changes are included.".into(),
    };
    vec![line]
}

/// One access level's folders added or removed by an access change.
struct FolderChange {
    access: &'static str,
    added: bool,
    /// At most four folders, as shown text.
    shown: Vec<String>,
    /// Every folder this change adds or removes at this level.
    count: usize,
}

fn folder_changes(change: &Value) -> Vec<FolderChange> {
    let mut changes = Vec::new();
    for access in ["read", "write", "deny_read", "deny_write"] {
        let old = change["before"][access]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let new = change["after"][access]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        for (from, to, added) in [(new, old, true), (old, new, false)] {
            let paths: Vec<_> = from.iter().filter(|path| !to.contains(path)).collect();
            if !paths.is_empty() {
                changes.push(FolderChange {
                    access,
                    added,
                    shown: paths
                        .iter()
                        .take(4)
                        .map(|path| access_path(path, text))
                        .collect(),
                    count: paths.len(),
                });
            }
        }
    }
    changes
}

fn access_path_lines(change: &Value, local: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for folders in folder_changes(change) {
        let (label, add, remove) = match folders.access {
            "read" => ("read files in", "Allow agents to", "Remove permission to"),
            "write" => (
                "read and change files in",
                "Allow agents to",
                "Remove permission to",
            ),
            "deny_read" => (
                "read",
                "Deny permission to",
                "Remove the explicit denial to",
            ),
            _ => (
                "change",
                "Deny permission to",
                "Remove the explicit denial to",
            ),
        };
        let verb = if folders.added { add } else { remove };
        for path in &folders.shown {
            lines.push(format!("{verb} {label} {path}{local}."));
        }
        if folders.count > 4 {
            lines.push(format!(
                "Plus {} more {} folder changes.",
                folders.count - 4,
                folders.access
            ));
        }
    }
    lines
}

/// "allow read access to /a, /b (+3 more) and remove write access to /c" for a
/// batch line, with the same folder cap as the confirmation form.
fn access_path_brief(change: &Value) -> String {
    let parts: Vec<_> = folder_changes(change)
        .into_iter()
        .map(|folders| {
            let more = if folders.count > 4 {
                format!(" (+{} more)", folders.count - 4)
            } else {
                String::new()
            };
            let (verb, level) = match folders.access.strip_prefix("deny_") {
                Some(level) if folders.added => ("deny", level),
                Some(level) => ("stop denying", level),
                None if folders.added => ("allow", folders.access),
                None => ("remove", folders.access),
            };
            format!(
                "{verb} {level} access to {}{more}",
                folders.shown.join(", ")
            )
        })
        .collect();
    if parts.is_empty() {
        return "change folder access".into();
    }
    let local = if change["layer"] == "local" {
        " (local only)"
    } else {
        ""
    };
    format!("{}{local}", parts.join(" and "))
}

/// "3 changes: allow `npm run dev`; add the node rule pack; …" in plain words.
fn batch_line(changes: &[Value]) -> String {
    let shown: Vec<_> = changes.iter().take(6).map(brief).collect();
    let more = if changes.len() > 6 { "; …" } else { "" };
    format!("{} changes: {}{more}.", changes.len(), shown.join("; "))
}

/// A few words naming one change. Rule names and reasons come from the agent,
/// so a rule is named by its decision and command.
fn brief(change: &Value) -> String {
    match change["kind"].as_str() {
        Some("pack") => {
            let action = match change["change"].as_str() {
                Some("added") => "add",
                Some("removed") => "remove",
                Some("disabled") => "disable",
                _ => "update",
            };
            format!("{action} the {} rule pack", name(&change["id"]))
        }
        Some("rule") => {
            let rule = if change["rule"].is_object() {
                &change["rule"]
            } else {
                &change["after"]
            };
            let conditions = &rule["conditions"];
            match (rule["decision"].as_str(), conditions["executable"].as_str()) {
                (Some(decision), Some(executable)) if change["change"] != "removed" => {
                    if let Some(command) = scope::closed_command(rule) {
                        return format!("{decision} {command}");
                    }
                    let arguments = &conditions["arguments"];
                    let mut words = vec![executable.to_owned()];
                    words.extend(
                        arguments["values"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .take(6)
                            .map(text),
                    );
                    let shown = text(&Value::String(words.join(" ")));
                    // Only exact arguments name the whole command; anything
                    // else must not read as every use of the executable.
                    match arguments["kind"].as_str() {
                        Some("exact") => format!("{decision} `{shown}`"),
                        Some("prefix") => format!("{decision} `{shown} …`"),
                        None | Some("any") => format!("{decision} any `{executable}`"),
                        Some(_) => format!("{decision} limited `{executable}` forms"),
                    }
                }
                _ => format!("{} rule", text(&change["change"])),
            }
        }
        Some("access_paths") => access_path_brief(change),
        Some("policy_contract") => "switch to explicit access policy".into(),
        Some("mcp") => format!("change MCP connection {}", text(&change["id"])),
        _ if crate::review::changes::diff::is_mcp_tool_change(change) => {
            "change whole-tool MCP permissions".into()
        }
        _ => "change pack settings".into(),
    }
}

fn command(request: &Value) -> String {
    if let Some(source) = request.get("source") {
        return text(source);
    }
    let mut words = vec![text(&request["executable"])];
    words.extend(
        request["arguments"]
            .as_array()
            .into_iter()
            .flatten()
            .take(8)
            .map(text),
    );
    text(&Value::String(words.join(" ")))
}

fn pack_lines(pack: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    if pack["description"].is_string() {
        lines.push(text(&pack["description"]));
    }
    if pack["mcp_integrations"]
        .as_object()
        .is_some_and(|integrations| !integrations.is_empty())
    {
        lines.push("MCP: the pack's rules apply automatically to matching configured servers, including servers configured later.".into());
    }
    for (decision, label) in [
        ("allow", "Without asking"),
        ("ask", "Still asks"),
        ("deny", "Blocks"),
    ] {
        // Lead with the descriptions that cover the most rules, which name the
        // pack's main permissions; ties keep the pack author's order.
        let mut reasons: Vec<(String, usize)> = Vec::new();
        for reason in pack["rules"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|rule| rule["decision"] == decision)
            .filter_map(|rule| rule["reason"].as_str())
        {
            let reason = text(&Value::String(reason.into()));
            match reasons.iter_mut().find(|(known, _)| *known == reason) {
                Some((_, count)) => *count += 1,
                None => reasons.push((reason, 1)),
            }
        }
        reasons.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        if !reasons.is_empty() {
            let shown = reasons
                .iter()
                .take(2)
                .map(|(reason, _)| reason.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            lines.push(format!(
                "{label}: {shown}{}",
                if reasons.len() > 2 {
                    " Other rules also apply."
                } else {
                    ""
                }
            ));
        }
    }
    if !lines.is_empty() {
        lines.push("These outcomes apply only when the pack's conditions and requirements are met; other active rules still apply.".into());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prefix_reviews_confirmation_escapes_invisible_literals() {
        let token = "acme\u{202e}\u{200b}";
        let args = json!({"review":{"comparison":{"complete":true,"codex_prefixes":{
            "added":[{"owner":"acme/tools","rule":"codex_executable_prefixes","pattern":[[token]]}],
            "removed":[{"owner":"acme/tools","rule":"read","pattern":[["acme"],[token]]}]}}}});
        let shown = captured_summary(&json!({}), false, &args);
        for c in ['\u{202e}', '\u{200b}'] {
            assert!(!shown.contains(c));
            assert!(shown.contains(&c.escape_default().to_string()));
        }
    }
    #[test]
    fn confirmation_separates_agent_feedback_from_permission_proof() {
        let lines=feedback_lines(&json!({"feedback_changes":{"changed":true,"complete":false,"entries":[{"owner":"custom","entry_id":"read","before":{"guidance":{"message":"Before guidance"}},"after":{"guidance":{"message":"After guidance"}}}]}})).join("\n");
        assert!(lines.contains("separate from permissions"));
        assert!(lines.contains("Before guidance"));
        assert!(lines.contains("After guidance"));
        assert!(lines.contains("summary is incomplete"));
        assert!(!lines.contains("approved"));
    }

    #[test]
    fn override_confirmation_names_incomplete_proposal_wide_composition() {
        let comparison = json!({"override_permission_review":{"scope":"proposal","complete":false,"relation":"unknown","widens":null}});
        let text = override_review(&comparison).unwrap();
        assert!(text.contains("unknown because the comparison is incomplete"));
        assert!(text.contains("whole proposal"));
        assert!(!text.contains("unchanged decisions"));
    }

    #[test]
    fn confirmation_leads_with_permission_scope_instead_of_rule_names() {
        let lines = change_lines(&json!({
            "kind":"rule", "change":"added", "layer":"local",
            "rule":{"id":"safe-git", "decision":"ask", "conditions":{
                "domain":"argv", "executable":"git", "arguments":{
                    "kind":"risk_tokens", "prefix":["push"], "any_of":["--force"]
                }
            }}
        }));
        assert!(lines[0].starts_with("added — ask for git (argument prefix: ‘push’"));
        assert!(lines[0].contains("at least one remaining token matching --force"));
        assert!(lines[0].ends_with(" (local only)."));
        assert!(lines.contains(&"Rule ID: safe-git (added).".into()));
        assert!(!lines[0].contains('{'));
    }

    #[test]
    fn confirmation_settings_and_command_selectors_are_plain_text() {
        let lines = change_lines(
            &json!({"kind":"setting","change":"updated","id":"canonic/node","name":"folders","before":["src", "test"],"after":["src", "test", "scripts"]}),
        );
        assert!(
            lines[0].starts_with("Setting: folders updated"),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("src, test → src, test, scripts"));
        let selector = command(&json!({"executable":{"any":["npm","pnpm"]}, "arguments":[]}));
        assert_eq!(selector, "any: npm, pnpm");
        assert!(!lines[0].contains('['));
        assert!(!selector.contains('{'));
    }

    #[test]
    fn confirmation_pack_describes_permissions_without_internal_json() {
        let pack = json!({"rules":[
            {"decision":"allow","reason":"Install local dependencies, including lifecycle scripts."},
            {"decision":"ask","reason":"Project scripts require review."},
            {"decision":"deny","reason":"Global installation changes the host."}
        ]});
        let mut lines = change_lines(
            &json!({"kind":"pack","change":"added","id":"canonic/node","version":"0.1.0"}),
        );
        lines.extend(pack_lines(&pack));
        let message = lines.join("\n");
        assert!(message.starts_with("Add the node rule pack — version 0.1.0."));
        assert!(
            message.contains(
                "Without asking: Install local dependencies, including lifecycle scripts."
            )
        );
        assert!(message.contains("Still asks: Project scripts require review."));
        assert!(message.contains("Blocks: Global installation changes the host."));
        assert!(!message.contains('{'));
    }

    #[test]
    fn confirmation_pack_lines_lead_with_the_most_covered_permissions() {
        let allow = |reason: &str| json!({"decision":"allow","reason":reason});
        let pack = json!({"rules":[
            allow("Create a default project manifest."),
            allow("Install local dependencies."),
            allow("Install local dependencies."),
            allow("Inspect dependency metadata."),
            allow("Inspect dependency metadata."),
            allow("Add tags.")
        ]});
        assert_eq!(
            pack_lines(&pack)[0],
            "Without asking: Install local dependencies. Inspect dependency metadata. Other rules also apply."
        );
    }

    #[test]
    fn confirmation_shortens_long_text_at_a_word_boundary() {
        let long = format!("{} skipping hooks.", "Rewrite history safely, ".repeat(8));
        let shown = text(&json!(long));
        assert!(shown.ends_with("safely, Rewrite…"), "{shown}");
        assert!(shown.chars().count() <= 181);
        assert!(text(&json!("x".repeat(200))).ends_with("x…"));
    }

    #[test]
    fn confirmation_closed_npm_forms_show_names_directory_and_script_effects() {
        let rule = |prefix| {
            json!({"kind":"rule","change":"added","rule":{
                "id":"project-scripts","decision":"allow","conditions":{
                    "domain":"argv","executable":"npm","cwd":{"exact":{"root":"project"}},
                    "arguments":{"kind":"options","prefix":prefix,"flags":[],"values":[],"operands":false}
                }
            }})
        };
        let scripts = rule(json!(["run",{"one_of":["dev","start","test","lint","format"]}]));
        let test = rule(json!(["test"]));
        let headline = headline(&json!([scripts, test])).unwrap();
        for expected in [
            "allow `npm run (dev|start|test|lint|format)`",
            "allow `npm test`",
            "no extra arguments",
            "working directory: exactly project directory",
            "future script edits and lifecycle hooks inherit this permission",
        ] {
            assert!(headline.contains(expected), "{headline}");
        }
        let lines = change_lines(&scripts);
        assert!(lines[0].contains("`npm run (dev|start|test|lint|format)`"));
        assert!(lines[0].contains("exactly project directory"));
        assert!(lines[0].contains("lifecycle hooks"));
    }

    #[test]
    fn confirmation_closed_forms_do_not_hide_options_or_selector_constraints() {
        let base = json!({"decision":"allow","conditions":{
            "domain":"argv","executable":"acme","arguments":{
                "kind":"options","prefix":["a b",{"one_of":["x","y"]}],
                "flags":[],"values":[],"operands":false
            }
        }});
        assert_eq!(
            scope::closed_command(&base).unwrap(),
            "`acme 'a b' (x|y)`; no extra arguments"
        );
        for (key, value) in [
            ("flags", json!(["--watch"])),
            ("values", json!(["--output"])),
            ("operands", json!(true)),
            ("leading", json!({"flags":["--verbose"]})),
            ("require_any", json!(["--watch"])),
            ("prefix", json!([{"glob":"*"}])),
            ("prefix", json!(["x".repeat(200)])),
        ] {
            let mut rule = base.clone();
            rule["conditions"]["arguments"][key] = value;
            assert!(scope::closed_command(&rule).is_none(), "{rule}");
        }
        let removed = json!({"kind":"rule","change":"removed","rule":base});
        assert_eq!(brief(&removed), "removed rule");
    }

    #[test]
    fn headline_describes_one_change_and_counts_and_names_several() {
        let pack = json!({"kind":"pack","change":"added","id":"acme/runtime","version":"1.0.0"});
        assert_eq!(
            headline(&json!([pack])).unwrap(),
            "Add the runtime rule pack — version 1.0.0."
        );
        assert_eq!(
            headline(&json!([pack, pack, pack])).unwrap(),
            "3 changes: add the runtime rule pack; add the runtime rule pack; add the runtime rule pack."
        );
        assert_eq!(headline(&json!([])), None);
    }

    #[test]
    fn headline_names_every_folder_of_one_access_change() {
        let folders = ["/srv/acme-a", "/srv/acme-b", "/srv/acme-c"];
        let change = json!({"kind":"access_paths","before":{},"after":{"read":folders}});
        let shown = headline(&json!([change])).unwrap();
        for folder in folders {
            assert!(shown.contains(folder), "{shown}");
        }
        assert!(!shown.contains(HEADLINE_MORE), "{shown}");
    }

    #[test]
    fn headline_keeps_the_folder_cap_and_its_count() {
        let folders: Vec<_> = (1..=6).map(|n| format!("/srv/acme-{n}")).collect();
        let change = json!({"kind":"access_paths","before":{},"after":{"write":folders}});
        let lines = change_lines(&change);
        // Four folders and one line counting the rest.
        assert_eq!(lines.len(), 5, "{lines:?}");
        let shown = headline(&json!([change])).unwrap();
        assert_eq!(shown, lines.join(" "));
        for folder in &folders[..4] {
            assert!(shown.contains(folder.as_str()), "{shown}");
        }
        for folder in &folders[4..] {
            assert!(!shown.contains(folder.as_str()), "{shown}");
        }
    }

    #[test]
    fn headline_marks_a_shortened_single_change() {
        let rule = json!({"kind":"rule","change":"added","rule":{
            "id":"acme-push","decision":"ask","conditions":{
                "domain":"argv","executable":"git","arguments":{
                    "kind":"risk_tokens","prefix":["push"],"any_of":["--force"]
                }
            }
        }});
        let lines = change_lines(&rule);
        assert!(lines.len() > 2, "{lines:?}");
        let shown = headline(&json!([rule])).unwrap();
        assert!(shown.starts_with(&lines[..2].join(" ")), "{shown}");
        assert!(shown.ends_with(HEADLINE_MORE), "{shown}");
        assert!(!shown.contains(lines.last().unwrap().as_str()), "{shown}");
    }

    #[test]
    fn headline_marks_only_descriptions_over_two_lines() {
        let lines = |count: usize| {
            (1..=count)
                .map(|n| format!("Line {n}."))
                .collect::<Vec<_>>()
        };
        assert_eq!(shortened(lines(2)), lines(2));
        assert_eq!(
            shortened(lines(3)),
            ["Line 1.", "Line 2.", HEADLINE_MORE].map(String::from)
        );
    }

    #[test]
    fn headline_names_the_folders_of_a_two_layer_access_batch() {
        let project = json!({"kind":"access_paths","before":{},"after":{"read":["/srv/acme-a"]}});
        let local = json!({"kind":"access_paths","layer":"local","before":{"write":["/srv/old"]},"after":{"write":["/srv/acme-b"]}});
        assert_eq!(
            headline(&json!([project, local])).unwrap(),
            "2 changes: allow read access to /srv/acme-a; allow write access to /srv/acme-b and remove write access to /srv/old (local only)."
        );
    }

    #[test]
    fn headline_names_the_denied_folders_of_an_access_batch() {
        let project =
            json!({"kind":"access_paths","before":{},"after":{"deny_read":["/srv/acme-secret"]}});
        let local = json!({"kind":"access_paths","layer":"local","before":{"deny_write":["/srv/acme-old"]},"after":{}});
        assert_eq!(
            headline(&json!([project, local])).unwrap(),
            "2 changes: deny read access to /srv/acme-secret; stop denying write access to /srv/acme-old (local only)."
        );
    }

    #[test]
    fn headline_names_the_folders_of_an_access_and_rule_batch() {
        let rule = json!({"kind":"rule","change":"added","rule":{
            "id":"acme-test","decision":"allow","conditions":{
                "domain":"argv","executable":"npm","arguments":{"kind":"exact","values":["test"]}
            }
        }});
        let folders: Vec<_> = (1..=6).map(|n| format!("/srv/acme-{n}")).collect();
        let access = json!({"kind":"access_paths","before":{},"after":{"write":folders}});
        assert_eq!(
            headline(&json!([rule, access])).unwrap(),
            format!(
                "2 changes: {}; allow write access to /srv/acme-1, /srv/acme-2, /srv/acme-3, /srv/acme-4 (+2 more).",
                brief(&rule)
            )
        );
    }

    #[test]
    fn confirmation_names_folder_permissions_and_local_scope() {
        let lines = change_lines(
            &json!({"kind":"access_paths","layer":"local","before":{"read":["/srv/old"]},"after":{"write":["/srv/acme"]}}),
        );
        assert!(lines.contains(
            &"Allow agents to read and change files in /srv/acme (local only).".to_owned()
        ));
        assert!(
            lines.contains(&"Remove permission to read files in /srv/old (local only).".to_owned())
        );
    }

    #[test]
    fn confirmation_names_the_project_folder_for_a_dot_entry() {
        let change = json!({"kind":"access_paths","before":{"deny_read":["."]},"after":{"deny_write":["."]}});
        assert_eq!(
            change_lines(&change),
            [
                "Remove the explicit denial to read the project folder.",
                "Deny permission to change the project folder."
            ]
        );
        assert_eq!(
            brief(&change),
            "stop denying read access to the project folder and deny write access to the project folder"
        );
    }
}
