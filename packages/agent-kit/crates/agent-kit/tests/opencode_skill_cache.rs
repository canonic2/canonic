#![cfg(feature = "opencode")]

use canonic_agent_kit::opencode::{
    approval::Context,
    config::{Layer, Settings},
    definitions::{Effect, Invalid},
    policy::Source as LayerSource,
    skills::{Directory, Index, Source, catalog::Cache},
};
use serde_json::json;

fn settings() -> Settings {
    let rules = json!({"permissions":[{"action":"skill","resource":"manual","effect":"ask"}],
        "policies":[{"action":"skill.use","resource":"hidden","effect":"deny"}]});
    Settings::with_builtin_roles([
        Layer::parse(LayerSource::System, &rules.to_string()).expect("layer")
    ])
    .expect("settings")
}

fn context(settings: &Settings) -> Context<'_> {
    Context {
        settings,
        home: "/home",
        fallback: Effect::Deny,
    }
}

fn catalog(version: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"skills":[
        {"name":"check","version":version,"files":["SKILL.md","files/notes.md"]},
        {"name":"manual","version":"flat","files":["manual.md"]}
    ]}))
    .expect("fixture")
}

fn update(cache: &mut Cache, version: &str) -> Vec<String> {
    let mut seen = Vec::new();
    cache
        .refresh(1024, |url, remaining| {
            assert_eq!(url.host_str(), Some("example.com"));
            seen.push(url.path().to_string());
            let bytes = match url.path() {
                "/approved/index.json" => catalog(version),
                "/approved/check/SKILL.md" => {
                    format!("---\ndescription: Inspect\n---\nbody {version}").into_bytes()
                }
                "/approved/check/files/notes.md" => b"private".to_vec(),
                "/approved/manual/manual.md" => {
                    b"---\ndescription: Explicit\ndisable-model-invocation: true\n---\nmanual"
                        .to_vec()
                }
                _ => panic!("unexpected URL"),
            };
            assert!(bytes.len() as u64 <= remaining);
            Ok(bytes)
        })
        .expect("refresh");
    seen
}

#[test]
fn native_unversioned_sources_can_reuse_files_or_force_fresh_reads() -> Result<(), Invalid> {
    use canonic_agent_kit::opencode::skills::{
        Discovery,
        catalog::{Request, Reuse},
    };
    let mut cache = Cache::new("https://example.com/gallery")?;
    let index = |files: &[&str]| {
        json!({"skills":[{"name":"manual","files":files}]})
            .to_string()
            .into_bytes()
    };
    assert!(
        cache
            .refresh(1024, |_, _| Ok(index(&["SKILL.md"])))
            .is_err()
    );
    let settings = settings();
    let policy = context(&settings);
    for (round, reuse) in [
        (1, Reuse::OpenCode),
        (2, Reuse::OpenCode),
        (3, Reuse::Published),
        (4, Reuse::Never),
    ] {
        let mut visits = Vec::new();
        let mut members = vec!["SKILL.md"];
        if round == 2 || round == 3 {
            members.push("docs/a%20b.txt");
        }
        cache.refresh_with(Discovery::OpenCode,reuse,1024,|url,remaining,request| {
            assert_eq!(url.origin().ascii_serialization(),"https://example.com");
            match request {
                Request::Index => Ok(index(&members)),
                Request::File{skill,version,path} => {
                    assert!(remaining<=1024);
                    assert_eq!(skill,"manual");
                    assert!(version.is_none());
                    assert_eq!(url.path(),format!("/gallery/manual/{path}"));
                    visits.push(path.to_owned());
                    Ok(if path=="SKILL.md" {
                        format!("---\ndescription: Manual\ndisable-model-invocation: 'YeS'\n---\nrevision {round}").into_bytes()
                    } else {
                        vec![1,2]
                    })
                }
            }
        })?;
        assert_eq!(visits.len(), if round == 3 { 2 } else { 1 });
        let mut dir = Directory::default();
        dir.catalog(&cache);
        assert!(dir.advertised(&policy, "build")?.is_empty());
        let item = cache.load("manual", &policy, "build", |_, v| v.is_empty())?;
        let revision = if round == 2 { 1 } else { round };
        assert_eq!(item.body, format!("revision {revision}"));
        assert_eq!(item.sample.len(), members.len() - 1);
    }
    let broken = cache.refresh_with(
        Discovery::OpenCode,
        Reuse::OpenCode,
        1024,
        |_, _, request| match request {
            Request::Index => Ok(index(&["SKILL.md", "extra"])),
            Request::File { .. } => Err(Invalid),
        },
    );
    assert!(broken.is_err());
    assert_eq!(
        cache.load("manual", &policy, "build", |_, _| true)?.body,
        "revision 4"
    );
    Ok(())
}

#[test]
fn native_catalog_paths_are_checked_before_requesting_files() {
    use canonic_agent_kit::opencode::skills::{Discovery, catalog::parse_with};
    let aliases = json!({"skills":[{"name":"test","files":["SKILL.md","x y","x%20y"]}]});
    assert!(parse_with(&aliases.to_string(), Discovery::OpenCode).is_err());
    for file in [
        "../outside",
        "https://other.example.com",
        "x/%2e%2e",
        "file%2Fsub",
        "%252f",
        "file%5cchild",
        "a/#a",
        "x/%00",
        "file?x",
        ".opencode-version",
        "docs//page",
        "C:/file",
        "bad%",
        "#foo",
        "x/%ff",
    ] {
        let body = json!({"skills":[{"name":"test","files":["SKILL.md",file]}]}).to_string();
        assert!(parse_with(&body, Discovery::OpenCode).is_err(), "{file}");
    }
}

#[test]
fn cache_reuses_versions_and_publishes_only_complete_snapshots() {
    let settings = settings();
    let context = context(&settings);
    let mut cache = Cache::new("https://example.com/approved").unwrap();
    assert_eq!(update(&mut cache, "1").len(), 4);
    assert_eq!(update(&mut cache, "1"), ["/approved/index.json"]);
    assert!(
        cache
            .refresh(1024, |url, _| match url.path() {
                "/approved/index.json" => Ok(catalog("2")),
                "/approved/check/SKILL.md" => Ok(b"partial".to_vec()),
                _ => Err(Invalid),
            })
            .is_err()
    );
    let saved = cache
        .load("check", &context, "build", |_, _| panic!())
        .unwrap();
    assert_eq!(saved.body, "body 1");
    assert_eq!(saved.sample, ["files/notes.md"]);
    assert_eq!(saved.file("files/notes.md").unwrap(), b"private");
    assert!(saved.file("../manual/manual.md").is_none());
    assert_eq!(update(&mut cache, "2").len(), 3);
    assert_eq!(
        cache
            .load("check", &context, "build", |_, _| panic!())
            .unwrap()
            .body,
        "body 2"
    );
    assert!(cache.refresh(1, |_, _| Ok(catalog("2"))).is_err());
    let invalid = json!({"skills":[{"name":"check","version":"2","files":["SKILL.md"]}]});
    assert!(
        cache
            .refresh(1024, |_, _| Ok(invalid.to_string().into_bytes()))
            .is_err()
    );
    cache
        .refresh(0, |_, _| Ok(br#"{"skills":[]}"#.to_vec()))
        .unwrap();
    assert!(
        cache
            .load("check", &context, "build", |_, _| panic!())
            .is_err()
    );
}

#[test]
fn explicit_mentions_resolve_the_winning_source_without_prompt_edits_or_body_reads() {
    let settings = settings();
    let context = context(&settings);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().canonicalize().unwrap();
    for name in ["check", "hidden"] {
        std::fs::write(
            path.join(format!("{name}.md")),
            "---\ndescription: Local\n---\nold",
        )
        .unwrap();
    }
    let index = Index::scan(&[path]).unwrap();
    let mut cache = Cache::new("https://example.com/approved/").unwrap();
    update(&mut cache, "1");
    let mut directory = Directory::default();
    directory.local(&index);
    directory.catalog(&cache);
    let list = directory.advertised(&context, "build").unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].description, "Inspect");
    let text = "é @manual, (@check) me@check @check/other @hidden \\@manual @check.";
    let hits = directory.mentions(text, &context, "build").unwrap();
    assert_eq!(
        hits.iter()
            .map(|m| &text[m.range.clone()])
            .collect::<Vec<_>>(),
        ["@manual", "@check", "@check"]
    );
    let Source::Catalog(source) = hits[0].source else {
        panic!("remote")
    };
    assert!(
        source
            .load("manual", &context, "build", |_, _| false)
            .is_err()
    );
    let flat = source
        .load("manual", &context, "build", |item, version| {
            item.id == "manual" && version == "flat"
        })
        .unwrap();
    assert_eq!(flat.sample, Vec::<&str>::new());
    directory.local(&index);
    assert!(matches!(
        directory.select("check", &context, "build"),
        Ok(Some(Source::Local(_)))
    ));
}
