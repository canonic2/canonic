//! Bundled documentation contracts through the catalog and normal result envelope.

use super::*;
use std::{cell::Cell, path::Path};

fn invoke(catalog: &canonic_mcp_kit::Catalog, name: &str, arguments: &Value) -> Value {
    let tool = catalog.get(name).unwrap();
    match schema::validate(&tool.input_schema, arguments) {
        Ok(()) => super::super::documentation::envelope(super::super::documentation::DOCS.call(
            name,
            arguments,
            &|| Ok(()),
        )),
        Err(error) => envelopes::failure(2, "invalid_arguments", &error.message),
    }
}

fn collect_paths(directory: &Path, root: &Path, paths: &mut Vec<String>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_paths(&path, root, paths);
        } else if path.extension().is_some_and(|extension| extension == "md") {
            paths.push(
                path.strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .replace('\\', "/"),
            );
        }
    }
}

#[test]
fn shared_failures_preserve_hub_envelopes_and_messages() {
    use canonic_mcp_kit::docs::DocsError;

    for (error, code) in [
        (
            DocsError::InvalidArguments("Invalid query.".into()),
            "invalid_arguments",
        ),
        (
            DocsError::NotFound {
                list_tool: "docs_list".into(),
            },
            "not_found",
        ),
        (DocsError::Cancelled, "cancelled"),
        (DocsError::Unavailable, "invocation"),
    ] {
        let expected = envelopes::failure(2, code, &error.to_string());
        assert_eq!(
            super::super::documentation::envelope(Some(Err(error))),
            expected
        );
    }
}

#[test]
fn catalog_and_read_round_trip_every_guide_with_stable_pagination() {
    let catalog = catalog::catalog().unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
    let mut expected = Vec::new();
    collect_paths(&root, &root, &mut expected);
    expected.sort();
    let mut paths = Vec::new();
    let mut cursor = None;
    loop {
        let args = canonic_mcp_kit::page::arguments(cursor.as_deref(), Some(2));
        let result = invoke(&catalog, "docs_list", &args);
        assert_eq!(result, invoke(&catalog, "docs_list", &args));
        assert_eq!(result["ok"], true);
        assert_eq!(result["data"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(result["data"]["total"], expected.len());
        for row in result["data"]["documents"].as_array().unwrap() {
            let path = row["path"].as_str().unwrap();
            let source = std::fs::read_to_string(root.join(path)).unwrap();
            assert_eq!(row["total_lines"], source.lines().count());
            assert_eq!(
                row["title"],
                source
                    .lines()
                    .find_map(|line| line.strip_prefix("# "))
                    .unwrap_or_default()
            );
            let mut actual = String::new();
            let mut start = 1;
            let mut read_cursor = None;
            loop {
                let read = invoke(&catalog, "docs_read", &{
                    let mut args =
                        canonic_mcp_kit::page::arguments(read_cursor.as_deref(), Some(7));
                    args["path"] = json!(path);
                    args
                });
                assert_eq!(read["ok"], true, "{read}");
                assert_eq!(read["data"]["version"], env!("CARGO_PKG_VERSION"));
                assert_eq!(read["data"]["total_lines"], row["total_lines"]);
                assert_eq!(read["data"]["title"], row["title"]);
                assert_eq!(read["data"]["start_line"], start);
                // Both structured and text-only clients receive identical Markdown and examples.
                let wire = serde_json::to_value(envelopes::result(read.clone())).unwrap();
                assert_eq!(wire["structuredContent"], read);
                let text: Value =
                    serde_json::from_str(wire["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(text, read);
                let content = read["data"]["content"].as_str().unwrap();
                let lines = content.lines().count();
                assert_eq!(
                    read["data"]["end_line"],
                    json!((lines > 0).then(|| start + lines - 1))
                );
                actual.push_str(content);
                let Some(next) = read["data"]["next_cursor"].as_str() else {
                    break;
                };
                start += lines;
                read_cursor = Some(next.to_owned());
            }
            assert_eq!(actual, source);
            paths.push(path.to_owned());
        }
        let Some(next) = result["data"]["next_cursor"].as_str() else {
            break;
        };
        cursor = Some(next.to_owned());
    }
    assert_eq!(paths, expected);
}

#[test]
fn search_and_read_jump_to_a_section_in_the_processes_guide() {
    let catalog = catalog::catalog().unwrap();
    let source = include_str!("../../../../../../docs/processes.md");
    let search = invoke(
        &catalog,
        "docs_search",
        &json!({"query":"restart process service"}),
    );
    assert_eq!(search["ok"], true, "{search}");
    let heading = search["data"]["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            row["path"] == "processes.md" && row["text"] == "### Restart one process service"
        })
        .expect("search should find the restart heading");
    let line = heading["line"].as_u64().unwrap();
    let read = invoke(
        &catalog,
        "docs_read",
        &json!({"path":"processes.md","offset":170,"limit":2}),
    );
    assert_eq!(read["ok"], true, "{read}");
    assert_eq!(read["data"]["start_line"], 171);
    assert_eq!(read["data"]["end_line"], 172);
    assert!(read["data"]["next_cursor"].is_string());
    let expected: String = source.split_inclusive('\n').skip(170).take(2).collect();
    assert_eq!(read["data"]["content"], expected);

    let section = invoke(
        &catalog,
        "docs_read",
        &json!({"path":heading["path"],"offset":line - 1,"limit":1}),
    );
    assert_eq!(section["ok"], true, "{section}");
    assert_eq!(section["data"]["start_line"], line);
    assert_eq!(
        section["data"]["content"],
        "### Restart one process service\n"
    );
}

#[test]
fn search_is_literal_case_insensitive_and_preserves_spaces() {
    let catalog = catalog::catalog().unwrap();
    let source = include_str!("../../../../../../docs/mcp.md");
    for query in ["HUB", "docs_", "[", ".*", " hub "] {
        let expected = source
            .lines()
            .enumerate()
            .filter(|(_, line)| line.to_lowercase().contains(&query.to_lowercase()))
            .map(|(index, text)| json!({"path":"mcp.md","line":index + 1,"text":text}))
            .collect::<Vec<_>>();
        let mut actual = Vec::new();
        let mut cursor = None;
        loop {
            let args = {
                let mut args = canonic_mcp_kit::page::arguments(cursor.as_deref(), Some(1));
                args["query"] = json!(query);
                args["path"] = json!("mcp.md");
                args
            };
            let result = invoke(&catalog, "docs_search", &args);
            assert_eq!(result, invoke(&catalog, "docs_search", &args));
            assert_eq!(result["ok"], true, "{result}");
            assert!(result["data"].get("total").is_none());
            for row in result["data"]["matches"].as_array().unwrap() {
                assert_eq!(
                    source
                        .lines()
                        .nth(usize::try_from(row["line"].as_u64().unwrap()).unwrap() - 1)
                        .unwrap(),
                    row["text"]
                );
                actual.push(row.clone());
            }
            let Some(next) = result["data"]["next_cursor"].as_str() else {
                break;
            };
            cursor = Some(next.to_owned());
        }
        assert_eq!(actual, expected);
    }
    let heading = source.lines().next().unwrap();
    for query in [format!(" {heading}"), format!("{heading} ")] {
        let result = invoke(
            &catalog,
            "docs_search",
            &json!({"query":query,"path":"mcp.md"}),
        );
        assert_eq!(result["data"]["matches"], json!([]));
    }
    let all = invoke(&catalog, "docs_search", &json!({"query":"#","limit":100}));
    let matches = all["data"]["matches"].as_array().unwrap();
    assert_ne!(matches.as_slice(), &[] as &[Value]);
    assert!(matches.windows(2).all(|pair| {
        let left = (
            pair[0]["path"].as_str().unwrap(),
            pair[0]["line"].as_u64().unwrap(),
        );
        let right = (
            pair[1]["path"].as_str().unwrap(),
            pair[1]["line"].as_u64().unwrap(),
        );
        left < right
    }));
}

#[test]
fn invalid_paths_bounds_arguments_and_foreign_cursors_refuse() {
    let catalog = catalog::catalog().unwrap();
    for path in [
        "../README.md",
        "/etc/passwd",
        "missing.md",
        "docs/mcp.md",
        "./mcp.md",
        "MCP.md",
        "repositories\\README.md",
    ] {
        for name in ["docs_read", "docs_search"] {
            let args = if name == "docs_read" {
                json!({"path":path})
            } else {
                json!({"path":path,"query":"hub"})
            };
            let result = invoke(&catalog, name, &args);
            assert_eq!(result["error"]["code"], "not_found");
            assert!(
                result["error"]["context"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("docs_list")
            );
        }
    }
    for (name, args) in [
        ("docs_list", json!({"offset":-1})),
        ("docs_list", json!({"limit":0})),
        ("docs_list", json!({"limit":101})),
        ("docs_list", json!({"offset":1.5})),
        ("docs_list", json!({"limit":null})),
        ("docs_list", json!({"project":"other"})),
        ("docs_read", json!({"path":"mcp.md","start_line":0})),
        ("docs_read", json!({"path":"mcp.md","offset":-1})),
        (
            "docs_read",
            json!({"path":"mcp.md","offset":1,"cursor":"opaque"}),
        ),
        ("docs_read", json!({"path":"mcp.md","limit":401})),
        ("docs_read", json!({"path":"mcp.md","limit":0})),
        ("docs_read", json!({})),
        ("docs_search", json!({"query":" \t\n"})),
        ("docs_search", json!({"query":"hub\n"})),
        ("docs_search", json!({"query":"hub\r"})),
        ("docs_search", json!({"query":"a".repeat(1025)})),
        ("docs_search", json!({"query":"é".repeat(513)})),
        ("docs_search", json!({"query":"hub","unknown":true})),
        ("docs_read", json!({"path":"mcp.md","unknown":true})),
        ("docs_search", json!({"query":"hub","limit":101})),
        ("docs_search", json!({"query":"hub","offset":-1})),
        ("docs_search", json!({"query":"hub","path":null})),
    ] {
        assert_eq!(
            invoke(&catalog, name, &args)["error"]["code"],
            "invalid_arguments",
            "{name}"
        );
    }
    let empty = invoke(
        &catalog,
        "docs_search",
        &json!({"query":"acme-no-such-documentation-term"}),
    );
    assert_eq!(empty["data"]["matches"], json!([]));
    assert!(empty["data"]["next_cursor"].is_null());
    // Syntactically valid, foreign query cursors reach the helper rather than
    // schema rejection, and must never silently restart.
    let first = invoke(&catalog, "docs_list", &json!({"limit":1}));
    let foreign = invoke(
        &catalog,
        "docs_search",
        &json!({"query":"acme","cursor":first["data"]["next_cursor"]}),
    );
    assert_eq!(foreign["error"]["code"], "invalid_cursor");
}

#[test]
fn omitted_paging_arguments_use_documented_defaults() {
    let catalog = catalog::catalog().unwrap();
    for (name, args, explicit) in [
        ("docs_list", json!({}), json!({"limit":50})),
        (
            "docs_search",
            json!({"query":"hub"}),
            json!({"query":"hub","limit":50}),
        ),
        (
            "docs_read",
            json!({"path":"mcp.md"}),
            json!({"path":"mcp.md","limit":100}),
        ),
    ] {
        assert_eq!(
            invoke(&catalog, name, &args),
            invoke(&catalog, name, &explicit)
        );
    }
    let read = invoke(&catalog, "docs_read", &json!({"path":"mcp.md","limit":400}));
    assert_eq!(read["ok"], true);
}

#[test]
fn docs_tools_are_discoverable_read_only_and_host_compatible() {
    let catalog = catalog::catalog().unwrap();
    let names: Vec<_> = catalog
        .tools()
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(
        &names[names.len() - 3..],
        &["docs_list", "docs_search", "docs_read"]
    );
    for name in ["docs_list", "docs_search", "docs_read"] {
        let tool = catalog.get(name).unwrap();
        assert!(!catalog::INSTRUCTIONS.contains(name));
        assert_eq!(tool.input_schema["type"], "object");
        assert!(tool.input_schema["properties"].get("cursor").is_some());
        assert!(tool.input_schema["properties"].get("limit").is_some());
        for union in ["oneOf", "anyOf", "allOf"] {
            assert!(tool.input_schema.get(union).is_none());
        }
        assert!(tool.input_schema["properties"].get("project").is_none());
        assert_eq!(tool.annotations.read_only_hint, Some(true));
        assert_eq!(tool.annotations.idempotent_hint, Some(true));
        assert_eq!(tool.annotations.destructive_hint, Some(false));
        assert_eq!(tool.annotations.open_world_hint, Some(false));
        assert!(catalog::approved_by_default(name));
        let admitted = admission(name, &json!({}));
        assert_eq!(
            (admitted.lane, admitted.key, admitted.timeout),
            (READS, None, None)
        );
        let ticks = Cell::new(0);
        let args = match name {
            "docs_list" => json!({}),
            "docs_search" => json!({"query":"hub"}),
            _ => json!({"path":"mcp.md"}),
        };
        let result = super::super::documentation::envelope(super::super::documentation::DOCS.call(
            name,
            &args,
            &|| {
                ticks.set(ticks.get() + 1);
                if ticks.get() < 2 {
                    Ok(())
                } else {
                    Err(canonic_mcp_kit::Interrupted)
                }
            },
        ));
        assert_eq!(result["error"]["code"], "cancelled");
    }
}
