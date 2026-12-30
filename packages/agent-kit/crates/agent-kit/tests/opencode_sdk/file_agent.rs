use super::{checkpoint::ask, inventory::read, *};
use canonic_agent_kit::opencode::tools::{
    edit::{Limits as Budgets, Matching},
    files::{NativeRead, Prepared, Scope, Tool},
};
use serde_json::Value;
use std::{collections::BTreeMap, fs};

pub(super) fn configure(config: &mut Value, patch: bool) {
    let name = model(patch);
    config["model"] = format!("offline/{name}").into();
    let mut entry = config["providers"]["offline"]["models"]["sample"].clone();
    entry["capabilities"] = json!({"tools":true});
    config["providers"]["offline"]["models"] = json!({(name):entry});
    config["experimental"] = json!({"full_codemode":false});
    config["permissions"] = json!(
        ["read", "glob", "grep", "edit"]
            .map(|action| json!({"action":action,"resource":"*","effect":"allow"}))
    );
}

pub(super) fn formatter(config: &mut Value, project: &Path, program: &Path) {
    let file = project.join("notes.txt");
    let original = fs::read_to_string(&file).unwrap();
    fs::write(&file, format!("\u{feff}{original}")).unwrap();
    let script = project.join("formatter.mjs");
    fs::write(
        &script,
        include_bytes!("../fixtures/opencode-live-format.mjs"),
    )
    .unwrap();
    let entry = |name: &str| {
        json!({
            "extensions":[".txt"],"command":[program,script,name,"$FILE"],
            "environment":{"ACME_PHASE":name}
        })
    };
    config["formatter"] =
        json!({"first":entry("decline"),"second":entry("format"),"third":entry("extra")});
}

fn model(patch: bool) -> &'static str {
    if patch { "gpt-fixture" } else { "sample" }
}

fn step(tool: Tool, args: Value, contains: &[&str]) -> (Tool, Value) {
    (
        tool,
        json!({"name":tool.name(),"args":args,"contains":contains}),
    )
}

fn steps(patch: bool) -> Vec<(Tool, Value)> {
    if patch {
        let changes = "*** Begin Patch\n*** Update File: notes.txt\n*** Move to: result.txt\n@@\n before\n-old\n+changed\n after\n*** End Patch";
        return vec![
            step(
                Tool::Read,
                json!({"path":"notes.txt"}),
                &["before", "old", "after"],
            ),
            step(Tool::Patch, json!({"patchText":changes}), &[]),
            step(
                Tool::Read,
                json!({"path":"result.txt","offset":2,"limit":1}),
                &["2: changed"],
            ),
        ];
    }
    vec![
        step(
            Tool::Read,
            json!({"path":"notes.txt","offset":-2}),
            &["2: “sample”", "3: again"],
        ),
        step(
            Tool::Glob,
            json!({"pattern":"**/*.txt","hidden":false}),
            &["notes.txt"],
        ),
        step(
            Tool::Grep,
            json!({"pattern":"BEFORE","literal":true,"caseSensitive":false,"include":"*.txt"}),
            &["notes.txt", "Line 1", "before"],
        ),
        step(
            Tool::Edit,
            json!({"path":"notes.txt","oldString":"\"sample\"","newString":"updated\nnext"}),
            &[],
        ),
        step(
            Tool::Write,
            json!({"path":"nested/copy.txt","content":"written\n"}),
            &[],
        ),
        step(
            Tool::Read,
            json!({"path":"nested/copy.txt"}),
            &["1: written"],
        ),
        step(Tool::Read, json!({"path":"first/one.md"}), &["1: one"]),
        step(Tool::Read, json!({"path":"second/two.md"}), &["1: two"]),
    ]
}

fn offers(model: &str) -> Value {
    let mut schema = json!({});
    for tool in [
        Tool::Read,
        Tool::Write,
        Tool::Edit,
        Tool::Patch,
        Tool::Grep,
        Tool::Glob,
    ] {
        schema[tool.name()] = if tool.visible_for(model, model, false) {
            let input = if tool == Tool::Read {
                NativeRead::schema()
            } else {
                tool.schema()
            };
            let mut properties: Vec<_> = input["properties"].as_object().unwrap().keys().collect();
            properties.sort_unstable();
            json!(properties)
        } else {
            Value::Null
        };
    }
    schema
}

pub(super) fn seed(project: &Path, root: &Path, patch: bool) {
    let text = if patch {
        "before\nold\nafter\n"
    } else {
        "before\r\n“sample”\r\nagain\r\n"
    };
    fs::write(project.join("notes.txt"), text).unwrap();
    if !patch {
        let child = project.join("store/child");
        fs::create_dir_all(&child).unwrap();
        fs::write(child.join("one.md"), "one").unwrap();
        fs::write(child.join("two.md"), "two").unwrap();
        fs::write(child.join("AGENTS.md"), "linked guide").unwrap();
        fs::write(project.join("store/AGENTS.md"), "unrelated parent").unwrap();
        for alias in ["first", "second"] {
            std::os::unix::fs::symlink(&child, project.join(alias)).unwrap();
        }
    }
    let model = model(patch);
    let list: Vec<_> = steps(patch).into_iter().map(|(_, entry)| entry).collect();
    let plan = json!({"model":model,"offers":offers(model),"steps":list});
    fs::write(root.join("steps.json"), plan.to_string()).unwrap();
}

fn expected(project: &Path, patch: bool) -> BTreeMap<PathBuf, String> {
    let file = project.join("notes.txt");
    let mut snapshot = BTreeMap::from([(file.clone(), fs::read_to_string(&file).unwrap())]);
    let scope = Scope {
        directory: project,
        worktree: None,
        edits: Budgets {
            input: 4096,
            paths: 4,
            total_bytes: 16384,
            comparison_bytes: 16384,
        },
        search_bytes: 32768,
        search_results: 100,
    };
    for (tool, entry) in steps(patch) {
        if !matches!(tool, Tool::Edit | Tool::Write | Tool::Patch) {
            continue;
        }
        let input = tool
            .prepare(
                &entry["args"],
                &scope,
                |relative| Ok(project.join(relative)),
            )
            .unwrap();
        assert!(input.checks().iter().all(|check| check.action == "edit"));
        let Prepared::Edit(plan) = input else {
            panic!("expected file mutation")
        };
        plan.preview_with(Matching::Native, |path| Ok(snapshot.get(path).cloned()))
            .unwrap()
            .apply(&mut snapshot)
            .unwrap();
    }
    snapshot
}

pub(super) async fn compare(
    host: &mut Host,
    location: &Value,
    project: &Path,
    patch: bool,
    formatted: bool,
) {
    let files = expected(project, patch);
    let session = read(
        host,
        "session.create",
        &json!({"location":location,"title":"file tools"}),
    )
    .await;
    let id = session["id"].as_str().unwrap();
    ask(host, id, "file tool fixture", "file checks completed").await;
    let history = read(host, "session.context", &json!({"sessionID":id})).await;
    if !patch {
        let guides: Vec<_> = history
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["type"] == "synthetic")
            .filter_map(|row| row["metadata"]["instruction"]["paths"].as_array())
            .flatten()
            .collect();
        assert_eq!(guides.len(), 1);
        assert!(guides[0].as_str().unwrap().ends_with("/first/AGENTS.md"));
    }
    let calls: Vec<_> = history
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["type"] == "assistant")
        .flat_map(|row| row["content"].as_array().unwrap())
        .filter(|part| part["type"] == "tool")
        .collect();
    let planned = steps(patch);
    assert_eq!(calls.len(), planned.len());
    for (call, (tool, request)) in calls.iter().zip(planned) {
        assert_eq!(call["name"], tool.name());
        assert_eq!(call["state"]["status"], "completed", "{}", tool.name());
        assert!(call["state"]["input"] == request["args"]);
    }
    assert_eq!(project.join("notes.txt").exists(), !patch);
    if formatted {
        let expected = if patch {
            "decline result.txt\nformat result.txt\n"
        } else {
            "decline notes.txt\nformat notes.txt\ndecline nested/copy.txt\nformat nested/copy.txt\n"
        };
        assert_eq!(
            fs::read_to_string(project.join("attempts.log")).unwrap(),
            expected
        );
    }
    for (path, mut expected) in files {
        if formatted {
            expected.push_str("formatted\n");
        }
        assert_eq!(fs::read_to_string(path).unwrap(), expected);
    }
}
