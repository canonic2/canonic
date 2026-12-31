//! Resolution, access and integrity at the skill boundary.
#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    approval::Context,
    config::{Layer, Settings},
    definitions::Effect,
    policy::Source,
    skills::{Index, catalog, roots},
};
use std::fs;

#[test]
fn higher_priority_skill_wins_but_the_body_stays_private_until_approved() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let project = base.join("project");
    let global = base.join("global");
    let global_skills = global.join("skills");
    let local = project.join(".opencode/skills");
    let selected = local.join("team/review");
    fs::create_dir_all(&global_skills).unwrap();
    fs::create_dir_all(selected.join("files/ignored")).unwrap();
    fs::write(
        global_skills.join("review.md"),
        "---\ndescription: old\n---\nold",
    )
    .unwrap();
    fs::write(selected.join("SKILL.md"),"---\nname: Check\ndescription: Inspect\nmetadata:\n  opencode/autoinvoke: true\ndisable-model-invocation: true\n---\n\nprivate\n").unwrap();
    fs::write(selected.join("files/ignored/SKILL.md"), "nested").unwrap();
    fs::write(
        local.join("manual.md"),
        "---\ndescription: manual\ndisable-model-invocation: true\n---\nmanual",
    )
    .unwrap();
    fs::write(
        local.join("blocked.md"),
        "---\ndescription: denied\n---\nprivate",
    )
    .unwrap();
    for i in 0..12 {
        fs::write(selected.join(format!("files/{i}.txt")), "extra").unwrap();
    }
    let roots = roots(&base, &global, [project.as_path()]);
    let index = Index::scan(&roots).unwrap();
    let settings = Settings::with_builtin_roles([Layer::parse(
        Source::System,
        r#"{
        "permissions":[{"action":"skill","resource":"review","effect":"ask"}],
        "policies":[{"action":"skill.use","resource":"blocked","effect":"deny"}]
    }"#,
    )
    .unwrap()])
    .unwrap();
    let ctx = Context {
        settings: &settings,
        home: "/home/acme",
        fallback: Effect::Deny,
    };
    let list = index.advertised(&ctx, "build").unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "Check");
    assert_eq!(list[0].id, "review");
    assert!(!serde_json::to_string(&list).unwrap().contains("private"));
    assert!(index.load("review", &ctx, "build", |_| false).is_err());
    assert!(index.load("blocked", &ctx, "build", |_| panic!()).is_err());
    assert!(index.load("ignored", &ctx, "build", |_| panic!()).is_err());
    let document = index.load("review", &ctx, "build", |_| true).unwrap();
    assert_eq!(document.body, "private");
    assert_eq!(document.base, selected);
    assert_eq!(document.files.len(), 10);
    let manual = index.load("manual", &ctx, "build", |_| panic!()).unwrap();
    assert_eq!(manual.files, Vec::<std::path::PathBuf>::new());
    fs::write(selected.join("SKILL.md"), "altered").unwrap();
    assert!(index.load("review", &ctx, "build", |_| true).is_err());
}

#[test]
fn configured_sources_preserve_precedence_and_directory_manifests_are_terminal() {
    use canonic_agent_kit::opencode::skills::{Discovery, Location, configured};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let direct = root.join("manual");
    fs::create_dir_all(direct.join("nested")).unwrap();
    fs::write(direct.join("SKILL.md"),"---\ndescription: Read\nmetadata:\n  opencode/autoinvoke: 'ON'\ndisable-model-invocation: true\n---\nChosen").unwrap();
    fs::write(
        direct.join("nested/SKILL.md"),
        "---\ndescription: Nested\n---\nHidden",
    )
    .unwrap();
    fs::write(
        direct.join("other.md"),
        "---\ndescription: Other\n---\nOther",
    )
    .unwrap();
    let settings = Settings::with_builtin_roles([Layer::parse(
        Source::Global,
        r#"{"skills":["manual","~/extra","https://example.com/list","manual","skills"]}"#,
    )
    .unwrap()])
    .unwrap();
    let ctx = Context {
        settings: &settings,
        home: root.to_str().unwrap(),
        fallback: Effect::Ask,
    };
    let sources = configured(&settings, std::slice::from_ref(&root), &root, Some(&root)).unwrap();
    assert_eq!(sources.len(), 5);
    for (location, name) in sources.iter().zip(["skill", "skills", "manual", "extra"]) {
        assert!(matches!(location, Location::Directory(path) if path==&root.join(name)));
    }
    assert!(
        matches!(&sources[4], Location::Catalog(url) if url.as_str()=="https://example.com/list/")
    );
    assert!(configured(&settings, &[], &root, None).is_err());
    fs::write(root.join("manual.md"), "---\ndescription: Flat\n---\nOther").unwrap();
    let duplicate = Index::scan_with(std::slice::from_ref(&root), Discovery::OpenCode).unwrap();
    assert_eq!(
        duplicate
            .load("manual", &ctx, "build", |_| true)
            .unwrap()
            .body,
        "Chosen"
    );
    let index = Index::scan_with(&[direct], Discovery::OpenCode).unwrap();
    let list = index.advertised(&ctx, "build").unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "manual");
    assert_eq!(
        index.load("manual", &ctx, "build", |_| true).unwrap().body,
        "Chosen"
    );
    assert!(index.load("nested", &ctx, "build", |_| true).is_err());
}

#[test]
fn catalog_requests_stay_beneath_the_admitted_origin_and_require_one_entry() {
    let parse = |files: &[&str]| {
        catalog::parse(
            &serde_json::json!({"skills":[{"name":"check","version":"2","files":files}]})
                .to_string(),
        )
    };
    for invalid in [
        "../info",
        "https://example.com/text",
        "//other",
        "%2e%2e/escape",
        "SKILL.md",
        "check.md",
        "a\\b",
        "f#other",
    ] {
        assert!(parse(&["SKILL.md", invalid]).is_err());
    }
    assert!(parse(&["readme.txt"]).is_err());
    let list = parse(&["check.md", "files/note.md"]).unwrap();
    let mut requested = Vec::new();
    let files = list[0]
        .fetch(|url, _| {
            requested.push(url.to_owned());
            Ok(b"acme".to_vec())
        })
        .unwrap();
    assert_eq!(requested, ["check/check.md", "check/files/note.md"]);
    assert_eq!(files["files/note.md"], b"acme");
    assert_eq!(list[0].version(), "2");
}

#[cfg(feature = "relay")]
#[test]
fn mcp_file_reads_require_a_reviewed_version_and_verify_bytes_and_identity() {
    use canonic_agent_kit::{
        mcp::{Catalog, Client, Transport},
        opencode::skills::mcp::Manifest,
        relay,
    };
    use serde_json::{Value, json};
    struct Endpoint {
        entry: Value,
        body: Value,
    }
    impl Transport for Endpoint {
        fn request(&mut self, method: &str, _: Value) -> relay::Result<Value> {
            Ok(match method {
                "skills/list" => json!({"skills":[self.entry]}),
                "skills/get" => json!({"skill":self.entry}),
                "resources/read" => json!({"contents":[self.body]}),
                _ => panic!(),
            })
        }
    }
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    let uri = "skill://acme/check/SKILL.md";
    let text = "---\nname: check\ndescription: Inspect\n---\nabc";
    let mut digest = String::from("sha256:");
    for byte in Sha256::digest(text) {
        use std::fmt::Write as _;
        write!(digest, "{byte:02x}").unwrap();
    }
    let manifest = json!({"uri":uri,"frontmatter":{"name":"check","description":"Inspect"},"resources":[
        {"uri":uri,"size":text.len(),"digest":digest}
    ]});
    let settings = Settings::with_builtin_roles([Layer::parse(
        Source::Global,
        r#"{"permissions":[
        {"action":"skill","resource":"*@sha256:*","effect":"ask"}
    ]}"#,
    )
    .unwrap()])
    .unwrap();
    let ctx = Context {
        settings: &settings,
        home: "/home/acme",
        fallback: Effect::Deny,
    };
    let view = Manifest::parse("team", &manifest).unwrap();
    assert_eq!(view.id(), "team:check");
    for (body, valid) in [
        (json!({"uri":uri,"text":text}), true),
        (json!({"uri":uri,"blob":STANDARD.encode(text)}), true),
        (json!({"uri":uri,"text":text.replace("abc","abd")}), false),
        (json!({"uri":"skill://acme/other","text":text}), false),
        (
            json!({"uri":uri,"text":text,"blob":STANDARD.encode(text)}),
            false,
        ),
    ] {
        let mut client = Client::new(Endpoint {
            entry: manifest.clone(),
            body,
        });
        client.refresh(Catalog::Skills).unwrap();
        assert!(
            view.read(&mut client, uri, &ctx, "build", |_| false)
                .is_err()
        );
        let mut asked = false;
        let result = view.read(&mut client, uri, &ctx, "build", |id| {
            asked = true;
            id == view.versioned()
        });
        assert!(asked);
        client.notify("notifications/resources/list_changed");
        assert!(
            view.read(&mut client, uri, &ctx, "build", |_| panic!(
                "stale approval"
            ))
            .is_err()
        );
        if valid {
            assert_eq!(result.unwrap(), text.as_bytes());
        } else {
            assert!(result.is_err());
        }
    }
}
