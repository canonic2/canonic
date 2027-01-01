//! Views of what Shield is doing: status and diagnostics, the compiled cache,
//! approval requests and decisions, and request history.
use super::{command_line, label, plural, time_ms};
use serde_json::Value;
use std::fmt::Write;

fn agent_name(agent: &Value) -> String {
    agent
        .as_str()
        .map_or_else(|| label(agent), |name| crate::agents::label(name).into())
}

/// Each connected integration, publisher first, with any repair or default
/// mode note.
fn integrations(coverage: &Value) -> Vec<String> {
    let publisher = coverage["host_integration"].as_object().map(|row| {
        let name = row
            .get("agent")
            .and_then(Value::as_str)
            .and_then(crate::review::integrations::host_definition::find)
            .map_or("Retired publisher", |host| host.label);
        if row.get("status").is_some_and(|s| s == "installed") {
            name.to_owned()
        } else {
            format!("{name} (needs repair)")
        }
    });
    let agents = coverage["installed_integrations"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            let mut name = agent_name(&row["agent"]);
            if row["status"] != "installed" {
                name.push_str(" (needs repair)");
            } else if row["default_mode"] == "allow-asks" {
                name.push_str(" (default mode allow-asks)");
            }
            name
        });
    let mcp_only = coverage["mcp_only_integrations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["owned"] == true)
        .map(|row| {
            let mut name = agent_name(&row["agent"]);
            if row["status"] == "degraded" {
                name.push_str(" (MCP only, needs repair)");
            } else {
                name.push_str(" (MCP only)");
            }
            name
        });
    publisher
        .into_iter()
        .chain(agents)
        .chain(mcp_only)
        .collect()
}

/// The selected configuration file, the defaults it hides and its contract.
fn configuration_lines(value: &Value, output: &mut String) {
    let configuration = &value["configuration"];
    let shadowed: Vec<_> = configuration["shadowed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if let Some(file) = configuration["file"]
        .as_str()
        .filter(|_| configuration["source"] != "root" || !shadowed.is_empty())
    {
        let _ = writeln!(
            output,
            "Configuration: {file}{}",
            if shadowed.is_empty() {
                String::new()
            } else {
                format!(" (not used: {})", shadowed.join(", "))
            }
        );
    }
}

/// Human inspection keeps the inventory and evidence in --json.
pub(super) fn status(value: &Value, doctor: bool) -> String {
    let mut output = if value["state"] == "configured" {
        if doctor
            && value["checks"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty())
        {
            "Shield is enabled, with configuration issues to review.\n".into()
        } else if doctor {
            "✓ No configuration issues found.\n".into()
        } else {
            let agents = integrations(&value["coverage"]);
            format!("✓ Enabled · {}\n", agents.join(", "))
        }
    } else {
        format!(
            "{}\n",
            value["summary"]
                .as_str()
                .unwrap_or("Shield configuration inspected.")
        )
    };
    if value["policy_files"]["error"].is_string() {
        let _ = writeln!(
            output,
            "Policy files: {}",
            label(&value["policy_files"]["error"])
        );
    }
    configuration_lines(value, &mut output);
    output.push_str(&incomplete_history(&value["history"]["integrity_warning"]));
    if value["pending_change"] == true {
        output.push_str(
            "A proposed policy change is waiting: review it with shield policy review.\n",
        );
    }
    if let Some(count) = value["pending_approvals"].as_u64().filter(|n| *n > 0) {
        let _ = writeln!(
            output,
            "{} waiting: review with shield request list.",
            plural(
                usize::try_from(count).unwrap_or(usize::MAX),
                "action request is",
                "action requests are"
            )
        );
    }
    let mode = &value["session_mode"];
    if let Some(name) = mode["session"].as_str().filter(|name| *name != "default") {
        if mode["active"] == false {
            let _ = writeln!(
                output,
                "This session's Shield mode: {name} (inactive: {}).",
                mode["reason"].as_str().unwrap_or("enforcement is disabled")
            );
        } else {
            let _ = writeln!(output, "This session's Shield mode: {name}.");
        }
    }
    for notice in value["settings_notices"].as_array().into_iter().flatten() {
        let _ = writeln!(output, "Notice: {}", label(notice));
    }
    if doctor {
        output.push_str(&diagnostics(value));
    } else {
        output.push_str(&advisories(&value["coverage"]));
        // Doctor compares even without a cached plan, so only status says this.
        if crate::review::integrations::uncompared(&value["coverage"]) {
            let _ = writeln!(output, "Note: {}", crate::review::integrations::UNCOMPARED);
        }
    }
    if let Some(guidance) = value["next_action"]
        .as_str()
        .filter(|text| !text.is_empty())
    {
        let _ = writeln!(output, "{guidance}");
    }
    let shield = &value["shield"];
    if let (Some(version), Some(build)) = (shield["version"].as_str(), shield["build"].as_str()) {
        let _ = writeln!(output, "Version: {version} (build {build})");
    }
    output
}

/// What a person can act on although nothing is broken.
fn advisories(coverage: &Value) -> String {
    let mut output = String::new();
    for advisory in coverage["advisories"].as_array().into_iter().flatten() {
        let _ = writeln!(output, "Note: {}", label(advisory));
    }
    for row in coverage["mcp_connections"].as_array().into_iter().flatten() {
        if row["configuration"] == crate::review::integrations::INSPECTION_RESTRICTED {
            let _ = writeln!(output, "Note: {}", label(&row["diagnostic"]));
            let _ = writeln!(output, "  {}", label(&row["configuration_next_action"]));
        }
    }
    output
}

fn diagnostics(value: &Value) -> String {
    let coverage = &value["coverage"];
    let mut output = String::new();
    for diagnostic in coverage["diagnostics"].as_array().into_iter().flatten() {
        let _ = writeln!(output, "Problem: {}", label(diagnostic));
    }
    // The diagnostic above is the same for every agent; the row names the file.
    for row in coverage["mcp_connections"].as_array().into_iter().flatten() {
        if row["configuration"] == "discovery unavailable" && row["diagnostic"].is_string() {
            let _ = writeln!(output, "Problem: {}", label(&row["diagnostic"]));
        }
    }
    output.push_str(&advisories(coverage));
    let storage = &value["state_storage"];
    if storage["detail"].is_string() && storage["writable"].is_null() {
        let _ = writeln!(output, "Note: {}", label(&storage["detail"]));
        let _ = writeln!(output, "  {}", label(&storage["repair"]));
    }
    for check in value["checks"].as_array().into_iter().flatten() {
        // The summary and next action already state these.
        if check["check"] == "policy" && value["policy_files"]["error"].is_string()
            || check["check"] == "state_storage"
        {
            continue;
        }
        let _ = writeln!(output, "Problem: {}", label(&check["detail"]));
        if let Some(repair) = check["repair"].as_str() {
            let _ = writeln!(output, "  {repair}");
        }
    }
    output
}

/// What a request asks to do: a command it would run or a file it would read.
fn action(request: &Value) -> String {
    let inner = if request["request"].is_object() {
        &request["request"]
    } else {
        request
    };
    let read = request["type"] == "read"
        || request["request_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("read-request"));
    if read {
        let paths: Vec<_> = inner["arguments"]
            .as_array()
            .into_iter()
            .flatten()
            .map(label)
            .collect();
        return format!("read {}", paths.join(" "));
    }
    if inner["executable"].is_string() {
        let mut text = format!("run {}", command_line(inner));
        if inner["cwd"].is_string() {
            let _ = write!(text, " in {}", label(&inner["cwd"]));
        }
        text
    } else if inner["path"].is_string() {
        format!("read {}", label(&inner["path"]))
    } else {
        "an action".into()
    }
}

/// `shield request list`.
pub(super) fn approvals(value: &Value) -> String {
    let rows = value["requests"].as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        return "No requests are waiting and no approvals are unused.\n".into();
    }
    let mut output = String::new();
    for row in &rows {
        // Only an approval has a lifetime; a pending request waits for an answer.
        let _ = write!(
            output,
            "{}  {} · {}",
            label(&row["request_id"]),
            action(row),
            label(&row["status"])
        );
        if row["status"] == "approved" {
            let _ = write!(output, " until {}", time_ms(&row["grant_expires_at_ms"]));
        }
        output.push('\n');
    }
    if rows.iter().any(|row| row["type"] == "hook") {
        output.push_str("Inspect one with shield request show <request>. Deny with shield request deny <request>.\n");
        output.push_str(
            "For hook requests, use request_approve in the agent session that made the request.\n",
        );
        if rows.iter().any(|row| row["type"] != "hook") {
            output.push_str(
                "For SDK reads and checked commands, use shield request approve <request>.\n",
            );
        }
    } else {
        output.push_str("Inspect one with shield request show <request>; decide with shield request approve or shield request deny.\n");
    }
    output
}

/// Who made a request and through which surface.
fn requester(provenance: &Value) -> String {
    let agent = if provenance["agent"].is_null() {
        "an unidentified agent".into()
    } else {
        agent_name(&provenance["agent"])
    };
    format!("{agent} via {}", label(&provenance["surface"]))
}

/// `shield request show`.
pub(super) fn request(value: &Value) -> String {
    let id = label(&value["request_id"]);
    if value["terminal"] == true {
        return format!(
            "Closed request {id}: {}.\nIts recorded outcome grants no permission.\n",
            label(&value["status"])
        );
    }
    // Only an approval has a lifetime; a pending request waits for an answer.
    let (status, until) = if value["status"] == "approved" {
        let until = format!(" · until {}", time_ms(&value["grant"]["expires_at_ms"]));
        ("approved and unused", until)
    } else {
        (value["status"].as_str().unwrap_or("unknown"), String::new())
    };
    let mut output = format!(
        "Request {id} to {}\n{} · from {}{until}\n",
        action(value),
        status,
        requester(&value["provenance"]),
    );
    let provenance = &value["provenance"];
    let _ = write!(
        output,
        "Requested {} in {}",
        time_ms(&value["created_at_ms"]),
        label(&provenance["cwd"])
    );
    if provenance["session_id"].is_string() {
        let _ = write!(output, ", session {}", label(&provenance["session_id"]));
    }
    output.push('\n');
    let policy = &value["policy"];
    if policy["decision"].as_str().is_some_and(|d| !d.is_empty()) {
        let _ = write!(output, "Policy: {}", label(&policy["decision"]));
        if policy["reason"].as_str().is_some_and(|r| !r.is_empty()) {
            let _ = write!(output, " ({})", label(&policy["reason"]));
        }
        output.push('\n');
        for rule in policy["rules"].as_array().into_iter().flatten() {
            let _ = writeln!(
                output,
                "Rule {}: {}",
                label(&rule["rule_id"]),
                label(&rule["reason"])
            );
        }
    }
    if value["status"] == "pending" && value["type"] == "hook" {
        let _ = writeln!(
            output,
            "Use request_approve with request_id {id} in the agent session that made the request, or deny it with shield request deny {id}."
        );
    } else if value["status"] == "pending" {
        let _ = writeln!(
            output,
            "Approve it with shield request approve {id}, or deny it with shield request deny {id}."
        );
    }
    output
}

/// The review before approving or denying a request.
pub(super) fn review(value: &Value) -> Option<String> {
    let approving = match value["operation"].as_str()? {
        "approve once" => true,
        "deny/revoke" => false,
        _ => return None,
    };
    let request = &value["request"];
    Some(if approving {
        format!(
            "Approve once: {}\n  Requested by {}. One use within five minutes, for exactly this request.\n",
            action(request),
            requester(&request["provenance"])
        )
    } else {
        format!(
            "Deny: {}\n  Requested by {}. A pending request is denied; an unused approval is revoked.\n",
            action(request),
            requester(&request["provenance"])
        )
    })
}

/// The receipt of an approval decision.
pub(super) fn decided(value: &Value) -> String {
    if value["terminal"] == true {
        return request(value);
    }
    let id = label(&value["request_id"]);
    match value["status"].as_str() {
        Some("approved") => format!(
            "Approved {id} once; it can run until {}.\n",
            time_ms(&value["expires_at_ms"])
        ),
        Some("revoked") => format!("Revoked the unused approval for {id}.\n"),
        Some("denied") => format!("Denied {id}.\n"),
        _ => super::fallback(value),
    }
}

/// The shell source an agent submitted, kept even when the decision record was
/// cut short for size.
fn shell_source(entry: &Value) -> Option<&str> {
    let command = &entry["command"];
    (command["kind"] == "shell")
        .then(|| command["source"].as_str())
        .flatten()
}

/// What a history entry ran or asked to run, on one line: a multiline shell
/// command shows its first line.
fn request_summary(entry: &Value) -> String {
    let operation = &entry["command"];
    if let Some(source) = shell_source(entry) {
        let mut lines = source.trim().lines();
        let mut text = label(&Value::from(lines.next().unwrap_or_default()));
        if lines.next().is_some() {
            text.push_str(" …");
        }
        text
    } else if operation["kind"] == "file" && operation["path"].is_string() {
        let mut text = format!(
            "{} {}",
            label(&operation["action"]),
            label(&operation["path"])
        );
        if operation["recursive"] == true {
            text.push_str(" (recursive)");
        }
        text
    } else if operation["kind"] == "web" {
        match (operation["action"].as_str(), operation["url"].as_str()) {
            (Some("fetch"), Some(_)) => format!("fetch {}", label(&operation["url"])),
            _ => format!("web search {}", label(&operation["query"])),
        }
    } else if operation["kind"] == "unsupported" && operation["name"].is_string() {
        format!("{} (unsupported tool request)", label(&operation["name"]))
    } else if operation["request"].is_object() {
        command_line(&operation["request"])
    } else if operation.is_string() {
        label(operation)
    } else if entry["request"].is_object() {
        command_line(&entry["request"])
    } else {
        label(&operation["kind"])
    }
}

/// The policy decision, followed by the operator's when there was one.
fn decision(entry: &Value) -> String {
    // List rows carry the decision itself; shown entries keep the evaluation.
    let evaluation = &entry["evaluation"];
    let mut text = label(if entry["decision"].is_string() {
        &entry["decision"]
    } else if evaluation["decision"].is_null() {
        &evaluation["evaluation"]["decision"]
    } else {
        &evaluation["decision"]
    });
    if entry["disposition"] == "blocked" {
        text.push_str(if entry["code"] == "request-rewrite" {
            " → refused (rewrite required)"
        } else {
            " → refused"
        });
    } else if entry["approved"] == true {
        text.push_str(" → approved");
    } else if entry["denied"] == true && text != "deny" {
        text.push_str(" → denied");
    }
    text
}

/// What recorded history is known to have lost, or nothing when it is healthy.
fn incomplete_history(warning: &Value) -> String {
    if warning.is_null() {
        return String::new();
    }
    let mut output = format!(
        "Request history is incomplete. {}",
        label(&warning["message"])
    );
    if warning["affected"]["from"].is_string() {
        let _ = write!(
            output,
            " First recorded failure: {}.",
            label(&warning["affected"]["from"])
        );
    }
    output.push('\n');
    output
}

/// `shield history list`.
pub(super) fn history(value: &Value) -> String {
    let rows = value["entries"].as_array().cloned().unwrap_or_default();
    let mut output = incomplete_history(&value["integrity_warning"]);
    if rows.is_empty() {
        output.push_str("No matching request history.\n");
        return output;
    }
    for row in &rows {
        let _ = writeln!(
            output,
            "{}  {}  {}  {}",
            label(&row["entry_id"]),
            label(&row["requested_at"]),
            decision(row),
            request_summary(row)
        );
    }
    output.push_str("Show one with shield history show <entry>.\n");
    output
}

/// `shield history show`.
pub(super) fn entry(value: &Value) -> String {
    let provenance = &value["provenance"];
    let mut output = format!(
        "{} · {}\nRequested {} by {} in {}\n",
        request_summary(value),
        decision(value),
        label(&value["requested_at"]),
        requester(provenance),
        label(&provenance["cwd"])
    );
    if let Some(source) = shell_source(value).filter(|s| s.trim().contains('\n')) {
        output.push_str("Command:\n");
        for line in source.trim().lines() {
            let _ = writeln!(output, "  {}", label(&Value::from(line)));
        }
    }
    let explanation = crate::review::history::explanation(&value["evaluation"]);
    if let Some(rule) = crate::review::history::deciding_rule(explanation) {
        let _ = writeln!(
            output,
            "Rule {}: {}",
            label(&rule["rule_id"]),
            label(&rule["reason"])
        );
    }
    if let Some(detail) = crate::agent_message::guidance_detail(explanation) {
        let _ = writeln!(output, "Reason: {}", label(&Value::String(detail)));
    }
    if let Some(message) = value["refusal"]
        .get("message")
        .filter(|message| message.is_string())
    {
        let _ = writeln!(
            output,
            "Refusal ({}): {}",
            label(&value["code"]),
            label(message)
        );
    }
    if let Some(mode) = value["mode"].as_str().filter(|mode| *mode != "default") {
        let _ = writeln!(output, "Mode: {mode}");
    }
    let outcome = &value["outcome"];
    if outcome == "unobserved" {
        output.push_str(if value["disposition"] == "blocked" {
            "Outcome: did not run; Shield refused it\n"
        } else {
            "Outcome: not observed\n"
        });
    } else if outcome.is_object() {
        // Only a process Shield launched has a result beyond a reported
        // failure; earlier host records say `completed` or `unknown` for that.
        let status = if outcome["evidence"] != "owned-child"
            && !matches!(outcome["status"].as_str(), Some("failed" | "cancelled"))
        {
            "ran; the agent did not report its result".into()
        } else {
            label(&outcome["status"])
        };
        let _ = write!(output, "Outcome: {status}");
        if !outcome["exit_code"].is_null() {
            let _ = write!(output, ", exit {}", label(&outcome["exit_code"]));
        }
        if !outcome["signal"].is_null() {
            let _ = write!(output, ", signal {}", label(&outcome["signal"]));
        }
        output.push('\n');
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_leads_with_protection_and_names_missing_agents() {
        let mut report = json!({"project_root":"/srv/acme","enforcement":"enabled","integration_state":"not-installed",
            "policy_files":{"digest":"0123456789abcdef"},"history":{"enabled":true,"limit":5000}});
        crate::review::project::describe(&mut report, false);
        let text = status(&report, false);
        assert_eq!(
            text,
            format!(
                "No Shield agent integration is configured.\nUse Shield setup to connect an agent.\nVersion: {} (build {})\n",
                env!("CARGO_PKG_VERSION"),
                env!("SHIELD_BUILD")
            )
        );
    }

    #[test]
    fn doctor_distinguishes_integration_repair_from_project_file_review() {
        let mut value = json!({"project_root":"/srv/acme","repair_needed":true,
            "repair_route":"shield mcp setup --agent hub","enforcement":"enabled","integration_state":"degraded",
            "coverage":{"repair_needed":true,"installed_integrations":[]}});
        crate::review::project::describe(&mut value, true);
        let text = status(&value, true);
        assert!(text.contains("Shield agent configuration needs attention."));
        assert_eq!(
            value["next"]["argv"],
            json!(["--project", "/srv/acme", "mcp", "setup", "--agent", "hub"])
        );
        value["policy_files"] = json!({"error":"Git conflict","code":"conflict"});
        crate::review::project::describe(&mut value, true);
        assert!(status(&value, true).contains("Git conflict"));
        assert!(value["next"].is_null());
    }

    #[test]
    fn status_and_doctor_say_what_waits_and_what_was_not_compared() {
        use crate::review::integrations::{UNCOMPARED, prefix_rules::UNPUBLISHED};
        let mut value = json!({"state":"configured","checks":[],"coverage":{
            "installed_integrations":[],"registered_integrations":[{"agent":"codex"}],
            "policy_inspection":{"availability":"current"}}});
        for doctor in [false, true] {
            assert!(!status(&value, doctor).contains("Note:"));
        }
        value["coverage"]["advisories"] = json!([UNPUBLISHED]);
        for doctor in [false, true] {
            assert!(status(&value, doctor).contains(&format!("Note: {UNPUBLISHED}\n")));
        }
        value["coverage"]["mcp_connections"] = json!([{"agent":"agy","mode":"automatic",
            "configuration":crate::review::integrations::INSPECTION_RESTRICTED,
            "diagnostic":"Acme file was not read.","configuration_next_action":"Use a terminal."}]);
        for doctor in [false, true] {
            assert!(
                status(&value, doctor)
                    .contains("Note: Acme file was not read.\n  Use a terminal.\n")
            );
        }
        // A write a sandbox refused is a limit of doctor, not an issue.
        value["state_storage"] =
            json!({"writable":null,"detail":"Acme state was not checked.","repair":"Use a shell."});
        let text = status(&value, true);
        assert!(text.starts_with("✓ No configuration issues found."));
        assert!(
            text.contains("Note: Acme state was not checked.\n  Use a shell.\n"),
            "{text}"
        );
        value["coverage"]["mcp_connections"] = json!([{"agent":"agy","mode":"automatic",
            "configuration":"discovery unavailable","diagnostic":"Acme file is unreadable."}]);
        assert!(status(&value, true).contains("Problem: Acme file is unreadable.\n"));
        value["coverage"]["policy_inspection"]["availability"] = json!("unchecked");
        assert!(status(&value, false).contains(&format!("Note: {UNCOMPARED}\n")));
        // Doctor must not send a person back to doctor.
        assert!(!status(&value, true).contains(UNCOMPARED));
        // Nothing registered means there was nothing to compare.
        value["coverage"]["registered_integrations"] = json!([]);
        assert!(!status(&value, false).contains(UNCOMPARED));
        value["coverage"]["host_integration"] = json!({"agent":"hub"});
        assert!(status(&value, false).contains(UNCOMPARED));

        assert!(status(&value, true).starts_with("✓ No configuration issues found."));
        value["checks"] = json!([{"check":"ignored_node_trust","detail":"Acme detail."}]);
        let text = status(&value, true);
        assert!(!text.contains('✓'), "{text}");
        assert!(text.contains("Problem: Acme detail."), "{text}");
    }

    #[test]
    fn status_points_pending_action_requests_to_approvals() {
        let mut value =
            json!({"project_root":"/srv/acme","coverage":{"installed_integrations":[]}});
        for (count, line) in [
            (
                1,
                "1 action request is waiting: review with shield request list.\n",
            ),
            (
                2,
                "2 action requests are waiting: review with shield request list.\n",
            ),
        ] {
            value["pending_approvals"] = json!(count);
            assert!(status(&value, false).contains(line), "{count}");
        }
        value["pending_approvals"] = json!(0);
        assert!(!status(&value, false).contains("shield request list"));
    }

    #[test]
    fn status_names_a_non_default_session_mode_and_settings_notices() {
        let mut value = json!({"project_root":"/srv/acme","coverage":{"installed_integrations":[]},
                "session_mode":{"session":"default"}});
        assert!(!status(&value, false).contains("Shield mode"));
        assert!(!status(&value, true).contains("This session's Shield mode"));
        value["session_mode"]["session"] = json!("deny-asks");
        value["settings_notices"] = json!(["ask_fallback.claude is ignored."]);
        let text = status(&value, false);
        assert!(
            text.contains("This session's Shield mode: deny-asks."),
            "{text}"
        );
        assert!(
            text.contains("Notice: ask_fallback.claude is ignored."),
            "{text}"
        );
        value["session_mode"]["active"] = json!(false);
        value["session_mode"]["reason"] = json!("Shield enforcement is disabled");
        let text = status(&value, false);
        assert!(
            text.contains(
                "This session's Shield mode: deny-asks (inactive: Shield enforcement is disabled)."
            ),
            "{text}"
        );
    }

    #[test]
    fn pending_hook_requests_direct_approval_to_the_agent_session() {
        let hook = json!({"type":"hook","request_id":"hook-1","status":"pending"});
        let list = approvals(&json!({"requests":[hook]}));
        for message in [list, request(&hook)] {
            assert!(message.contains("request_approve"), "{message}");
            assert!(message.contains("shield request deny"), "{message}");
            assert!(!message.contains("shield request approve"), "{message}");
        }
        let run = json!({"type":"execution","request_id":"run-1","status":"pending"});
        let mixed = approvals(&json!({"requests":[hook,run]}));
        assert!(mixed.contains("request_approve"));
        assert!(mixed.contains("shield request approve"));
    }

    #[test]
    fn requests_and_history_describe_the_command_and_decision() {
        let request = json!({"request_id":"run-1","status":"pending","created_at_ms":0,
            "provenance":{"agent":"codex","surface":"hook","cwd":"/srv/acme","session_id":"acme-session"},
            "policy":{"decision":"ask","reason":"matched-rule","rules":[
                {"source":"project","rule_id":"acme-echo","reason":"Review Acme echoes."}]},
            "request":{"executable":"/bin/echo","arguments":["Acme"],"cwd":"/srv/acme"}});
        assert_eq!(
            self::request(&request),
            "Request run-1 to run /bin/echo Acme in /srv/acme\npending · from Codex via hook\n\
             Requested 1970-01-01T00:00:00Z in /srv/acme, session acme-session\nPolicy: ask (matched-rule)\n\
             Rule acme-echo: Review Acme echoes.\nApprove it with shield request approve run-1, or deny it with shield request deny run-1.\n"
        );
        let entry = json!({"entry_id":"run-1","requested_at":"2026-01-01T00:00:00Z","approved":true,
            "evaluation":{"decision":"ask"},"command":{"request":{"executable":"/bin/echo","arguments":["Acme"]}}});
        assert_eq!(
            history(&json!({"entries":[entry]})),
            "run-1  2026-01-01T00:00:00Z  ask → approved  /bin/echo Acme\nShow one with shield history show <entry>.\n"
        );
    }

    #[test]
    fn shell_history_shows_submitted_source_and_unreported_exit() {
        // A decision record cut short for size keeps no request, only the source.
        let mut row = json!({"entry_id":"request-acme","requested_at":"2026-01-01T00:00:00Z",
            "evaluation":{"decision":"ask"},"request":null,"provenance":{"agent":"claude","surface":"hook"},
            "command":{"kind":"shell","dialect":"bash","source":"mkdir -p src\ncat > src/app.js <<'EOF'\nacme\nEOF\n"},
            "outcome":{"status":"unknown","exit_code":null}});
        assert_eq!(
            history(&json!({"entries":[row]})),
            "request-acme  2026-01-01T00:00:00Z  ask  mkdir -p src …\nShow one with shield history show <entry>.\n"
        );
        let shown = entry(&row);
        assert!(shown.starts_with("mkdir -p src … · ask\n"));
        assert!(
            shown.contains("Command:\n  mkdir -p src\n  cat > src/app.js <<'EOF'\n  acme\n  EOF\n")
        );
        assert!(shown.ends_with("Outcome: ran; the agent did not report its result\n"));
        // Current host records carry a status only for a reported failure.
        for outcome in [
            json!({"evidence":"host-reported"}),
            json!({"status":"completed","exit_code":null,"evidence":"host-reported"}),
        ] {
            row["outcome"] = outcome;
            assert!(entry(&row).ends_with("Outcome: ran; the agent did not report its result\n"));
        }
        row["outcome"] = json!({"status":"cancelled","evidence":"host-reported"});
        assert!(entry(&row).ends_with("Outcome: cancelled\n"));
        row["command"]["source"] = json!("git status --short");
        row["outcome"] = json!({"status":"failed","exit_code":1});
        let shown = entry(&row);
        assert!(shown.starts_with("git status --short · ask\n"));
        assert!(!shown.contains("Command:"));
        assert!(shown.ends_with("Outcome: failed, exit 1\n"));
        row["disposition"] = json!("blocked");
        row["evaluation"]["decision"] = json!("deny");
        row["outcome"] = json!("unobserved");
        assert!(entry(&row).ends_with("Outcome: did not run; Shield refused it\n"));
        row["disposition"] = json!("approval_required");
        assert!(entry(&row).ends_with("Outcome: not observed\n"));
    }

    #[test]
    fn hook_history_names_the_rule_that_decided() {
        let row = json!({"entry_id":"request-acme","requested_at":"2026-01-01T00:00:00Z",
            "disposition":"blocked","code":"policy-deny","outcome":"unobserved",
            "evaluation":{"decision":"deny","explanation":{"decision":"deny","guidance":[],"requirement_checks":[],
                "matches":[{"rule_id":"acme-read","decision":"allow","applied":true,"reason":"Reads are routine."},
                    {"rule_id":"acme-config","decision":"deny","applied":true,"reason":"Configuration changes need the user."}]}},
            "command":{"kind":"shell","source":"cat acme.txt && acme config set x"}});
        let shown = entry(&row);
        assert!(
            shown.contains("\nRule acme-config: Configuration changes need the user.\n"),
            "{shown}"
        );
        assert!(!shown.contains("Reason:"), "{shown}");
    }

    fn chain_history_fixture() -> (assert_fs::TempDir, crate::review::Context, Value) {
        use crate::{configuration, policy::resolution::normalized, review};
        use std::collections::BTreeMap;

        let rules = json!({"schema_version":1,"kind":"custom",
            "capabilities":["structured-rules-v1","argument-rules-v1"],"rules":[{
                "id":"acme-scripts","decision":"ask","reason":"Review Acme scripts.",
                "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}}]});
        let bundle = configuration::Bundle::capture(
            r#"{"schema_version":1,"packs":[],"rules":"rules.yml"}"#,
            &[],
            Some(&rules.to_string()),
        )
        .unwrap();
        let candidates = BTreeMap::from([("project".into(), json!(bundle))]);
        let evaluator =
            configuration::Evaluator::new(review::snapshots(&candidates).unwrap()).unwrap();
        let root = assert_fs::TempDir::new().unwrap();
        review::initialize(root.path(), candidates).unwrap();
        let mut context = review::open(root.path()).unwrap();
        context.surface = "hook".into();
        context.source = "host".into();
        context.agent = Some("codex".into());
        context.session_id = Some("acme-chain".into());
        context.host_event_name = Some("PreToolUse".into());
        let input = normalized::Input::Shell {
            source: CHAIN.into(),
            dialect: "bash".into(),
            dialect_version: None,
            original_input: json!({}),
        };
        let evaluation = evaluator
            .evaluate_normalized(
                &input,
                &normalized::Context {
                    cwd: context.project_root.clone(),
                    environment: None,
                    working_files: None,
                },
                &context.project_root,
                None,
                "2026-01-01T00:00:00Z",
                &|| Ok(()),
            )
            .unwrap();
        (root, context, evaluation)
    }

    const CHAIN: &str = "acme one && acme two && acme three && acme four && acme five";

    #[test]
    fn recorded_shell_chains_keep_suggestions_and_rule_names_after_compaction() {
        use crate::review;

        let (_root, context, evaluation) = chain_history_fixture();
        // Exercise analysis-only reduction and the smaller evaluation format.
        for compact in [false, true] {
            review::history_settings(&context, None, None, true, &|| Ok(())).unwrap();
            let mut evaluation = evaluation.clone();
            evaluation["analysis_coverage"]["padding"] = json!("x".repeat(9000));
            if compact {
                evaluation["explanation"]["padding"] = json!("x".repeat(9000));
            }
            let receipt = review::observations::decision(
                &context,
                json!({"decision":"ask","operation":{"kind":"shell","source":CHAIN},
                    "evaluation":evaluation,"disposition":"approval_required"}),
            )
            .unwrap();
            let suggestions = review::mcp::call(
                &context,
                &review::mcp::Connection::new("acme-chain".into()),
                "suggestion_list",
                &json!({"session_id":"acme-chain"}),
                &|| Ok(()),
            );
            let rows = suggestions["data"]["requests"].as_array().unwrap();
            assert_eq!(rows.len(), 5, "{suggestions}");
            for argument in ["one", "two", "three", "four", "five"] {
                let row = rows
                    .iter()
                    .find(|row| row["command"] == format!("acme {argument}"))
                    .unwrap();
                assert_eq!(row["request"]["arguments"], json!([argument]));
            }
            let row = review::history::page(
                &context,
                "history_show",
                &json!({"entry_id":receipt["request_id"]}),
            )
            .unwrap();
            assert_eq!(row["truncated"], true);
            if compact {
                assert!(row["evaluation"].get("explanation").is_none());
            }
            let shown = entry(&row);
            assert!(
                shown.contains("Rule acme-scripts: Review Acme scripts.\n"),
                "{shown}"
            );
        }
    }

    #[test]
    fn incomplete_history_says_what_is_missing_even_without_matches() {
        let warning = |from: Value| {
            json!({"reason":"records_not_saved","message":"Some decisions or outcomes were not saved.",
                "affected":{"from":from,"to":null,"records":"unknown"}})
        };
        assert_eq!(
            history(&json!({"entries":[],"integrity_warning":warning(Value::Null)})),
            "Request history is incomplete. Some decisions or outcomes were not saved.\nNo matching request history.\n"
        );
        let status = status(
            &json!({"state":"configured","history":{"integrity":"incomplete",
                "integrity_warning":warning(json!("2026-01-01T00:00:00Z"))}}),
            true,
        );
        assert!(
            status.contains("were not saved. First recorded failure: 2026-01-01T00:00:00Z.\n"),
            "{status}"
        );
        assert_eq!(
            history(&json!({"entries":[]})),
            "No matching request history.\n"
        );
    }

    #[test]
    fn file_history_names_the_action_and_path() {
        let row = json!({"entry_id":"request-acme","requested_at":"2026-01-01T00:00:00Z",
            "evaluation":{"decision":"allow"},
            "command":{"kind":"file","action":"write","path":"/srv/acme/app.js","recursive":false},
            "request":{"executable":"shield:file-write","arguments":["/srv/acme/app.js"]}});
        assert_eq!(
            history(&json!({"entries":[row]})),
            "request-acme  2026-01-01T00:00:00Z  allow  write /srv/acme/app.js\nShow one with shield history show <entry>.\n"
        );
        for (operation, shown) in [
            (
                json!({"kind":"web","action":"fetch","url":"https://docs.example.com/","query":null}),
                "fetch https://docs.example.com/",
            ),
            (
                json!({"kind":"web","action":"search","url":null,"query":"acme"}),
                "web search acme",
            ),
            (
                json!({"kind":"unsupported","name":"webrun"}),
                "webrun (unsupported tool request)",
            ),
        ] {
            assert_eq!(self::request_summary(&json!({"command":operation})), shown);
        }
    }

    #[test]
    fn history_distinguishes_rewrite_blocks_from_approval_requests() {
        let mut row = json!({"entry_id":"request-acme","requested_at":"2026-01-01T00:00:00Z",
            "evaluation":{"decision":"ask","explanation":{"guidance":[{
                "message":"The loop cannot be resolved before it runs.",
                "alternatives":["Use literal arguments and separate simple commands."]}]}},
            "disposition":"blocked","code":"request-rewrite",
            "command":"for i in $(seq 1 20); do acme; done"});
        let list = history(&json!({"entries":[row]}));
        assert!(list.contains("ask → refused (rewrite required)"));
        let shown = entry(&row);
        assert!(shown.contains("ask → refused (rewrite required)"));
        assert!(shown.contains("The loop cannot be resolved before it runs."));
        assert!(shown.contains("Use literal arguments and separate simple commands."));
        row["disposition"] = json!("approval_required");
        row["code"] = json!("approval-required");
        assert_eq!(decision(&row), "ask");
        row["disposition"] = json!("blocked");
        row["code"] = json!("approval-unavailable");
        assert_eq!(decision(&row), "ask → refused");
    }
}
