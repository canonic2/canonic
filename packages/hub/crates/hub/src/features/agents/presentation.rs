//! Human text for `hub agent` results and agent operations; `--json` never passes here.

use serde_json::Value;
use std::fmt::Write;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("-")
}

fn capabilities(value: &Value) -> String {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for (name, capability) in value.as_object().into_iter().flatten() {
        let status = text(&capability["status"]);
        if status == "unsupported" {
            continue;
        }
        match groups.iter_mut().find(|(group, _)| *group == status) {
            Some((_, names)) => names.push(name),
            None => groups.push((status, vec![name])),
        }
    }
    groups
        .iter()
        .map(|(status, names)| format!("{status}: {}", names.join(", ")))
        .collect::<Vec<_>>()
        .join("; ")
}

fn agent(out: &mut String, agent: &Value) {
    if agent["source"] == "terminal" {
        let _ = writeln!(
            out,
            "Terminal {}  {}  {}",
            text(&agent["execution"]),
            text(&agent["kind"]),
            text(&agent["state"]),
        );
        if let Some(attach) = agent["attach_command"].as_str() {
            let _ = writeln!(out, "  attach        {attach}");
        }
        if let Some(turn) = agent["turn_state"].as_str() {
            let _ = write!(out, "  turn          {turn}");
            if let Some(reason) = agent["turn_state_reason"].as_str() {
                let _ = write!(out, " ({reason})");
            }
            out.push('\n');
        }
        if let Some(hint) = agent["observation_hint"].as_str() {
            let _ = writeln!(out, "  {hint}");
        }
        if let Some(mode) = agent["permission_mode"].as_str() {
            let _ = write!(out, "  permissions   {mode}");
            if let Some(reason) = agent["permission_mode_reason"].as_str() {
                let _ = write!(out, " ({reason})");
            }
            out.push('\n');
        }
        return;
    }
    let _ = writeln!(
        out,
        "Agent {}  {}  {}",
        text(&agent["id"]),
        text(&agent["kind"]),
        text(&agent["state"])
    );
    if let Some(status) = agent["status"].as_str() {
        let _ = writeln!(out, "  status        {status}");
    }
    if let Some(thread) = agent["thread_id"].as_str().filter(|t| !t.is_empty()) {
        let _ = writeln!(out, "  thread        {thread}");
    }
    if let Some(sequence) = agent["operation_sequence"].as_u64() {
        let _ = writeln!(out, "  sequence      {sequence}");
    }
    if agent["capabilities"].is_object() {
        let _ = writeln!(
            out,
            "  capabilities  {}",
            capabilities(&agent["capabilities"])
        );
    }
    if let Some(command) = agent["terminal_command"].as_str() {
        let _ = writeln!(out, "  terminal      {command}");
    }
    if let Some(operation) = agent["operation"]["id"].as_str() {
        let _ = writeln!(
            out,
            "  operation     {operation}  {}",
            text(&agent["operation"]["phase"])
        );
    }
}

/// An agent request as `hub operation show` or `cancel` reports it.
pub(crate) fn operation(data: &Value) -> String {
    let op = &data["operation"];
    let mut out = format!(
        "Agent request {}  {}\n  request       {}\n  agent         {}\n",
        text(&op["id"]),
        text(&op["phase"]),
        text(&op["kind"]),
        text(&op["agent_id"]),
    );
    if let Some(reason) = op["acknowledged_unknown"]["reason"].as_str() {
        let _ = writeln!(out, "  acknowledged  {reason}");
    }
    if let Some(missing) = data["missing_evidence"]
        .as_array()
        .filter(|m| !m.is_empty())
    {
        let missing: Vec<_> = missing.iter().map(text).collect();
        let _ = writeln!(out, "  missing       {}", missing.join(", "));
    }
    if let Some(reason) = data["reconcile_reason"].as_str() {
        let _ = writeln!(out, "  reconcile     {reason}");
    }
    let _ = write!(out, "{}", text(&data["next"]));
    out
}

pub(crate) fn render(data: &Value) -> String {
    let mut out = String::new();
    match data["outcome"].as_str() {
        Some("terminal_started") => {
            let _ = writeln!(
                out,
                "Started {} in terminal {}\nAttach with\n  {}",
                text(&data["kind"]),
                text(&data["execution"]),
                text(&data["attach_command"])
            );
            if let Some(prompt) = data["pending_prompt"].as_str() {
                let _ = write!(out, "Enter this prompt after attaching\n{prompt}");
            }
        }
        Some("requires_terminal") => {
            let _ = writeln!(out, "{}", text(&data["reason"]));
            let _ = writeln!(
                out,
                "Run in a terminal:\n  {}",
                text(&data["terminal_command"])
            );
            if let Some(prompt) = data["prompt"].as_str() {
                let _ = write!(out, "Then give the agent this prompt:\n{prompt}");
            }
        }
        Some("replayed") => {
            let _ = write!(
                out,
                "This request was already accepted as operation {} ({}); nothing was resent.",
                text(&data["operation"]["id"]),
                text(&data["operation"]["phase"])
            );
        }
        Some(outcome) => {
            let verb = match outcome {
                "stopped" => "Stopped",
                "steered" => "Delivered to the active turn of",
                "queued" => "Queued for",
                _ => "Started",
            };
            let _ = writeln!(out, "{verb} agent {}", text(&data["agent"]["id"]));
            if let Some(operation) = data["operation"]["id"].as_str() {
                let _ = writeln!(out, "  operation     {operation}");
            }
            if let Some(note) = data["host_thread"].as_str() {
                let _ = writeln!(out, "  {note}");
            }
            if let Some(command) = data["terminal_command"].as_str() {
                let _ = write!(out, "  terminal      {command}");
            }
        }
        None => {
            if let Some(agents) = data["agents"].as_array() {
                if agents.is_empty() {
                    let _ = write!(out, "No agents in {}.", text(&data["address"]));
                }
                for record in agents {
                    agent(&mut out, record);
                }
            } else {
                agent(&mut out, &data["agent"]);
            }
        }
    }
    out.trim_end().to_owned()
}
