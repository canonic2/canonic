//! Compact results that use a line per device, project or program event.
use canonic_tui_kit::{
    output::{Role, sanitize},
    theme::Presentation,
};
use serde_json::Value;

pub(super) fn program(value: &Value, profile: Presentation) -> Vec<String> {
    let mut rows = Vec::new();
    let paint = |role: Role, text: &str| role.paint(profile, &sanitize(text));
    let target = value["targetId"].as_str().unwrap_or_default();
    let state = value["state"].as_str().unwrap_or("connected");
    rows.push(format!(
        "{} · {} · {} isolation",
        paint(Role::Heading, target),
        sanitize(state),
        sanitize(value["isolation"]["tier"].as_str().unwrap_or("unknown"))
    ));
    let output = &value["output"];
    for entry in output["entries"].as_array().into_iter().flatten() {
        let source = entry["source"].as_str().unwrap_or("output");
        let text = entry["text"].as_str().unwrap_or_default().trim_end();
        rows.push(format!(
            "{} · {}",
            paint(Role::Muted, source),
            sanitize(text)
        ));
    }
    if output["more"] == true || output["truncatedBefore"] == true {
        rows.push(paint(
            Role::Muted,
            "Partial output. Use observe for the transcript.",
        ));
    }
    let exit = &value["exit"];
    if exit["code"].is_number()
        && exit["killed"] == false
        && ["leftovers", "violations"]
            .iter()
            .all(|key| exit[key].as_array().is_some_and(Vec::is_empty))
    {
        rows.push(format!("Exit code {}", exit["code"]));
    } else if !exit.is_null() {
        rows.push(sanitize(&format!("Exit {exit}")));
    }
    rows
}

pub(super) fn targets(value: &Value, profile: Presentation, columns: u16) -> Vec<String> {
    let mut rows = Vec::new();
    let paint = |role: Role, text: &str| role.paint(profile, &sanitize(text));
    let items = value["targets"].as_array().map_or(&[][..], Vec::as_slice);
    if items.is_empty() {
        rows.push(paint(Role::Muted, "No matching mobile targets."));
        for missing in value["unavailable"].as_array().into_iter().flatten() {
            rows.push(format!(
                "{} · {}",
                sanitize(missing["kind"].as_str().unwrap_or_default()),
                paint(
                    Role::Error,
                    missing["error"]["message"].as_str().unwrap_or_default()
                )
            ));
        }
    }
    for target in items {
        let summary = format!(
            "{}  {}  {}",
            paint(Role::Heading, target["name"].as_str().unwrap_or_default()),
            sanitize(target["kind"].as_str().unwrap_or_default()),
            sanitize(target["state"].as_str().unwrap_or_default())
        );
        let id = paint(
            Role::Accent,
            target["targetId"].as_str().unwrap_or_default(),
        );
        let row = format!("{summary}  {id}");
        if canonic_tui_kit::output::row_width(&row) > usize::from(columns) {
            rows.push(summary);
            rows.push(format!("  {id}"));
        } else {
            rows.push(row);
        }
    }
    rows
}

pub(super) fn projects(value: &Value, profile: Presentation) -> Vec<String> {
    let mut rows = Vec::new();
    let paint = |role: Role, text: &str| role.paint(profile, &sanitize(text));
    let items = value["projects"].as_array().map_or(&[][..], Vec::as_slice);
    let candidates = value["candidates"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    if items.is_empty() && candidates.is_empty() {
        rows.push(paint(Role::Muted, "No projects found."));
    }
    for project in items {
        let name = paint(
            Role::Heading,
            project["project"].as_str().unwrap_or_default(),
        );
        if project["valid"] == false {
            rows.push(format!(
                "{name} · {}",
                paint(
                    Role::Error,
                    project["error"]["message"].as_str().unwrap_or_default()
                )
            ));
        } else {
            let profiles = project["profiles"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|id| match project["builds"][id].as_str() {
                    Some(kind) => format!("{id} ({kind} build)"),
                    None => id.to_owned(),
                })
                .collect::<Vec<_>>()
                .join(", ");
            rows.push(format!(
                "{name} · {}  {}",
                sanitize(project["kind"].as_str().unwrap_or_default()),
                paint(Role::Accent, &profiles)
            ));
        }
    }
    for app in candidates {
        rows.push(format!(
            "{} · {} (detected)",
            paint(Role::Heading, app["path"].as_str().unwrap_or_default()),
            sanitize(app["kind"].as_str().unwrap_or_default())
        ));
    }
    if value["warnings_total"].as_u64().unwrap_or_default() > 0
        || value["incompleteManifests"] == true
    {
        rows.push(paint(
            Role::Muted,
            "Discovery incomplete. Use --json for details.",
        ));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use canonic_tui_kit::theme::ColorMode;
    use serde_json::json;

    #[test]
    fn rows_keep_plain_columns_and_escape_untrusted_output_before_coloring() {
        let plain = Presentation {
            colors: ColorMode::NoColor,
            ..Presentation::default()
        };
        let data = json!({"targets":[{"name":"Acme\x1b[31m Phone", "kind":"simulator", "state":"booted", "targetId":"simulator:ACME"}]});
        let expected = "Acme Phone  simulator  booted  simulator:ACME";
        assert_eq!(targets(&data, plain, 80), [expected]);
        assert_eq!(
            targets(&data, plain, 40),
            ["Acme Phone  simulator  booted", "  simulator:ACME"]
        );
        let styled = targets(&data, Presentation::default(), 80);
        assert!(styled[0].starts_with("\x1b[1mAcme Phone\x1b[0m"));
        assert_eq!(sanitize(&styled[0]), expected);
        let empty = json!({"projects":[]});
        assert_eq!(projects(&empty, plain), ["No projects found."]);
        assert_eq!(
            targets(
                &json!({"unavailable":[{"kind":"ios","error":{"message":"No simulator"}}]}),
                plain,
                80
            ),
            ["No matching mobile targets.", "ios · No simulator"]
        );
        let session = json!({"targetId":"p", "output":{"entries":[{"source":"stdout", "text":"\x1b[31mhi\n"}]}});
        assert_eq!(
            program(&session, plain),
            ["p · connected · unknown isolation", "stdout · hi"]
        );
    }
}
