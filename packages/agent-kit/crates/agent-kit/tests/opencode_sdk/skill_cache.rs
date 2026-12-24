use super::{
    inventory::{apply, read},
    *,
};
use canonic_agent_kit::opencode::{
    api::session::Action,
    approval::Context,
    config::Settings,
    definitions::Effect,
    skills::{
        Discovery, Index,
        catalog::{Cache, Reuse},
    },
};
use serde_json::Value;
use std::{collections::BTreeSet, fs};

const BASE: &str = "https://skills.invalid/gallery";
const LOCAL: &str = "acme-local";
const FIXED: &str = "acme-fixed";
const FREE: &str = "acme-plain";

pub(super) fn configure(config: &mut Value, project: &Path) {
    let direct = project.join(LOCAL);
    fs::create_dir(&direct).unwrap();
    fs::write(direct.join("SKILL.md"), "---\nname: Local\ndescription: On disk\nmetadata:\n  opencode/autoinvoke: 'YES'\n---\nLocal instructions.").unwrap();
    config["skills"] = json!([direct, BASE]);
}

fn table(round: u8) -> Value {
    let version = if round == 3 { "two" } else { "one" };
    let mut files = vec!["SKILL.md"];
    if round != 1 {
        files.push("docs/readme.txt");
    }
    json!({
        "/gallery/index.json":{"skills":[
            {"name":FIXED,"version":version,"files":["SKILL.md","assets/guide.txt"]},
            {"name":FREE,"files":files}
        ]},
        "/gallery/acme-fixed/SKILL.md":format!("---\nname: Fixed\ndescription: Version {version}\n---\nUse revision {version}."),
        "/gallery/acme-fixed/assets/guide.txt":version,
        "/gallery/acme-plain/SKILL.md":format!("---\ndescription: Manual\ndisable-model-invocation: 'On'\n---\nManual edition {round}."),
        "/gallery/acme-plain/docs/readme.txt":"Companion"
    })
}

fn refresh(cache: &mut Cache, responses: &Value) -> BTreeSet<String> {
    let mut expected = BTreeSet::new();
    cache
        .refresh_with(Discovery::OpenCode, Reuse::OpenCode, 8192, |url, _, _| {
            assert_eq!(url.host_str(), Some("skills.invalid"));
            let path = url.path();
            expected.insert(path.to_owned());
            let data = responses.get(path).unwrap();
            Ok(data
                .as_str()
                .map_or_else(|| data.to_string().into_bytes(), |s| s.as_bytes().to_vec()))
        })
        .unwrap();
    expected
}

async fn listed(host: &mut Host, location: &Value) -> Vec<Value> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let list = read(host, "skill.list", &json!({"location":location})).await;
            let rows = list["data"].as_array().unwrap();
            if [LOCAL, FIXED, FREE]
                .iter()
                .all(|id| rows.iter().any(|row| row["id"] == *id))
            {
                break rows.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("three test skills")
}

fn check(rows: &[Value], project: &Path, cache: &Cache) {
    let context = Context {
        settings: &Settings::with_builtin_roles([]).unwrap(),
        home: project.to_str().unwrap(),
        fallback: Effect::Ask,
    };
    let root = Index::scan_with(&[project.join(LOCAL)], Discovery::OpenCode).unwrap();
    let local = root.load(LOCAL, &context, "build", |_| true).unwrap();
    let get = |id: &str| rows.iter().find(|row| row["id"] == id).unwrap();
    assert_eq!(get(LOCAL)["autoinvoke"], true);
    assert_eq!(get(LOCAL)["content"].as_str().unwrap().trim(), local.body);
    assert_eq!(get(FREE)["autoinvoke"], false);
    for id in [FIXED, FREE] {
        let skill = cache.load(id, &context, "build", |_, _| true).unwrap();
        assert_eq!(get(id)["content"].as_str().unwrap().trim(), skill.body);
        let manifest = Path::new(get(id)["path"].as_str().unwrap());
        let directory = manifest.parent().unwrap();
        assert!(directory.starts_with(project.parent().unwrap().join("XDG_CACHE_HOME")));
        for name in &skill.sample {
            assert_eq!(
                fs::read(directory.join(name)).unwrap(),
                skill.file(name).unwrap()
            );
        }
    }
}

pub(super) async fn restart(
    command: impl Fn() -> Command,
    module: &Path,
    mode: Mode<'_>,
    project: &Path,
    root: &Path,
) {
    let mut cache = Cache::new(BASE).unwrap();
    let location = json!({"directory":project});
    for round in 1..=3 {
        let responses = table(round);
        let expected = refresh(&mut cache, &responses);
        let log = root.join("skills.log");
        fs::write(&log, "").unwrap();
        fs::write(root.join("skills.json"), responses.to_string()).unwrap();
        let mut host = Host::open(command(), module, mode, 2, limits())
            .await
            .unwrap();
        let rows = listed(&mut host, &location).await;
        check(&rows, project, &cache);
        if round == 3 {
            let session = read(
                &mut host,
                "session.create",
                &json!({"location":location,"title":"skills"}),
            )
            .await;
            let id = session["id"].as_str().unwrap();
            apply(&mut host, id, Action::ActivateSkill(FREE, false)).await;
            let page = read(&mut host, "session.context", &json!({"sessionID":id})).await;
            assert!(page.as_array().unwrap().iter().any(|v| v["type"] == "skill"
                && v["skill"] == FREE
                && v["text"].as_str().unwrap().contains("Manual edition 1.")));
        }
        host.close().await.unwrap();
        let calls = fs::read_to_string(&log).unwrap();
        let seen: BTreeSet<_> = calls.lines().map(str::to_owned).collect();
        assert_eq!(seen, expected, "round {round}");
    }
}
