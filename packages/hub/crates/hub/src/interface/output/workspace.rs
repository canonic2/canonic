//! Presentation of workspace and process observations.
use super::home;
use canonic_tui_kit::{output::Role, theme::Presentation};
use serde_json::Value;
use std::{collections::BTreeMap, fmt::Write as _};

/// Color and symbol choices for one invocation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Style {
    pub(super) profile: Option<Presentation>,
    pub(super) unicode: bool,
}

impl Style {
    pub(super) fn paint(self, role: Role, text: &str) -> String {
        self.profile
            .map_or_else(|| text.to_owned(), |profile| role.paint(profile, text))
    }

    pub(super) fn ok(self) -> &'static str {
        if self.unicode { "✓" } else { "ok" }
    }
    pub(super) fn fail(self) -> &'static str {
        if self.unicode { "✕" } else { "x" }
    }
    pub(super) fn arrow(self) -> &'static str {
        if self.unicode { "→" } else { "->" }
    }
    pub(super) fn dot(self) -> &'static str {
        if self.unicode { "·" } else { "|" }
    }
    pub(super) fn rule(self, width: usize) -> String {
        (if self.unicode { "─" } else { "-" }).repeat(width)
    }

    /// A state word in its color role.
    pub(super) fn state(self, state: &str) -> String {
        let role = match state {
            "running" | "ready" | "completed" | "succeeded" | "verified" => Role::Success,
            "failed" | "exited" | "missing_or_replaced" => Role::Error,
            "degraded" | "unhealthy" | "recovery_required" | "stopping" | "cancelled" => {
                Role::Warning
            }
            _ => Role::Muted,
        };
        self.paint(role, &state.replace('_', " "))
    }
}

pub(super) fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// One labeled detail line: two-space indent and a nine-cell label column.
pub(super) fn detail(out: &mut String, label: &str, value: &str) {
    let _ = writeln!(out, "  {label:<8} {value}");
}

/// The address of the workspace in a result, falling back to its name or ID.
pub(super) fn address(workspace: &Value) -> String {
    [&workspace["address"], &workspace["name"], &workspace["id"]]
        .into_iter()
        .find_map(Value::as_str)
        .unwrap_or("workspace")
        .to_owned()
}

pub(super) fn list(data: &Value, include_removed: bool, style: Style) -> String {
    let workspaces = data["workspaces"].as_array().cloned().unwrap_or_default();
    let tombstones = if include_removed {
        data["tombstones"].as_array().cloned().unwrap_or_default()
    } else {
        Vec::new()
    };
    if workspaces.is_empty() && tombstones.is_empty() {
        return format!(
            "No workspaces.\n{} create one with {}",
            style.arrow(),
            style.paint(Role::Accent, "hub workspace create NAME")
        );
    }
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for workspace in &workspaces {
        *counts
            .entry(listed_state(workspace).to_owned())
            .or_default() += 1;
    }
    let summary = counts
        .iter()
        .map(|(state, n)| format!("{n} {}", state.replace('_', " ")))
        .collect::<Vec<_>>()
        .join(&format!(" {} ", style.dot()));
    let summary = if summary.is_empty() {
        "0 registered".to_owned()
    } else {
        format!("runtime: {summary}")
    };
    let mut out = format!(
        "Workspaces    {}\n{}\n",
        style.paint(Role::Muted, &summary),
        style.rule(60)
    );
    out.push_str(&workspace_table(&workspaces, style));
    if !tombstones.is_empty() {
        out.push_str(&removed_list(&tombstones, style));
    }
    out.trim_end().to_owned()
}

/// The runtime state, or `removing` while a removal runs.
fn listed_state(workspace: &Value) -> &str {
    if workspace["removing"]["step"].is_string() {
        return "removing";
    }
    text(&workspace["state"])
}

/// Recorded work progress stays visible independently of runtime activity.
fn workspace_table(workspaces: &[Value], style: Style) -> String {
    let width = workspaces
        .iter()
        .map(|s| address(s).chars().count())
        .max()
        .unwrap_or(0)
        .max("WORKSPACE".len())
        + 3;
    let states = workspaces
        .iter()
        .map(|s| listed_state(s).chars().count())
        .max()
        .unwrap_or(0)
        .max("RUNTIME".len())
        + 3;
    let progress = |workspace: &Value| match (
        workspace["work"]["done"].as_u64(),
        workspace["work"]["total"].as_u64(),
    ) {
        (Some(_), Some(0)) => "no steps".to_owned(),
        (Some(done), Some(total)) => format!("{done}/{total}"),
        _ => "unknown".to_owned(),
    };
    let progress_width = workspaces
        .iter()
        .map(|w| progress(w).len())
        .max()
        .unwrap_or(0)
        .max("PROGRESS".len())
        + 3;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "  {}",
        style.paint(
            Role::Muted,
            &format!(
                "{:<width$}{:<progress_width$}{:<states$}CHECKOUT",
                "WORKSPACE", "PROGRESS", "RUNTIME"
            )
        )
    );
    for workspace in workspaces {
        let name = address(workspace);
        let state = listed_state(workspace);
        let padding = width.saturating_sub(name.chars().count());
        let _ = writeln!(
            out,
            "  {}{}{:<progress_width$}{}{}{}",
            style.paint(Role::Accent, &name),
            " ".repeat(padding),
            progress(workspace),
            style.state(state),
            " ".repeat(states.saturating_sub(state.chars().count())),
            home(text(&workspace["checkout"]["path"]))
        );
    }
    out
}

fn removed_list(tombstones: &[Value], style: Style) -> String {
    let width = tombstones
        .iter()
        .map(|workspace| address(workspace).chars().count())
        .max()
        .unwrap_or(0)
        .max("WORKSPACE".len())
        + 3;
    let ids = tombstones
        .iter()
        .map(|workspace| text(&workspace["id"]).len())
        .max()
        .unwrap_or(0)
        .max(2)
        + 3;
    let mut out = format!(
        "\nRemoved workspaces    {}\n{}\n",
        tombstones.len(),
        style.rule(60)
    );
    let _ = writeln!(
        out,
        "  {}",
        style.paint(
            Role::Muted,
            &format!("{:<width$}{:<ids$}CHECKOUT", "WORKSPACE", "ID")
        )
    );
    for tombstone in tombstones {
        let name = address(tombstone);
        let _ = writeln!(
            out,
            "  {}",
            style.paint(
                Role::Muted,
                &format!(
                    "{name}{}{:<ids$}{}",
                    " ".repeat(width.saturating_sub(name.chars().count())),
                    text(&tombstone["id"]),
                    text(&tombstone["removal"]["checkout"])
                )
            )
        );
    }
    out.push_str("  Delete what a removed workspace kept: hub workspace remove -w ID\n");
    out
}

/// Each service's state, ports and live browser URL.
pub(super) fn endpoints(out: &mut String, workspace: &Value, style: Style) {
    let runtime = &workspace["runtime"];
    let ports = runtime["ports"].as_object().cloned().unwrap_or_default();
    let urls = workspace["urls"].as_object().cloned().unwrap_or_default();
    for (name, service) in runtime["services"].as_object().into_iter().flatten() {
        let mut line = format!("{name:<8} {}", style.state(text(&service["phase"])));
        if service["report"]["sandbox"] == "write_guard" {
            line.push_str("  write guard");
        }
        for (port, lease) in &ports {
            if lease["service"] == name.as_str() {
                let _ = write!(line, "  {port} 127.0.0.1:{}", lease["port"]);
            }
        }
        if let Some(url) = urls.get(name).and_then(Value::as_str) {
            let _ = write!(
                line,
                "  {} {}",
                style.arrow(),
                style.paint(Role::Accent, url)
            );
        }
        let _ = writeln!(out, "    {line}");
    }
}

/// `hub workspace show`.
pub(super) fn workspace_show(data: &Value, style: Style) -> String {
    let state = text(&data["state"]);
    let mut out = format!(
        "{}  {}{}\n",
        style.paint(Role::Heading, &address(data)),
        if state == "removed" { "" } else { "runtime: " },
        style.state(state)
    );
    closure_status(&mut out, &data["closure"]);
    if data["work"].is_object() {
        let work = &data["work"];
        detail(
            &mut out,
            "work",
            &format!(
                "{} / {} steps done · {} pending checks · {} notes",
                work["done"], work["total"], work["pending_checks"], work["notes"]
            ),
        );
    }
    repositories(&mut out, data);
    if state == "removed" {
        detail(
            &mut out,
            "checkout",
            &format!(
                "{} ({})",
                home(text(&data["checkout"])),
                text(&data["removal"]["checkout"])
            ),
        );
        detail(&mut out, "data", &home(text(&data["data_path"])));
        detail(&mut out, "id", text(&data["id"]));
        return out.trim_end().to_owned();
    }
    let mut checkout = home(text(&data["checkout"]["path"]));
    if let Some(branch) = data["git_receipt"]["branch"].as_str() {
        let _ = write!(checkout, "  {} branch {branch}", style.dot());
    }
    let _ = write!(
        checkout,
        "  {}",
        style.state(text(&data["checkout_observation"]))
    );
    detail(&mut out, "checkout", &checkout);
    creation_base_details(&mut out, data);
    detail(&mut out, "data", &home(text(&data["data_path"])));
    if let Some(failure) = data.get("failure").filter(|f| f.is_object()) {
        let reason = failure["message"]
            .as_str()
            .unwrap_or_else(|| text(&failure["code"]));
        detail(&mut out, "failure", &style.paint(Role::Error, reason));
    }
    if let Some(command) = data["retry_command"].as_str() {
        detail(&mut out, "retry", command);
    }
    if let Some(runtime) = data.get("runtime").filter(|r| r.is_object()) {
        detail(
            &mut out,
            "services",
            &style.paint(
                Role::Muted,
                &data["generation_id"]
                    .as_str()
                    .map_or_else(|| "owned instances".into(), |id| format!("generation {id}")),
            ),
        );
        endpoints(&mut out, data, style);
        if let Some(failure) = runtime["failure"].as_str() {
            detail(&mut out, "failure", &style.paint(Role::Error, failure));
        }
    }
    execution_status(&mut out, data, style);
    let active = data["commands"]["active"].as_array().map_or(0, Vec::len);
    if active > 0 {
        detail(&mut out, "commands", &format!("{active} active"));
    }
    if data["configuration_changed"] == true {
        let _ = writeln!(
            out,
            "{} the project configuration changed; stop its owners and explicitly run the target to apply it",
            style.paint(Role::Warning, "!")
        );
    }
    agents(&mut out, &data["agents"]);
    out.trim_end().to_owned()
}

/// The agents working in a workspace, newest first.
fn agents(out: &mut String, agents: &Value) {
    if let Some(message) = agents["error"]["message"].as_str() {
        detail(out, "agents", &format!("unknown ({message})"));
        return;
    }
    let items = agents["items"].as_array().map_or(&[][..], Vec::as_slice);
    if items.is_empty() {
        return;
    }
    let mut listed: Vec<_> = items
        .iter()
        .map(|agent| {
            let title = text(&agent["title"]);
            if title.is_empty() {
                text(&agent["agent"]).to_owned()
            } else {
                format!("{} ({title})", text(&agent["agent"]))
            }
        })
        .collect();
    if let Some(omitted) = agents["omitted"].as_u64().filter(|omitted| *omitted > 0) {
        listed.push(format!("{omitted} more"));
    }
    detail(out, "agents", &listed.join(", "));
}

/// `hub status`: the project, its manager, the caller's workspace and agent configuration.
pub(super) fn project_status(data: &Value, style: Style) -> String {
    let project = &data["project"];
    let mut out = format!(
        "{}  manager: {}\n",
        style.paint(Role::Heading, &home(text(&project["root"]))),
        style.state(text(&data["manager"]["state"]))
    );
    let caller = &data["caller"];
    detail(
        &mut out,
        "selected",
        &text(&project["selected_by"]).replace('_', " "),
    );
    if let Some(directory) = caller["cwd"].as_str() {
        detail(&mut out, "directory", &home(directory));
    }
    let hosting = caller["hosting"].as_array().map_or(0, Vec::len);
    detail(
        &mut out,
        "hosting",
        &format!(
            "{} ({})",
            style.state(text(&caller["evidence"])),
            match hosting {
                0 => "no hosting execution found".to_owned(),
                1 => "1 execution".to_owned(),
                count => format!("{count} executions"),
            }
        ),
    );
    let workspace = &data["workspace"];
    if workspace.is_null() {
        let _ = writeln!(
            out,
            "\nNo workspace selected: this directory is in none, and no workspace hosts this process."
        );
    } else {
        let _ = writeln!(
            out,
            "\n{}  runtime: {}",
            style.paint(Role::Heading, &address(workspace)),
            style.state(text(&workspace["state"]))
        );
        detail(
            &mut out,
            "via",
            if workspace["selected_by"] == "hosting" {
                "hosting execution"
            } else {
                "current directory"
            },
        );
        if let Some(message) = workspace["error"]["message"].as_str() {
            detail(&mut out, "error", &style.paint(Role::Error, message));
        }
        if let Some(checkout) = workspace["checkout"].as_str() {
            detail(&mut out, "checkout", &home(checkout));
        }
        let task = &workspace["task"];
        if let Some(message) = task["error"]["message"].as_str() {
            detail(&mut out, "task", &format!("unknown ({message})"));
        } else if task.is_object() {
            if let Some(goal) = task["goal"].as_str() {
                detail(&mut out, "goal", goal);
            }
            let summary = &task["summary"];
            detail(
                &mut out,
                "work",
                &format!("{} / {} steps done", summary["done"], summary["total"]),
            );
            for note in task["notes"].as_array().into_iter().flatten().take(3) {
                detail(&mut out, "note", text(&note["text"]));
            }
        }
        let processes = workspace["processes"].as_array().map_or(0, Vec::len);
        if processes > 0 {
            detail(&mut out, "processes", &format!("{processes} executions"));
        }
        agents(&mut out, &workspace["agents"]);
    }
    agent_configuration(&mut out, &data["agent_configuration"], style);
    out.trim_end().to_owned()
}

/// `hub status` lines for an unfinished `hub setup` publication and the
/// installed agents setup skips, at project and user scope.
fn agent_configuration(out: &mut String, state: &Value, style: Style) {
    for (scope, setup) in [("project", "hub setup"), ("user", "hub setup --scope user")] {
        let state = &state[scope];
        if let Some(operation) = state["unfinished_publication"]["operation"].as_str() {
            let _ = writeln!(
                out,
                "{} {scope} agent configuration: publication {operation} is unfinished; run {setup} to {}",
                style.paint(Role::Warning, "!"),
                if state["unfinished_publication"]["action"] == "discard" {
                    "review discarding it"
                } else {
                    "finish it"
                }
            );
        }
        for skipped in state["agents_skipped"].as_array().into_iter().flatten() {
            detail(
                out,
                "skipped",
                &format!(
                    "{} ({scope}): {}",
                    text(&skipped["agent"]),
                    text(&skipped["reason"])
                ),
            );
        }
    }
}

/// The accepted closure and any retained error remain visible beside runtime state.
pub(super) fn closure_status(out: &mut String, closure: &Value) {
    let Some(state) = closure["state"].as_str() else {
        return;
    };
    let phase = state.replace('_', " ");
    let effect = match deleted_resources(closure).as_slice() {
        [] => "keep checkout, branches and data".to_owned(),
        deleted => format!("delete {}", and_list(deleted)),
    };
    detail(out, "closure", &format!("{phase} ({effect})"));
    if closure["code"].as_str().is_some()
        && let Some(message) = closure["message"].as_str()
    {
        detail(out, "reason", message);
    }
    if closure["signal_errors"]
        .as_array()
        .is_some_and(|errors| !errors.is_empty())
    {
        detail(out, "session", "signaling failed; waiting for session exit");
    }
}

/// One page of `process list`, `operation list` or `manager blocker list`:
/// one line per record with its kind, ID, state and target or workspace.
pub(super) fn records(data: &Value, style: Style) -> String {
    let items = data["items"].as_array().map_or(&[][..], Vec::as_slice);
    if items.is_empty() {
        return "Nothing to list.".into();
    }
    let mut out = String::new();
    for item in items {
        let state = item["state"].as_str().or_else(|| item["phase"].as_str());
        let _ = write!(
            out,
            "{} {}  {}",
            item["kind"].as_str().unwrap_or("operation"),
            text(&item["id"]),
            style.state(state.unwrap_or("unknown"))
        );
        if let Some(target) = item["target"].as_str() {
            let _ = write!(out, "  {target}");
        }
        if let Some(workspace) = item["workspace_id"].as_str() {
            let _ = write!(out, "  workspace {workspace}");
        }
        out.push('\n');
        container_details(&mut out, item, style);
    }
    if let Some(total) = data["items_total"].as_u64() {
        let _ = writeln!(out, "{} of {total} shown", items.len());
    }
    out.trim_end().to_owned()
}

pub(super) fn urls(data: &Value, style: Style) -> String {
    let mut out = format!(
        "{}  {}\n",
        style.paint(Role::Heading, &address(data)),
        style.state(text(&data["state"]))
    );
    // One page of `process url` items: routes, then named ports.
    let items = data["items"].as_array().map_or(&[][..], Vec::as_slice);
    let of = |kind: &'static str| items.iter().filter(move |item| item["kind"] == kind);
    for item in of("route") {
        let route = &item["route"];
        let url = route["gateway_url"]
            .as_str()
            .or_else(|| route["direct_url"].as_str())
            .unwrap_or_default();
        detail(
            &mut out,
            text(&item["name"]),
            &style.paint(Role::Accent, url),
        );
    }
    for item in of("port") {
        detail(&mut out, text(&item["name"]), text(&item["endpoint"]));
    }
    if data["state"] != "running" && of("port").next().is_none() {
        let _ = writeln!(
            out,
            "{} run an explicitly configured target with {}",
            style.arrow(),
            style.paint(
                Role::Accent,
                &format!("hub process run TARGET -w {}", address(data))
            )
        );
    }
    out.trim_end().to_owned()
}

/// The resources an accepted closure deletes, from its `resources` view or,
/// for a closure saved before removal took a selection, its checkout choice.
pub(super) fn deleted_resources(closure: &Value) -> Vec<&'static str> {
    let resources = &closure["resources"];
    if !resources.is_object() {
        return if closure["delete_checkout"] == true {
            vec!["checkout"]
        } else {
            Vec::new()
        };
    }
    ["checkout", "branches", "data"]
        .into_iter()
        .filter(|resource| resources[*resource] == "delete")
        .collect()
}

/// `a`, `a and b`, `a, b and c`.
pub(super) fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

pub(super) fn repositories(out: &mut String, workspace: &Value) {
    if let Some(repositories) = workspace["repository_details"].as_object() {
        for (id, repository) in repositories {
            detail(
                out,
                id,
                &format!(
                    "branch {}, base {}, current {} ({})",
                    repository["branch"].as_str().unwrap_or("unobserved"),
                    repository["base_oid"].as_str().unwrap_or("unknown"),
                    repository["head_oid"].as_str().unwrap_or("unobserved"),
                    text(&repository["observation"])
                ),
            );
        }
    }
}

pub(super) fn creation_base_details(out: &mut String, workspace: &Value) {
    if let Some(bases) = workspace["base_selection"].as_object() {
        for (repository, base) in bases {
            detail(
                out,
                "base",
                &format!(
                    "{repository}: {} at {} ({})",
                    text(&base["reference"]),
                    text(&base["commit"]),
                    text(&base["freshness"])
                ),
            );
        }
    }
    if let Some(source) = workspace["copy_source"].as_str() {
        detail(out, "copy source", &home(source));
    }
}

fn execution_status(out: &mut String, data: &Value, style: Style) {
    for execution in data["executions"].as_array().into_iter().flatten() {
        let roots = execution["roots"]
            .as_object()
            .map_or_default(|roots| roots.keys().cloned().collect::<Vec<_>>().join(", "));
        let owner = if execution["detached"] == true {
            "detached"
        } else {
            "foreground"
        };
        detail(
            out,
            "execution",
            &format!(
                "{}  {}  {owner}  {roots}",
                text(&execution["id"]),
                style.state(text(&execution["phase"]))
            ),
        );
        if let Some(failure) = execution["failure"].as_str() {
            detail(out, "failure", failure);
        }
    }
    for instance in data["instances"].as_array().into_iter().flatten() {
        container_details(out, instance, style);
        let owners = instance["owners"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        detail(
            out,
            "instance",
            &format!(
                "{}  {}  {}  owners: {}",
                text(&instance["target"]),
                text(&instance["id"]),
                style.state(text(&instance["phase"])),
                owners
            ),
        );
        secret_details(out, instance);
        instance_notes(out, instance);
    }
}

pub(super) fn instance_notes(out: &mut String, instance: &Value) {
    if instance["borrowed"] == true {
        detail(out, "ownership", "borrowed endpoint");
    }
    for (name, port) in instance["ports"].as_object().into_iter().flatten() {
        detail(out, "port", &format!("{name} = {port}"));
    }
    for (port, message) in instance["listener_warnings"]
        .as_object()
        .into_iter()
        .flatten()
    {
        detail(
            out,
            "listener warning",
            &format!("{port} {}", text(message)),
        );
    }
    for adaptation in instance["compose_adaptations"]
        .as_array()
        .into_iter()
        .flatten()
    {
        detail(out, "Compose adaptation", text(adaptation));
    }
}

pub(super) fn secret_details(out: &mut String, instance: &Value) {
    for (input, source) in instance["secret_sources"].as_object().into_iter().flatten() {
        detail(out, "secret source", &format!("{input}  {}", text(source)));
    }
}

fn container_details(out: &mut String, instance: &Value, style: Style) {
    for (service, container) in instance["containers"].as_object().into_iter().flatten() {
        detail(
            out,
            "container",
            &format!(
                "{service}  {}  health={}  restarts={}  uptime={}s",
                style.state(text(&container["state"])),
                container["health"].as_str().unwrap_or("none"),
                container["restart_count"],
                container["uptime_seconds"]
                    .as_u64()
                    .map_or_else(|| "unknown".into(), |n| n.to_string())
            ),
        );
    }
}
