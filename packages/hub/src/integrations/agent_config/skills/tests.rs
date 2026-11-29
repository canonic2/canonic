use super::render::{Budget, Segment, Variables};
use super::*;
use std::sync::atomic::AtomicBool;

fn skill(files: &[(&str, &str)]) -> Skill {
    let bundle = Bundle {
        id: "review".into(),
        local: false,
        files: files
            .iter()
            .map(|(p, v)| {
                (
                    p.to_string(),
                    File {
                        bytes: v.as_bytes().to_vec(),
                        execute_bits: 0,
                    },
                )
            })
            .collect(),
    };
    let mut skill = parse(&bundle).unwrap();
    skill.values = skill
        .manifest
        .variables
        .iter()
        .filter_map(|(k, v)| v.default.clone().map(|v| (k.clone(), v)))
        .collect();
    skill
}

const MANIFEST: &str = "schema_version: 1\nname: review\ndescription: Review changes.\nvariables:\n  paths:\n    type: list(string)\n    default: [beta, alpha]\narguments:\n  items:\n    - name: issue\n      description: Issue to investigate.\n      required: true\nfiles:\n  render:\n    - source: SKILL.md.tftpl\n      destination: SKILL.md\n";

fn rendered(skill: &Skill, text: &str) -> Result<Vec<Segment>> {
    let vars = Variables::from([("values".into(), render::value(&json!(skill.values)))]);
    render::render(
        skill,
        text,
        &vars,
        &mut Budget::new(&AtomicBool::new(false)),
        "SKILL.md.tftpl",
    )
}

fn text(segments: Vec<Segment>) -> String {
    segments
        .into_iter()
        .map(|s| match s {
            Segment::Text(v) => v,
            Segment::Argument(v) => format!("<argument:{v}>"),
        })
        .collect()
}

#[test]
fn markdown_folder_links_require_selected_descendants() {
    for (target, accepted) in [
        ("references/", true),
        ("references", true),
        ("./", true),
        ("reference/", false),
        ("references/missing/", false),
        ("../", false),
    ] {
        let entry = format!(
            "---\nname: review\ndescription: Review changes.\n---\nRead [references]({target}).\n"
        );
        let skill = skill(&[
            ("SKILL.md", &entry),
            ("references/check.md", "Check tests.\n"),
        ]);
        let result = plan::bundle(
            &skill,
            adapters::Adapter::get("codex").unwrap(),
            "codex",
            &Variables::new(),
            &mut Budget::new(&AtomicBool::new(false)),
        );
        assert_eq!(result.is_ok(), accepted, "{target}");
    }
}

#[test]
fn portable_identity_and_paths() {
    assert!(valid_id("review-issue"));
    assert!(!valid_id("Review--Issue"));
    for path in ["../escape", "/root", "a/../b", "CON.txt", "a\\b", "a/"] {
        assert!(safe_path(path).is_err(), "{path}");
    }
    assert!(safe_path("references/checklist.md").is_ok());
}

#[test]
fn empty_entry_bodies_refuse_before_metadata_or_input_contracts_can_fill_them() {
    let header = "---\nname: review\ndescription: Review changes.\n---\n";
    let manifest = "schema_version: 1\nname: review\ndescription: Review changes.\narguments:\n  mode: context\n  items:\n    - name: issue\n      description: Issue to investigate.\n      required: true\n";
    for body in ["", " \t\r\n", "\u{2003}\u{00a0}\n"] {
        for with_manifest in [false, true] {
            let entry = format!("{header}{body}");
            let mut sources = vec![("SKILL.md", entry.as_str())];
            if with_manifest {
                sources.push(("skill.yml", manifest));
            }
            let skill = skill(&sources);
            let result = plan::bundle(
                &skill,
                adapters::Adapter::get("codex").unwrap(),
                "codex",
                &Variables::new(),
                &mut Budget::new(&AtomicBool::new(false)),
            );
            assert!(
                result.is_err(),
                "plain body {body:?}, manifest: {with_manifest}"
            );
        }
    }
    let manifest = format!(
        "{manifest}files:\n  render:\n    - source: SKILL.md.tftpl\n      destination: SKILL.md\n"
    );
    for body in [
        "",
        " \t\n",
        "%{ if false }Instructions%{ endif }",
        "${include(\"custom/empty.tftpl\")}",
    ] {
        let skill = skill(&[
            ("skill.yml", &manifest),
            ("SKILL.md.tftpl", body),
            ("custom/empty.tftpl", "\u{2003}\n"),
        ]);
        let result = plan::bundle(
            &skill,
            adapters::Adapter::get("codex").unwrap(),
            "codex",
            &Variables::new(),
            &mut Budget::new(&AtomicBool::new(false)),
        );
        assert!(result.is_err(), "rendered body {body:?}");
    }
}

#[test]
fn nonempty_entries_can_publish_empty_rendered_supporting_files() {
    let manifest = "schema_version: 1\nname: review\ndescription: Review changes.\nfiles:\n  render:\n    - source: SKILL.md.tftpl\n      destination: SKILL.md\n    - source: references/empty.md.tftpl\n      destination: references/empty.md\n";
    let skill = skill(&[
        ("skill.yml", manifest),
        ("SKILL.md.tftpl", "Review these changes.\n"),
        (
            "references/empty.md.tftpl",
            "%{ if false }Reference%{ endif }",
        ),
    ]);
    let (files, _) = plan::bundle(
        &skill,
        adapters::Adapter::get("codex").unwrap(),
        "codex",
        &Variables::new(),
        &mut Budget::new(&AtomicBool::new(false)),
    )
    .unwrap();
    assert_eq!(files["references/empty.md"].bytes, [] as [u8; 0]);
    assert!(
        std::str::from_utf8(&files["SKILL.md"].bytes)
            .unwrap()
            .contains("Review these changes.")
    );
}

#[test]
fn reserved_sidecar_case_variants_cannot_be_supplied_by_skill_files() {
    let body = "---\nname: review\ndescription: Review changes.\n---\nReview changes.\n";
    let payload = "policy:\n  allow_implicit_invocation: false\n";
    for destination in [
        "agents/openai.yaml",
        "agents/OPENAI.yaml",
        "Agents/openai.yaml",
        "AGENTS/OPENAI.YAML",
        "agents/OpenAI.YaMl",
    ] {
        for mode in [
            "implicit",
            "copy_path",
            "copy_record",
            "render",
            "copy_omitted",
            "render_omitted",
        ] {
            let source = if mode.starts_with("render") {
                "payload.yaml.tftpl"
            } else if mode.starts_with("copy_") && mode != "copy_path" {
                "payload.yaml"
            } else {
                destination
            };
            let files = match mode {
                "copy_path" => format!("files:\n  copy: [{destination}]\n"),
                "copy_record" => format!(
                    "files:\n  copy:\n    - source: {source}\n      destination: {destination}\n"
                ),
                "render" => format!(
                    "files:\n  render:\n    - source: {source}\n      destination: {destination}\n"
                ),
                "copy_omitted" => format!(
                    "files:\n  copy:\n    - source: {source}\n      destination: {destination}\n      when: 'false'\n"
                ),
                "render_omitted" => format!(
                    "files:\n  render:\n    - source: {source}\n      destination: {destination}\n      when: 'false'\n"
                ),
                _ => String::new(),
            };
            let manifest =
                format!("schema_version: 1\nname: review\ndescription: Review changes.\n{files}");
            let sources = if mode == "implicit" {
                vec![("SKILL.md", body), (source, payload)]
            } else {
                vec![
                    ("skill.yml", manifest.as_str()),
                    ("SKILL.md", body),
                    (source, payload),
                ]
            };
            let skill = skill(&sources);
            let result = plan::bundle(
                &skill,
                adapters::Adapter::get("codex").unwrap(),
                "codex",
                &Variables::new(),
                &mut Budget::new(&AtomicBool::new(false)),
            );
            assert!(
                result.is_err(),
                "{mode}: {destination} must remain adapter-owned"
            );
        }
    }
}

#[test]
fn reserved_authoring_output_paths_use_the_same_normalized_identity() {
    for path in [
        "SKILL.YML",
        "Custom/notes.md",
        "references/fragment.TFTPL",
        "references/agents.MD",
        "references/claude.Md",
    ] {
        let mut output = plan::Output::default();
        assert!(
            plan::insert(
                &mut output,
                path,
                File {
                    bytes: b"resource".to_vec(),
                    execute_bits: 0
                },
                "review"
            )
            .is_err(),
            "{path}"
        );
    }
    // An example away from the native control location remains a resource.
    let mut output = plan::Output::default();
    plan::insert(
        &mut output,
        "references/openai.yaml",
        File {
            bytes: b"example".to_vec(),
            execute_bits: 0,
        },
        "review",
    )
    .unwrap();
}

#[test]
fn hcl_directives_lexical_includes_and_symbolic_arguments() {
    let skill = skill(&[
        ("skill.yml", MANIFEST),
        ("SKILL.md.tftpl", "unused"),
        (
            "custom/item.md.tftpl",
            "${upper(path)}: ${arguments.issue}\n",
        ),
    ]);
    let output=rendered(&skill,"%{ for path in sort(values.paths) ~}\n${include(\"custom/item.md.tftpl\")}%{ endfor ~}\n$${literal} %%{literal}").unwrap();
    assert_eq!(
        text(output),
        "ALPHA: <argument:issue>\nBETA: <argument:issue>\n${literal} %{literal}"
    );
}

#[test]
fn nested_templates_object_keys_for_expressions_and_pure_functions() {
    let skill = skill(&[("skill.yml", MANIFEST), ("SKILL.md.tftpl", "unused")]);
    let cases = [
        (
            "${join(\",\", [for p in values.paths : upper(p)])}",
            "BETA,ALPHA",
        ),
        ("${\"prefix-${upper(values.paths[0])}\"}", "prefix-BETA"),
        (
            "${jsonencode({(values.paths[0]) = true})}",
            "{\"beta\":true}",
        ),
        ("${length(\"e\u{301}\")}", "1"),
        ("${join(\",\", split(\"\", \"ab\"))}", "a,b"),
        ("${replace(\"ab12\", \"/[0-9]+/\", \"X\")}", "abX"),
        ("${jsonencode(\"<&>\")}", "\"\\u003c\\u0026\\u003e\""),
        ("${join(\",\", keys({z = 1, a = 2}))}", "a,z"),
        ("${contains(values.paths, \"beta\")}", "true"),
        ("${lower(trimspace(\"  ABC  \"))}", "abc"),
        ("${join(\",\", [true, 2], [\"three\"])}", "true,2,three"),
        ("${join(\",\", [[\"a\"], [\"b\"]]...)}", "a,b"),
    ];
    for (source, expected) in cases {
        assert_eq!(
            text(rendered(&skill, source).unwrap()),
            expected,
            "{source}"
        );
    }
}

#[test]
fn runtime_references_never_enter_value_expressions() {
    let skill = skill(&[
        ("skill.yml", MANIFEST),
        ("SKILL.md.tftpl", "unused"),
        ("custom/cycle.tftpl", "${include(\"custom/cycle.tftpl\")}"),
    ]);
    for source in [
        "${upper(arguments.issue)}",
        "%{ if arguments.issue }bad%{ endif }",
        "${\"nested-${arguments.issue}\"}",
        "${arguments.unknown}",
        "${upper(include(\"custom/cycle.tftpl\"))}",
        "${include(\"../outside.tftpl\")}",
        "${include(\"custom/cycle.tftpl\")}",
        "%{ for values in values.paths }bad%{ endfor }",
        "${file(\"secret\")}",
        "${values.unknown}",
        "%{ if false }%{ if arguments.issue }bad%{ endif }%{ endif }",
    ] {
        assert!(rendered(&skill, source).is_err(), "{source}");
    }
    assert_eq!(
        text(
            rendered(
                &skill,
                "%{ if false }${values.unknown}%{ else }ok%{ endif }"
            )
            .unwrap()
        ),
        "ok"
    );
}

#[test]
fn unicode_output_collisions_and_encoded_markdown_targets_are_checked() {
    let mut output = plan::Output::default();
    let file = File {
        bytes: b"ok".to_vec(),
        execute_bits: 0,
    };
    plan::insert(&mut output, "references/café.md", file.clone(), "review").unwrap();
    assert!(plan::insert(&mut output, "references/cafe\u{301}.md", file, "review").is_err());
    assert_eq!(path_key("Café"), path_key("cafe\u{301}"));
}

#[test]
fn indexed_output_paths_refuse_ancestors_and_descendants_in_either_order() {
    let file = File {
        bytes: b"ok".to_vec(),
        execute_bits: 0,
    };
    for paths in [["Dir/child", "dir"], ["dir", "Dir/child"]] {
        let mut output = plan::Output::default();
        plan::insert(&mut output, paths[0], file.clone(), "review").unwrap();
        assert!(plan::insert(&mut output, paths[1], file.clone(), "review").is_err());
    }
    let mut output = plan::Output::default();
    for n in 0..1024 {
        plan::insert(
            &mut output,
            &format!("references/{n}.txt"),
            file.clone(),
            "review",
        )
        .unwrap();
    }
    plan::insert(&mut output, "reference", file, "review").unwrap();
    assert_eq!(output.files.len(), 1025);
}

#[test]
fn render_limits_cancel_and_refuse_amplification() {
    let skill = skill(&[("skill.yml", MANIFEST), ("SKILL.md.tftpl", "unused")]);
    let stopped = AtomicBool::new(true);
    assert!(
        render::render(
            &skill,
            "hello",
            &Variables::new(),
            &mut Budget::new(&stopped),
            "entry"
        )
        .is_err()
    );
    let deep = format!("${{{}1{}}}", "(".repeat(200), ")".repeat(200));
    assert!(rendered(&skill, &deep).is_err());
    let mut source = "x".to_string();
    for _ in 0..8 {
        source = format!("${{replace(jsonencode({source:?}), \"\", jsonencode({source:?}))}}");
    }
    assert!(rendered(&skill, &source).is_err());
}

#[test]
fn frontmatter_crlf_identity_and_strict_admission() {
    let s = skill(&[(
        "SKILL.md",
        "---\r\nname: review\r\ndescription: Review changes.\r\n---\r\nBody\r\n",
    )]);
    assert_eq!(s.body, "Body\r\n");
    for source in [
        "name: other\ndescription: Bad.",
        "name: review\ndescription: Bad.\nunknown: true",
        "name: review\nname: review\ndescription: Bad.",
    ] {
        let bundle = Bundle {
            id: "review".into(),
            local: false,
            files: BTreeMap::from([(
                "SKILL.md".into(),
                File {
                    bytes: format!("---\n{source}\n---\nbody").into_bytes(),
                    execute_bits: 0,
                },
            )]),
        };
        assert!(parse(&bundle).is_err());
    }
}

#[test]
fn values_layering_and_structural_private_replacements() {
    let s = skill(&[("skill.yml", MANIFEST), ("SKILL.md.tftpl", "unused")]);
    let shared = BTreeMap::from([("review".into(), s.bundle.clone())]);
    let values = BTreeMap::from([(
        "review".into(),
        Values {
            values: BTreeMap::from([("paths".into(), json!(["shared"]))]),
        },
    )]);
    let settings = BTreeMap::from([(
        "review".into(),
        Settings {
            values: BTreeMap::from([("paths".into(), json!(["private"]))]),
            ..Settings::default()
        },
    )]);
    let resolved = resolve(
        &shared,
        &BTreeMap::new(),
        &values,
        &settings,
        &[],
        &["claude".into()],
    )
    .unwrap();
    assert_eq!(resolved["review"].values["paths"], json!(["private"]));
    assert_eq!(inventory(&resolved)[0]["values"], "<private>");
    assert!(
        crate::integrations::agent_config::yaml::parse::<Settings>(b"files: {}", "local").is_err()
    );
    assert!(
        crate::integrations::agent_config::yaml::parse::<Settings>(b"clear: [values]", "local")
            .is_err()
    );
}
