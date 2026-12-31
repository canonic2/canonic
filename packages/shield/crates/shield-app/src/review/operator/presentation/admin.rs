//! Shared human reviews of retained administrative plans.
use super::{label, registries, setup};
use crate::review::{Error, hook_approval::MAX_FORM};
use serde_json::Value;
use std::fmt::Write as _;

pub(crate) const REVIEW_TOO_LARGE: &str = "confirmation_review_too_large: The material changes exceed this host's review limit. Review them in the operator terminal.";
pub(crate) const REVIEW_REQUIRES_DETAILS: &str = "confirmation_review_requires_details: Exact settings or affected commands need inspection. Review them in the operator terminal.";

pub(crate) fn form_refusal(error: &Error) -> Option<(&'static str, &'static str)> {
    match error {
        Error::Invalid(message @ (REVIEW_TOO_LARGE | REVIEW_REQUIRES_DETAILS)) => {
            message.split_once(": ")
        }
        _ => None,
    }
}

pub(crate) struct Review {
    heading: String,
    summary: String,
    requires_details: bool,
}

impl Review {
    pub(crate) fn form(&self) -> Result<String, Error> {
        if self.requires_details {
            return Err(Error::Invalid(REVIEW_REQUIRES_DETAILS));
        }
        let message = format!(
            "{}\n{}\nAccept to apply this captured plan. For exact details, use the operator terminal review.",
            self.heading, self.summary
        );
        if message.len() > MAX_FORM {
            return Err(Error::Invalid(REVIEW_TOO_LARGE));
        }
        Ok(message)
    }

    pub(in crate::review::operator) fn terminal(&self) -> (String, bool) {
        if self.heading.len() + self.summary.len() > MAX_FORM {
            return (
                format!(
                    "{}\nOpen Inspect details to review all material changes.\n",
                    self.heading
                ),
                true,
            );
        }
        (
            format!("{}\n{}", self.heading, self.summary),
            self.requires_details,
        )
    }
}

pub(crate) fn review(value: &Value, project: &str) -> Review {
    let scope = if value["scope"] == "user" {
        "user, across projects"
    } else {
        "project"
    };
    let root = value["project"].as_str().unwrap_or(project);
    let heading = format!(
        "Shield review for {} ({scope} scope)\n",
        label(&Value::String(root.into()))
    );
    let operation = value["operation"].as_str().unwrap_or_default();
    let (summary, requires_details) = match operation {
        "initialize project" | "reconcile project" => initialization(value),
        "set up agent integrations"
        | "remove Shield integrations"
        | "keep integrations"
        | "cancel interrupted agent setup"
        | "review conflicting agent setup" => integration(value),
        "history settings" => (history(value), false),
        "set reviewer" => (reviewer_set(value), false),
        "remove reviewer" => (reviewer_remove(value), false),
        "reject policy proposal" => (
            format!(
                "Reject pending proposal {}. The proposal will close without applying.\nReason: {}\n",
                label(&value["proposal"]["proposal_id"]),
                value["reason"]
                    .as_str()
                    .map_or_else(|| "none supplied".into(), |_| label(&value["reason"]))
            ),
            false,
        ),
        "reject policy proposals" => {
            let ids: Vec<String> = rows(&value["proposals"])
                .map(|proposal| label(&proposal["proposal_id"]))
                .collect();
            (
                format!(
                    "Reject {} pending proposals ({}). The proposals will close without applying.\nReason: {}\n",
                    ids.len(),
                    ids.join(", "),
                    value["reason"]
                        .as_str()
                        .map_or_else(|| "none supplied".into(), |_| label(&value["reason"]))
                ),
                false,
            )
        }
        _ => setup::review(value)
            .or_else(|| registries::review(value))
            .map_or_else(
                || (format!("Review {}.\n", label(&value["operation"])), true),
                |text| (text, false),
            ),
    };
    Review {
        heading,
        summary,
        requires_details,
    }
}

fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn names(value: &Value) -> String {
    rows(value).map(label).collect::<Vec<_>>().join(", ")
}

fn initialization(value: &Value) -> (String, bool) {
    let mut out = String::from("Initialize Shield with project enforcement enabled.\n");
    for pack in rows(&value["packs"]) {
        let _ = writeln!(
            out,
            "Install {} {}.",
            label(&pack["id"]),
            label(&pack["version"])
        );
    }
    if value["policy"].is_object() {
        setup::policy(&mut out, value);
    } else {
        // Setup in an agent session always begins from the starting policy.
        let _ = writeln!(out, "{}", setup::STARTING_EXCLUSIONS);
    }
    out.push_str("Setup does not verify host loading or interception.\n");
    let (integrations, requires_details) = integration(&value["integration_setup"]);
    out.push_str(&integrations);
    (out, requires_details)
}

fn history(value: &Value) -> String {
    let mode = |key: &str| {
        if value[key]["enabled"] == true {
            "on"
        } else {
            "off"
        }
    };
    let mut text = format!(
        "Request history {} → {}. Retention limit {} → {}.\n",
        mode("before"),
        mode("after"),
        label(&value["before"]["limit"]),
        label(&value["after"]["limit"])
    );
    if value["purge"] == true {
        text.push_str("Clear all retained request history.\n");
    } else if value["after"]["limit"].as_u64() < value["before"]["limit"].as_u64() {
        text.push_str("Older entries above the new limit will be removed.\n");
    }
    text
}

fn integration(value: &Value) -> (String, bool) {
    let mut out = String::new();
    let operation = label(&value["operation"]);
    if operation == "set up agent integrations" {
        out.push_str("Set up agent integrations.\n");
    } else {
        let _ = writeln!(out, "{operation}.");
    }
    if value["repair"] == true {
        out.push_str(
            "Replace conflicting Shield hooks and its MCP registration for the selected agents.\n",
        );
    }
    for field in [
        &value["effect"],
        &value["maintenance_scope"]["reason"],
        &value["private_definition_access"],
    ] {
        if field.is_string() {
            let _ = writeln!(out, "{}", label(field));
        }
    }
    let rules_only = crate::review::admin::only_creates_codex_rules(&value["files"])
        && rows(&value["agents"]).all(|agent| agent["change"] == "unchanged");
    for agent in rows(&value["agents"]).filter(|_| !rules_only) {
        let id = label(&agent["agent"]);
        let hooks = names(&agent["hooks"]);
        let _ = write!(
            out,
            "{} — {}",
            crate::agents::label(&id),
            label(&agent["change"])
        );
        if !hooks.is_empty() {
            let _ = write!(out, " · hooks {hooks}");
        }
        let removed = names(&agent["removed_hooks"]);
        if !removed.is_empty() {
            let _ = write!(out, " · remove hooks {removed}");
        }
        if agent["mcp_only"] == true {
            out.push_str(" · MCP only (no native hook enforcement)");
        }
        if agent["mcp_ownership"] == "external" {
            out.push_str(" · uses an externally managed MCP entry");
        }
        out.push('\n');
    }
    if rows(&value["agents"]).any(|agent| agent["change"] == "added" && agent["mcp_only"] != true) {
        out.push_str(
            "Agents gain scoped access to skills, temp files and supported session files.\n",
        );
    }
    if value["binary"].is_string() && (!rules_only || value["binary_changed"] == true) {
        let _ = writeln!(out, "Shield executable {}.", label(&value["binary"]));
    }
    if value["binary_changed"] == true {
        let _ = writeln!(
            out,
            "Replace the executable pinned at {}. Digest {} → {}.",
            label(&value["previous_binary"]),
            super::short(&value["previous_binary_digest"]),
            super::short(&value["binary_digest"]),
        );
    }
    if value["adopt_existing_entries"] == true {
        out.push_str("Adopt ownership of the existing matching Shield entries.\n");
    }
    if value["host"]["publish"].is_string() && !rules_only {
        let _ = writeln!(
            out,
            "{} publishes hooks to selected agents through {}.",
            label(&value["host"]["label"]),
            label(&value["host"]["publish"])
        );
        let targets = names(&value["host"]["hook_agents"]);
        if !targets.is_empty() {
            let _ = writeln!(out, "Available hooks: {targets}.");
        }
    }
    access(&mut out, value);
    dropped_ownership(&mut out, value);
    for (status, count) in file_counts(value) {
        if count != 0 {
            let _ = writeln!(
                out,
                "{status} {count} configuration {}.",
                if count == 1 { "file" } else { "files" }
            );
        }
    }
    let requires_details =
        connection_details(&mut out, value) || value["edited_definition"] == true;
    if requires_details {
        out.push_str("Inspect the exact settings and owned entries before approving.\n");
    }
    (out, requires_details)
}

fn dropped_ownership(out: &mut String, value: &Value) {
    for (field, text) in [
        ("agents", "native registrations"),
        ("private_launch_agents", "private launcher authority"),
    ] {
        if value["dropped_ownership"][field]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
        {
            let _ = writeln!(
                out,
                "Drop {text} for {}.",
                names(&value["dropped_ownership"][field])
            );
        }
    }
    if value["dropped_ownership"]["host"].is_string() {
        let _ = writeln!(
            out,
            "Drop ownership of the {} definition.",
            label(&value["dropped_ownership"]["host"])
        );
    }
    if value["dropped_ownership"]["legacy_interceptor"] == true {
        out.push_str("Drop ownership of the legacy interceptor.\n");
    }
}

fn connection_details(out: &mut String, value: &Value) -> bool {
    let mut requires_details = value["unclassified_recovery"] == true;
    for change in rows(&value["claude_mcp_permission_changes"]) {
        let action = if change["added"] == true {
            "Add"
        } else {
            "Remove"
        };
        let decision = label(&change["decision"]);
        let tool = label(&change["tool"]);
        let _ = writeln!(out, "{action} Claude native {decision} for {tool}.");
    }
    for change in rows(&value["codex_mcp_permission_changes"]) {
        let action = if change["added"] == true {
            "Add"
        } else {
            "Remove"
        };
        let _ = writeln!(
            out,
            "{action} Codex native {} for {} on {}.",
            label(&change["decision"]),
            label(&change["tool"]),
            label(&change["server"])
        );
    }
    for connection in rows(&value["connection_changes"]) {
        let action = label(&connection["change"]);
        let _ = writeln!(
            out,
            "{action} MCP connection {} for {}.",
            label(&connection["id"]),
            label(&connection["agent"])
        );
        if action == "Remove" {
            continue;
        }
        for (key, heading) in [("before", "Previous"), ("after", "New")] {
            let side = &connection[key];
            if side.is_null() {
                continue;
            }
            if let Some(description) = public_endpoint(side) {
                let _ = writeln!(out, "  {heading}: {description}");
            } else {
                requires_details = true;
            }
        }
    }
    requires_details
}

fn public_endpoint(connection: &Value) -> Option<String> {
    let endpoint = &connection["settings"]["url"];
    let parsed = url::Url::parse(endpoint.as_str()?).ok()?;
    if connection["source"] != "project"
        || connection["settings"]["type"] != "http"
        || parsed.query().is_some()
    {
        return None;
    }
    Some(format!(
        "{} at {} ({}, {}). Pack associations {}.",
        label(&connection["alias"]),
        label(endpoint),
        if connection["enabled"] == true {
            "enabled"
        } else {
            "disabled"
        },
        label(&connection["projection"]),
        label(&connection["packs"])
    ))
}

fn access(out: &mut String, value: &Value) {
    if value["initial_tool_approvals"] == true {
        let approvals = &value["tool_approvals"];
        let count = rows(&approvals["approved"]).count();
        let ask = names(&approvals["ask"]);
        if count != 0 {
            let _ = writeln!(
                out,
                "{count} tools skip host prompts. Shield still checks approvals."
            );
        }
        if !ask.is_empty() {
            let _ = writeln!(out, "Keep the host prompt for {ask}.");
        }
    } else {
        for (key, message, many) in [
            (
                "added",
                "Run without the host's tool prompt",
                "Skip the host's prompt for",
            ),
            (
                "removed",
                "Stop skipping the host's tool prompt",
                "Stop skipping the host's prompt for",
            ),
        ] {
            let tools = &value["approval_changes"][key];
            let count = rows(tools).count();
            if count > 3 {
                let _ = writeln!(out, "{many} {count} Shield tools.");
            } else if count != 0 {
                let tools = names(tools);
                let _ = writeln!(out, "{message}: {tools}.");
            }
        }
    }
    for (agent, mode) in value["default_modes"].as_object().into_iter().flatten() {
        if mode["before"] != mode["after"] && !mode["after"].is_null() {
            let _ = writeln!(
                out,
                "{} default mode: {}.",
                crate::agents::label(agent),
                super::setup::default_mode(&mode["after"])
            );
        }
    }
    prefix_summary(out, value);
}

pub(super) fn prefix_summary(out: &mut String, value: &Value) {
    if value["prefix_files_changed"] != true {
        return;
    }
    let prefixes = &value["codex_prefixes"];
    let count = rows(prefixes).count();
    if count == 0 {
        out.push_str("Remove Shield's Codex command rules.\n");
        return;
    }
    let _ = writeln!(
        out,
        "Publish {}. Matching allowed commands can run outside Codex's sandbox.",
        super::plural(count, "Codex command prefix", "Codex command prefixes")
    );
    if count > 3 {
        let mut sources = std::collections::BTreeMap::new();
        for prefix in rows(prefixes) {
            *sources.entry(label(&prefix["owner"])).or_insert(0usize) += 1;
        }
        let mut shown = Vec::new();
        for (owner, count) in sources.iter().take(4) {
            if owner.len() <= 64 {
                shown.push(format!("{owner} ({count})"));
            }
        }
        if shown.len() < sources.len() {
            shown.push(format!("{} more sources", sources.len() - shown.len()));
        }
        let _ = writeln!(out, "From {}", shown.join(", "));
    }
    if rows(prefixes)
        .any(|p| p["trust_project_node_scripts"] == true || p["trust_project_node_tests"] == true)
    {
        out.push_str("This trusts project Node code and its child processes.\n");
    }
    if count <= 3 {
        let details = super::policy::codex_prefixes(&serde_json::json!({"added":prefixes}));
        if details.len() <= 400 {
            out.push_str(&details);
        }
    }
}

fn file_counts(value: &Value) -> [(&str, usize); 3] {
    let mut counts = [("Create", 0), ("Update", 0), ("Remove", 0)];
    for file in crate::review::admin::changed_files(&value["files"]) {
        let index = if file["before"].is_null() {
            0
        } else if file["after"].is_null() {
            2
        } else {
            1
        };
        counts[index].1 += 1;
    }
    counts
}

/// This output is written only to the controlling terminal on explicit request.
pub(in crate::review::operator) fn exact_details(value: &Value) -> Result<String, Error> {
    let mut filtered;
    let value = if value["operation"] == "set up agent integrations" {
        if value["prefix_files_changed"] == true
            && crate::review::admin::only_creates_codex_rules(&value["files"])
            && rows(&value["agents"]).all(|agent| agent["change"] == "unchanged")
            && value["binary_changed"] == false
            && value["private_definition_access"].is_null()
            && !integration(value).1
        {
            return Ok(super::policy::codex_prefixes(
                &serde_json::json!({"added":value["codex_prefixes"]}),
            ));
        }
        filtered = value.clone();
        if let Some(files) = filtered["files"].as_array_mut() {
            files.retain(|file| file["before"] != file["after"]);
        }
        &filtered
    } else {
        value
    };
    let detail = serde_json::to_string_pretty(value)
        .map_err(|_| Error::Invalid("review detail encoding"))?;
    Ok(detail
        .lines()
        .map(|line| label(&Value::String(line.into())))
        .collect::<Vec<_>>()
        .join("\n"))
}

fn reviewer_set(value: &Value) -> String {
    let reviewer = &value["reviewer"];
    let mut out = String::new();
    let target = if value["layer"] == "local" {
        ".shield/config.local.yml"
    } else {
        value["target_file"]
            .as_str()
            .unwrap_or("~/.shield/reviewer.yml")
    };
    let _ = writeln!(
        out,
        "Configure Shield pre-evaluation reviewer in {}.",
        label(&Value::String(target.into()))
    );
    let _ = writeln!(out, "Agent: {}", label(&reviewer["agent"]));
    if !reviewer["model"].is_null() {
        let _ = writeln!(out, "Model: {}", label(&reviewer["model"]));
    }
    if !reviewer["executable"].is_null() {
        let _ = writeln!(out, "Executable: {}", label(&reviewer["executable"]));
    } else if !value["resolved_executable"].is_null() {
        let _ = writeln!(
            out,
            "Resolved executable: {}",
            label(&value["resolved_executable"])
        );
    } else {
        let _ = writeln!(out, "Warning: executable not currently found on PATH.");
    }
    let _ = writeln!(out, "Timeout: {}s", label(&reviewer["timeout_seconds"]));
    if !value["previous"].is_null() {
        let _ = writeln!(
            out,
            "Replaces previous reviewer: {}.",
            label(&value["previous"]["agent"])
        );
    }
    out
}

fn reviewer_remove(value: &Value) -> String {
    let target = if value["layer"] == "local" {
        ".shield/config.local.yml"
    } else {
        value["target_file"]
            .as_str()
            .unwrap_or("~/.shield/reviewer.yml")
    };
    format!(
        "Remove Shield pre-evaluation reviewer ({}) from {}.\nRules using agent_review will fall back to Ask unless another scope configures a reviewer.\n",
        label(&value["previous"]["agent"]),
        label(&Value::String(target.into()))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prefix_setup(groups: &[(&str, usize)], length: usize) -> Value {
        let prefixes = groups
            .iter()
            .flat_map(|(owner, count)| {
                (0..*count).map(move |n| {
                    let stem = format!("{}-{n:03}", owner.rsplit('/').next().unwrap());
                    let token = format!("{stem}{}", "x".repeat(length.saturating_sub(stem.len())));
                    json!({"owner":owner,"rule":"codex_executable_prefixes","pattern":[[token]]})
                })
            })
            .collect::<Vec<_>>();
        json!({"operation":"set up agent integrations","project":"/acme",
            "prefix_files_changed":true,"codex_prefixes":prefixes})
    }

    #[test]
    fn prefix_reviews_setup_form_summarizes_large_sets() {
        let value = prefix_setup(&[("acme/baseline", 256)], 16);
        let form = review(&value, "/acme")
            .form()
            .expect("256-prefix form fits");
        assert!(form.contains("256 Codex command prefixes"));
        assert!(form.contains("outside Codex's sandbox"));
        assert!(form.len() < 512);
    }

    #[test]
    fn prefix_reviews_setup_form_keeps_both_packs_and_rule_trust() {
        let mut value = prefix_setup(&[("acme/baseline", 160), ("acme/java", 80)], 16);
        value["codex_prefixes"].as_array_mut().unwrap().push(json!({
            "owner":"acme/node","rule":"scripts","pattern":[["node"],["tools/acme.mjs"]],
            "trust_project_node_scripts":true}));
        let form = review(&value, "/acme").form().expect("two-pack form fits");
        assert!(form.contains("241 Codex command prefixes"));
        assert!(form.contains("acme/baseline (160)") && form.contains("acme/java (80)"));
        assert!(form.contains("trusts project Node code"));
        assert!(exact_details(&value).unwrap().contains("tools/acme.mjs"));
    }

    #[test]
    fn prefix_reviews_maximum_names_are_optional_without_native_file_dumps() {
        let mut value = prefix_setup(&[("acme/baseline", 256)], 128);
        value["binary_changed"] = json!(false);
        value["files"] = json!([
            {"path":".mcp.json","before":"private","after":"private"},
            {"path":".codex/rules/shield.rules","before":null,"after":"generated"}
        ]);
        let review = review(&value, "/acme");
        assert!(review.form().unwrap().len() < 512);
        assert!(!review.terminal().1);
        let details = exact_details(&value).unwrap();
        assert!(!details.contains("private") && !details.contains("generated"));
        for prefix in value["codex_prefixes"].as_array().unwrap() {
            assert!(details.contains(prefix["pattern"][0][0].as_str().unwrap()));
        }
    }

    #[test]
    fn missing_native_hooks_still_name_the_registered_agent() {
        let value = json!({"operation":"set up agent integrations",
            "agents":[{"agent":"claude","change":"unchanged","hooks":["PreToolUse"]}],
            "files":[{"path":".claude/settings.local.json","before":null,"after":"hooks"}]});
        let review = review(&value, "/acme");
        for summary in [review.form().unwrap(), review.terminal().0] {
            assert!(summary.contains("Claude") && summary.contains("PreToolUse"));
        }
    }

    #[test]
    fn administrative_review_groups_native_files_and_keeps_exact_contents_for_the_operator() {
        let private = "test-private-setting".repeat(3000);
        let value = json!({"operation":"set up agent integrations","project":"/acme",
            "agents":[{"agent":"codex","change":"added","hooks":["PreToolUse"]}],
            "files":[{"path":".codex/config.toml","before":private,"after":"new"}]
        });
        let review = review(&value, "/wrong");
        let form = review.form().unwrap();
        assert!(form.contains("/acme") && form.contains("Update 1 configuration file"));
        assert!(form.contains("PreToolUse") && !form.contains("test-private-setting"));
        assert!(exact_details(&value).unwrap().contains(&private));
    }

    #[test]
    fn administrative_review_refuses_to_shorten_material_changes_into_an_approval() {
        let value = json!({"operation":"set up agent integrations","connection_changes":[{
            "agent":"codex","id":"acme","change":"Add","after":{"env":{"TOKEN":"private-fixture"}}
        }]});
        let review = review(&value, "/acme");
        assert!(matches!(
            review.form(),
            Err(Error::Invalid(REVIEW_REQUIRES_DETAILS))
        ));
        let (summary, details) = review.terminal();
        assert!(details && !summary.contains("private-fixture"));
        assert!(exact_details(&value).unwrap().contains("private-fixture"));

        let large = json!({"operation":"registry versioned trust","root":{"version":2,"root":{"key_ids":["a".repeat(MAX_FORM)]}}});
        assert!(matches!(
            super::review(&large, "/acme").form(),
            Err(Error::Invalid(REVIEW_TOO_LARGE))
        ));
    }
}
