use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use canonic_agent_kit::{
    opencode::tools::{
        Error,
        files::Tool,
        read::{Limits as Budget, native::Range},
    },
    sessions::NativeProcess,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn digest(text: &str) -> String {
    STANDARD.encode(Sha256::digest(text.as_bytes()))
}

fn summarize(range: Range, blocks: &[(&str, usize)], names: Option<&[String]>) -> Value {
    let limits = Budget::opencode();
    if let Some(entries) = names {
        return match range.directory(entries, &limits, str::cmp) {
            Ok(list) => json!({"entries":list.entries,"next":list.next}),
            Err(Error::Input) => json!("ReadTool.DirectoryOffsetError"),
            Err(error) => panic!("{error}"),
        };
    }
    let content: String = blocks.iter().map(|(unit, n)| unit.repeat(*n)).collect();
    match range.text(content.as_bytes(), &limits) {
        Ok(text) => json!({
            "offset":text.offset,"lineCount":text.line_count,"hash":digest(&text.content),
            "next":text.next,"large":text.oversized.map(|row|(row.line,row.bytes,digest(&row.excerpt)))
        }),
        Err(Error::Binary) => json!("ReadTool.BinaryFileError"),
        Err(error) => panic!("{error}"),
    }
}

// Files in nearest-to-farthest order. Empty lists model bare projects.
const PROJECTS: &[&[(&str, &str)]] = &[
    &[],
    &[
        ("package.json", r#"{"peerDependencies":{"prettier":"1"}}"#),
        ("composer.json", r#"{"dependencies":{"laravel/pint":"1"}}"#),
        ("requirements.txt", ""),
        ("requirements.txt", "ruff"),
        ("pyproject.toml", "[tool.other]"),
        ("pyproject.toml", "[tool.ruff]"),
        ("biome.jsonc", ""),
    ],
    &[
        ("package.json", r#"{"dependencies":{"oxfmt":"1"}}"#),
        ("composer.json", "{}"),
        ("pyproject.toml", ""),
        (".clang-format", ""),
        (".ocamlformat", ""),
        ("Pipfile", "ruff"),
        ("package.json", r#"{"devDependencies":{"prettier":"1"}}"#),
        ("composer.json", r#"{"require-dev":{"laravel/pint":"1"}}"#),
    ],
];

pub(super) async fn compare(mut command: Command, module: &Path) {
    let mut cases = Vec::new();
    let mut expected = Vec::new();
    let entries = vec!["a".into(), "z/".into(), "b".into(), "c/".into()];
    let mut add = |blocks: &[(&str, usize)], names: Option<&[String]>| {
        for (offset, limit) in [
            (None, None),
            (None, Some(1)),
            (Some(0), None),
            (Some(1), Some(2)),
            (Some(2), Some(1)),
            (Some(3), None),
            (Some(-1), None),
            (Some(-3), Some(2)),
            (Some(-9999), Some(4)),
            (Some(99_999), None),
            (Some(99_999), Some(2)),
        ] {
            let mut page = json!({});
            if let Some(start) = offset {
                page["offset"] = json!(start);
            }
            if let Some(count) = limit {
                page["limit"] = json!(count);
            }
            cases.push(json!({"page":page,"blocks":blocks,"directory":names}));
            expected.push(summarize(Range { offset, limit }, blocks, names));
        }
    };
    add(&[], Some(&entries));
    add(&[], None);
    add(&[("\u{feff}one\r\n\r\nthree\n", 1)], None);
    add(&[("one\n\ntwo", 1)], None);
    add(&[("abc\n", 2001)], None);
    add(&[("z\n", 1), ("界", 19_000), ("\nnext\n", 1)], None);
    add(&[("first\n", 1), ("a", 51_200)], None);
    add(&[("a", 51_200), ("\nb\n", 1)], None);
    add(&[("a", 51_201), ("\nb\n", 1)], None);
    add(&[("line\n", 3), ("c", 300_000), ("\nend", 1)], None);
    add(&[("start\n\0binary", 1)], None);
    add(&[("x\n", 1), ("🙂", 2000), ("\n", 1)], None);
    let mut visibility = Vec::new();
    let mut offers = Vec::new();
    for (alias, id) in [
        ("sample", "example"),
        ("sample", "GPT-5"),
        ("gpt-5", "sample"),
        ("gpt-oss", "gpt-6"),
        ("gpt-4o", "sample"),
        ("gpt-5", "gpt-4"),
        ("oss", "gpt-6"),
    ] {
        for full in [true, false] {
            visibility.push(json!({"id":alias,"modelID":id,"fullCodeMode":full}));
            let selected: Vec<_> = [
                Tool::Read,
                Tool::Glob,
                Tool::Grep,
                Tool::Edit,
                Tool::Write,
                Tool::Patch,
            ]
            .into_iter()
            .filter(|t| t.visible_for(alias, id, full))
            .map(Tool::name)
            .collect();
            offers.push(selected);
        }
    }
    let probes = attach_probes(&mut command, module);
    command.arg(module);
    let (status, bytes) = NativeProcess::spawn(command.into())
        .unwrap()
        .capture(
            serde_json::to_vec(&json!({"cases":cases,"visibility":visibility,"projects":PROJECTS}))
                .unwrap(),
            limits(),
        )
        .await
        .unwrap();
    assert!(status.success(), "native file reader");
    let reply: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(reply["offers"], json!(offers));
    compare_formatters(&reply["formatters"], &reply["projects"]);
    if probes {
        compare_probes(&reply["probes"]);
    }
    let observed = reply["results"].as_array().unwrap();
    assert_eq!(observed.len(), cases.len());
    for (index, (actual, expected)) in observed.iter().zip(&expected).enumerate() {
        assert_eq!(
            actual, expected,
            "read case {index}, page {}",
            cases[index]["page"]
        );
    }
}

fn attach_probes(command: &mut Command, module: &Path) -> bool {
    let Some(dir) = std::env::var_os("AGENT_KIT_LIVE_FORMATTERS") else {
        return false;
    };
    let path = module.parent().unwrap().join("probes");
    assert_eq!(Path::new(&dir), path);
    assert_eq!(path.canonicalize().unwrap(), path);
    command.env("AGENT_KIT_LIVE_FORMATTERS", path);
    true
}

fn compare_probes(actual: &Value) {
    use canonic_agent_kit::opencode::tools::formatter::{Project, Requirement};
    let results = actual.as_array().expect("native command probes");
    assert_eq!(results.len(), 4);
    let mut project = Project::default();
    for (row, (name, version, requirement, expected)) in results.iter().zip([
        ("air", "0.7.1", Requirement::Air, true),
        ("air", "0.13.0", Requirement::Air, true),
        ("uv", "0.7.21", Requirement::Uv, false),
        ("uv", "0.14.0", Requirement::Uv, true),
    ]) {
        assert_eq!(row["name"], name);
        assert_eq!(row["version"], version);
        assert_eq!(row["args"], json!(requirement.probe().unwrap()));
        let code = row["exitCode"].as_i64().unwrap();
        project.record_probe(requirement, code == 0, row["first"].as_str().unwrap());
        assert_eq!(
            project.supports(requirement),
            expected,
            "{name} {version} exit {code}"
        );
        assert_eq!(row["enabled"], expected, "{name} {version} resolver");
        println!("formatter {name} {version} exit {code} enabled {expected}");
    }
}

fn compare_formatters(actual: &Value, projects: &Value) {
    use canonic_agent_kit::opencode::{
        config::{Layer, Settings},
        policy::Source,
        tools::formatter::{Formatters, Project},
    };
    let layer = Layer::parse(Source::Global, r#"{"formatter":true}"#).unwrap();
    let settings = Settings::resolve([layer]).unwrap();
    let entries = Formatters::resolve(&settings).unwrap();
    let decisions: Vec<Vec<Value>> = PROJECTS
        .iter()
        .map(|sources| {
            let project = Project::from_ancestors(sources.iter().copied()).unwrap();
            entries
                .entries()
                .iter()
                .filter(|entry| project.supports(entry.requirement))
                .map(|entry| json!([entry.name, entry.requirement.npm_package()]))
                .collect()
        })
        .collect();
    assert_eq!(projects, &json!(decisions));
    let rows = actual.as_array().expect("native formatter registry");
    assert_eq!(entries.entries().len(), rows.len());
    for (entry, row) in entries.entries().iter().zip(rows) {
        assert_eq!(row["name"], entry.name);
        assert_eq!(
            row["extensions"],
            json!(entry.extensions),
            "{} extensions",
            entry.name
        );
        assert_eq!(row["argv"], json!(entry.argv), "{} command", entry.name);
        assert_eq!(
            row["environment"],
            json!(entry.environment),
            "{} environment",
            entry.name
        );
    }
}
