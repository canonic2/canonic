use canonic_agent_kit_skills::{
    Adapter, Arguments, Extension, Invocation, Metadata, Output, Scope, Segment, destination,
};
use std::{collections::BTreeMap, path::Path};

#[test]
fn native_substitution_preserves_literals_and_rejects_unsupported_hosts() {
    let skill = Metadata {
        name: "notes",
        description: "Write notes.",
        license: None,
        compatibility: None,
        metadata: &BTreeMap::new(),
        invocation: &Invocation::default(),
        arguments: &Arguments::default(),
        extensions: &BTreeMap::new(),
    };
    let segments = vec![
        Segment::Text("Literal $ARGUMENTS and input ".into()),
        Segment::Argument("all".into()),
    ];
    let claude = Adapter::get("claude").unwrap();
    let rendered = claude
        .segments(&skill, segments.clone(), true, "SKILL.md")
        .unwrap();
    assert_eq!(rendered, r"Literal \$ARGUMENTS and input $ARGUMENTS");
    assert!(
        Adapter::Codex
            .segments(&skill, segments, true, "SKILL.md")
            .is_err()
    );
}

#[test]
fn package_destinations_use_the_host_directory_and_refuse_escaping_bindings() {
    let root = Path::new("project");
    let homes = BTreeMap::new();
    let target = |binding| {
        destination(
            Adapter::Codex,
            root,
            Scope::Project,
            "codex",
            &homes,
            Some(binding),
        )
    };
    assert_eq!(
        target("module").unwrap(),
        root.join("module/.agents/skills")
    );
    assert!(target("../sibling").is_err());
}

#[test]
fn codex_interface_and_invocation_policy_share_one_sidecar() {
    let skill = Metadata {
        name: "notes",
        description: "Write notes.",
        license: None,
        compatibility: None,
        metadata: &BTreeMap::new(),
        invocation: &Invocation {
            automatic: false,
            user: true,
        },
        arguments: &Arguments::default(),
        extensions: &BTreeMap::from([(
            "codex".into(),
            Extension {
                required: true,
                metadata: BTreeMap::from([(
                    "interface".into(),
                    serde_json::json!({"display_name": "Notes"}),
                )]),
            },
        )]),
    };
    let mut files = Output::default();
    Adapter::Codex
        .metadata(&skill, "codex", &mut files, &mut Vec::new())
        .unwrap();
    let bytes = &files.files["agents/openai.yaml"].bytes;
    let sidecar: serde_json::Value =
        serde_saphyr::from_str(std::str::from_utf8(bytes).unwrap()).unwrap();
    assert_eq!(sidecar["interface"]["display_name"], "Notes");
    assert_eq!(sidecar["policy"]["allow_implicit_invocation"], false);
}
