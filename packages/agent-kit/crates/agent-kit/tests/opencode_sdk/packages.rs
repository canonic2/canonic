//! A local Git package resolved by the SDK's normal package manager.
//! The disposable host permits only file transport to the adjacent fixture.
use super::{inventory::read, *};
use canonic_agent_kit::opencode::{
    api::remote::Package,
    config::Settings,
    plugins::package::{Target as Source, Updates},
    sdk::directory::Reply,
};
use serde_json::Value;
use std::fs;

pub(super) const SPEC: &str = "fixture-extension@git+https://example.invalid/reference.git";
const ORIGIN: &str = "https://example.invalid/reference.git";
pub(super) const TAGS: &[&str] = &[
    "install",
    "git",
    "clone",
    "ls-remote",
    "tar",
    "transport",
    "not allowed",
    "denied",
    "not found",
    "module",
    "resolve",
    "resolution",
    "resolveerror",
    "loaderror",
    "cause",
    "reasons",
    "failed",
    "import",
    "find package",
    "staging",
    "opencode",
    "file:",
    "reference-source",
    "fixture-extension",
    "server.js",
    "unexpected",
    "unknown",
    "not exported",
    "entrypoint",
    "package",
    "missing",
    "registry",
    "enoent",
    "eperm",
    "eacces",
    "eexist",
    "einval",
    "enotdir",
    "eisdir",
    "enotfound",
    "unsupported",
    "not supported",
    "permission",
    "version",
    "invalid",
    "policy",
    "cannot find",
    "arborist",
    "pacote",
    "not a function",
    "not an object",
    "undefined",
    "unsupported url",
    "empty",
    "reify",
    "fatal",
    "exit code",
    "spawn",
    "cache",
    "lock",
    "syntaxerror",
    "typeerror",
    "referenceerror",
    "bun",
    "network",
    "ssh",
    "timeout",
    "not implemented",
    "integrity",
    "not a repository",
    "unrecognized",
    "remote ref",
];

fn publish(root: &Path, git: &impl Fn() -> Command, tag: &str) -> String {
    let source = root.join("reference-source");
    let run = |args: &[&str]| {
        let output = git()
            .current_dir(&source)
            .args([
                "-c",
                "user.name=Example",
                "-c",
                "user.email=fixture@example.com",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "create plugin revision");
        output.stdout
    };
    fs::write(
        source.join("package.json"),
        json!({
            "name":"fixture-extension","version":format!("1.0.{tag}"),"type":"module",
        "exports":{"./server":"./server.js","./rpc":"./rpc.js"}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        source.join("server.js"),
        format!("export default {{id:'local-build-{tag}',async setup() {{}}}}"),
    )
    .unwrap();
    fs::write(source.join("rpc.js"), "export default {}").unwrap();
    run(&["add", "package.json", "server.js", "rpc.js"]);
    run(&["commit", "-m", "publish fixture"]);
    String::from_utf8(run(&["rev-parse", "HEAD"]))
        .unwrap()
        .trim()
        .to_owned()
}

async fn loaded(host: &mut Host, root: &Path, location: &Value, id: &str, revision: &str) {
    let args = json!({"location":location});
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let list = read(host, "plugin.list", &args).await;
            assert!(list["location"] == *location);
            for row in list["data"].as_array().unwrap() {
                if row["source"]["target"] != SPEC {
                    continue;
                }
                if row["state"]["status"] == "failed" {
                    let report = fs::read_to_string(root.join("HOME/install-diagnostic"))
                        .unwrap_or_default();
                    let tags: Vec<_> = report.split('|').filter(|tag| TAGS.contains(tag)).collect();
                    panic!("fixture install {id} failed, categories {tags:?}");
                }
                if row["id"] == id && row["state"]["status"] == "active" {
                    assert!(
                        row["source"]["type"] == "package" && row["source"]["version"] == revision,
                        "wrong Git revision"
                    );
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
    })
    .await
    .expect("active package revision")
}

pub(super) async fn update(
    command: impl Fn() -> Command,
    module: &Path,
    mode: Mode<'_>,
    project: &Path,
    root: &Path,
    git: impl Fn() -> Command,
) {
    let location = json!({"directory":project});
    let expected = project.to_str().unwrap();
    let (name, target) = Source::named_git(SPEC).unwrap();
    assert_eq!(name, "fixture-extension");
    assert_eq!(target.updates(|_| panic!()).unwrap(), Updates::Manual);
    let Source::Git { repository, .. } = target else {
        panic!()
    };
    assert_eq!(repository.url(), ORIGIN);
    let old = publish(root, &git, "1");
    // npm's Git subprocess may use HOME for its global configuration.
    // Keep the exact test-only URL mapping with either lookup path.
    fs::copy(root.join("reference.config"), root.join("HOME/.gitconfig")).unwrap();
    let mut client = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    loaded(&mut client, root, &location, "local-build-1", &old).await;
    let lookups = client.directories();
    let info = read(&mut client, "location.get", &json!({"location":location})).await;
    let scope = lookups.bind(expected, info).unwrap();
    let new = publish(root, &git, "2");
    assert_ne!(old, new);
    let inventory = read(
        &mut client,
        "plugin.check",
        &json!({"location":location,"target":SPEC}),
    )
    .await;
    assert!(inventory["location"] == location);
    let rows = inventory["data"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|p| p["id"] == "local-build-1" && p["source"]["version"] == old)
    );
    let settings = Settings::resolve([]).unwrap();
    let packages = [Package {
        configured: SPEC,
        resolved: repository.url(),
    }];
    let ticket = scope
        .update_plugins(
            &mut client,
            &inventory,
            &packages,
            settings.policies(),
            |targets| matches!(targets,[item] if item.configured==SPEC && item.resolved==ORIGIN),
            &Headers::new(),
        )
        .await
        .unwrap();
    assert!(result(&mut client, &ticket).await == Poll::Complete(Output::Undefined));
    assert!(
        scope
            .start(
                &mut client,
                "plugin.list",
                Input::Omitted,
                &Headers::new(),
                Reply::Data
            )
            .await
            .is_err()
    );
    loaded(&mut client, root, &location, "local-build-2", &new).await;
    client.close().await.unwrap();
    let mut restored = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    loaded(&mut restored, root, &location, "local-build-2", &new).await;
    restored.close().await.unwrap();
}
