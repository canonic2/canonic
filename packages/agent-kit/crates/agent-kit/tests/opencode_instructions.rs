#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    config::{Layer, Settings},
    definitions::Invalid,
    instructions::{Document, Read, Reader, Refresh, Roots, Sections, Source, State},
    policy::Source as Origin,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Default)]
struct Files {
    links: BTreeMap<PathBuf, PathBuf>,
    text: BTreeMap<Source, String>,
    unavailable: BTreeSet<Source>,
    denied: BTreeSet<Source>,
    visits: Vec<Source>,
    matches: BTreeMap<PathBuf, Vec<PathBuf>>,
}

impl canonic_agent_kit::opencode::instructions::Local for Files {
    fn resolve(&mut self, input: &Path) -> Result<PathBuf, Invalid> {
        if self.denied.contains(&Source::File(input.to_owned())) {
            return Err(Invalid);
        }
        for parent in input.ancestors() {
            if let Some(target) = self.links.get(parent) {
                return Ok(target.join(input.strip_prefix(parent).map_err(|_| Invalid)?));
            }
        }
        Ok(input.to_owned())
    }
}

impl Reader for Files {
    fn expand(&mut self, pattern: &Path) -> Result<Vec<PathBuf>, Invalid> {
        Ok(self.matches.get(pattern).cloned().unwrap_or_default())
    }

    fn read(&mut self, source: &Source, timeout: Option<Duration>) -> Result<Read, Invalid> {
        if matches!(source, Source::Remote(_)) {
            assert_eq!(timeout, Some(Duration::from_secs(5)));
        } else {
            assert!(timeout.is_none());
        }
        self.visits.push(source.clone());
        if self.denied.contains(source) {
            return Err(Invalid);
        }
        if self.unavailable.contains(source) {
            return Ok(Read::Unavailable);
        }
        Ok(self
            .text
            .get(source)
            .map_or(Read::Missing, |body| Read::Text(body.clone())))
    }
}

fn path(relative: &str) -> PathBuf {
    let root = if cfg!(windows) { "C:/" } else { "/" };
    Path::new(root).join(relative)
}

fn file(relative: &str) -> Source {
    Source::File(path(relative))
}

fn config() -> Settings {
    let project = json!({"instructions":["https://example.com/guide","notes/*.md","~/global.md"]});
    let base = json!({"instructions":["policy.md"]});
    Settings::resolve([
        Layer::parse(Origin::Project(0), &project.to_string()).expect("project"),
        Layer::parse(Origin::Global, &base.to_string()).expect("global"),
    ])
    .expect("settings")
}

fn bodies(items: &[Document]) -> Vec<&str> {
    items.iter().map(|doc| doc.body.as_str()).collect()
}

fn populate(data: &mut Files, docs: &[(&str, &str)]) {
    for (name, text) in docs {
        data.text.insert(file(name), (*text).into());
    }
}

#[test]
fn discovery_selects_independent_sources_and_respects_overlapping_global_paths() {
    use canonic_agent_kit::opencode::instructions::Discovery;
    let mut reader = Files::default();
    populate(
        &mut reader,
        &[
            ("home/AGENTS.md", "global"),
            ("home/policy.md", "shared"),
            ("home/repo/CLAUDE.md", "fallback"),
            ("home/repo/policy.md", "project"),
            ("home/global.md", "explicit"),
        ],
    );
    let home = path("home");
    let workspace = path("home/repo");
    let roots = Roots {
        global: Some(&home),
        home: Some(&home),
        workspace: &workspace,
        project: &workspace,
    };
    for (global, project, claude, expected) in [
        (true, false, false, vec!["global", "shared", "explicit"]),
        (false, true, true, vec!["fallback", "project", "explicit"]),
        (false, true, false, vec!["project", "explicit"]),
        (false, false, false, vec!["explicit"]),
    ] {
        let discovery = Discovery {
            global,
            project,
            claude,
        };
        let plan = roots.plan_with(&config(), discovery, &mut reader).unwrap();
        assert_eq!(
            plan.paths().contains(home.join("AGENTS.md").as_path()),
            global
        );
        let mut state = State::default();
        let update = state
            .refresh(&plan, Refresh::Configuration, &mut reader)
            .unwrap();
        assert_eq!(bodies(update.documents()), expected);
    }
}

#[test]
fn watcher_serializes_bursts_retries_denials_and_keeps_remote_reads_on_configuration() {
    use canonic_agent_kit::opencode::instructions::{
        Discovery,
        watch::{DEBOUNCE, Watch},
    };
    let at = Duration::from_millis;
    let root = path("work");
    let home = path("home");
    let roots = Roots {
        global: None,
        home: Some(&home),
        project: &root,
        workspace: &root,
    };
    let remote = Source::Remote("https://example.com/guide".into());
    let mut reader = Files::default();
    populate(&mut reader, &[("work/CLAUDE.md", "fallback")]);
    reader.text.insert(remote.clone(), "cached".into());
    let settings = config();
    let watch_path = root.join("AGENTS.md");
    let glob = root.join("notes/new.md");
    let mut watch = Watch::new(
        roots,
        &settings,
        Discovery::opencode(),
        DEBOUNCE,
        State::default(),
    );
    let scan = watch.scan(at(0), &mut reader).unwrap().unwrap();
    assert!(scan.plan().paths().contains(watch_path.as_path()));
    assert_eq!(bodies(scan.update().documents()), ["fallback", "cached"]);
    scan.commit();
    reader.text.insert(remote.clone(), "reloaded".into());
    reader.visits.clear();
    assert!(!watch.notify(&glob, at(10)));
    assert!(watch.notify(&watch_path, at(20)));
    assert!(watch.notify(&root.join("CLAUDE.md"), at(50)));
    assert!(watch.notify(&watch_path, at(40)));
    assert_eq!(watch.deadline(), Some(at(150)));
    assert!(watch.scan(at(149), &mut reader).unwrap().is_none());
    assert_eq!(reader.visits, [] as [Source; 0]);
    reader.denied.insert(file("work/AGENTS.md"));
    assert!(watch.scan(at(150), &mut reader).is_err());
    reader.denied.clear();
    reader
        .matches
        .insert(root.join("notes/*.md"), vec![glob.clone()]);
    populate(
        &mut reader,
        &[("work/AGENTS.md", "latest"), ("work/notes/new.md", "note")],
    );
    {
        let scan = watch.scan(at(151), &mut reader).unwrap().unwrap();
        assert_eq!(
            bodies(scan.update().documents()),
            ["latest", "cached", "note"]
        );
    }
    assert!(!watch.notify(&glob, at(152)));
    let retry = watch.scan(at(153), &mut reader).unwrap().unwrap();
    assert_eq!(bodies(retry.update().previous()), ["fallback", "cached"]);
    retry.commit();
    assert!(!reader.visits.contains(&remote));
    assert_eq!(watch.deadline(), None);
    assert!(watch.notify(&glob, at(154)));
    watch.configure(&settings, Discovery::opencode());
    assert!(watch.notify(&watch_path, at(155)));
    let scan = watch.scan(at(155), &mut reader).unwrap().unwrap();
    assert_eq!(
        bodies(scan.update().documents()),
        ["latest", "reloaded", "note"]
    );
    scan.commit();
    assert!(reader.visits.contains(&remote));
}

#[test]
fn combine_global_nearest_first_and_all_configured_entries_then_apply_host_order() {
    let mut reader = Files::default();
    populate(
        &mut reader,
        &[
            ("home/.claude/CLAUDE.md", "global"),
            ("home/repo/sub/AGENTS.md", "nearest"),
            ("home/repo/sub/CLAUDE.md", "ignored"),
            ("home/repo/CLAUDE.md", "parent"),
            ("home/AGENTS.md", "home"),
            ("home/repo/sub/policy.md", "first"),
            ("home/repo/policy.md", "second"),
            ("home/repo/notes/z.md", "Z"),
            ("home/repo/notes/a.md", "A"),
            ("home/global.md", "custom"),
        ],
    );
    reader.text.insert(
        Source::Remote("https://example.com/guide".into()),
        "remote".into(),
    );
    reader.matches.insert(
        path("home/repo/notes/*.md"),
        vec![path("home/repo/notes/z.md"), path("home/repo/notes/a.md")],
    );
    let config_dir = path("config");
    let home = path("home");
    let roots = Roots {
        global: Some(&config_dir),
        workspace: &path("home/repo/sub"),
        project: &path("home/repo"),
        home: Some(&home),
    };
    let plan = roots.plan(&config(), &mut reader).unwrap();
    let mut state = State::default();
    let update = state
        .refresh(&plan, Refresh::Configuration, &mut reader)
        .unwrap();
    assert!(update.initial() && update.changed());
    assert!(!reader.visits.contains(&file("home/repo/sub/CLAUDE.md")));
    let sections = Sections {
        system: Some("base"),
        code_mode: Some("code"),
        tools: &["tool"],
        ambient: update.documents(),
        environment: &["time"],
        session: &["added"],
    };
    assert_eq!(
        sections.ordered().collect::<Vec<_>>(),
        [
            "base", "code", "tool", "global", "nearest", "parent", "home", "first", "second",
            "remote", "A", "Z", "custom", "time", "added"
        ]
    );
    update.commit();
}

#[test]
fn recovery_distinguishes_removal_failure_and_denial_without_acknowledging_lost_updates() {
    let root = path("repo");
    let roots = Roots {
        project: &root,
        workspace: &root,
        home: None,
        global: None,
    };
    let mut reader = Files::default();
    let key = file("repo/AGENTS.md");
    reader.text.insert(key.clone(), "old".into());
    let plan = roots
        .plan(&Settings::resolve([]).unwrap(), &mut reader)
        .unwrap();
    let mut state = State::default();
    assert!(
        state
            .refresh(&plan, Refresh::BeforeTurn, &mut reader)
            .is_err()
    );
    state
        .refresh(&plan, Refresh::Configuration, &mut reader)
        .unwrap()
        .commit();
    reader.unavailable.insert(key.clone());
    assert!(
        !state
            .refresh(&plan, Refresh::BeforeTurn, &mut reader)
            .unwrap()
            .changed()
    );
    reader.denied.insert(key.clone());
    assert!(
        state
            .refresh(&plan, Refresh::BeforeTurn, &mut reader)
            .is_err()
    );
    reader.denied.clear();
    reader.unavailable.clear();
    reader.text.insert(key, "edited".into());
    let proposal = state
        .refresh(&plan, Refresh::BeforeTurn, &mut reader)
        .unwrap();
    assert_eq!(bodies(proposal.previous()), ["old"]);
    assert_eq!(bodies(proposal.documents()), ["edited"]);
    reader.text.clear();
    let deletion = state
        .refresh(&plan, Refresh::BeforeTurn, &mut reader)
        .unwrap();
    assert_eq!(bodies(deletion.previous()), ["old"]);
    assert!(deletion.changed() && deletion.documents().is_empty());
    deletion.commit();
    assert!(
        !state
            .refresh(&plan, Refresh::BeforeTurn, &mut reader)
            .unwrap()
            .changed()
    );
}

#[test]
fn remote_and_glob_refresh_follows_configuration_and_move_keeps_the_previous_snapshot() {
    let home = path("home");
    let mut reader = Files::default();
    let remote = Source::Remote("https://example.com/guide".into());
    reader.text.insert(remote.clone(), "first".into());
    let root = path("work");
    let roots = Roots {
        global: None,
        workspace: &root,
        project: &root,
        home: Some(&home),
    };
    populate(
        &mut reader,
        &[
            ("work/AGENTS.md", "here"),
            ("AGENTS.md", "outside"),
            ("other/AGENTS.md", "moved"),
        ],
    );
    let plan = roots.plan(&config(), &mut reader).unwrap();
    let mut state = State::default();
    let initial = state
        .refresh(&plan, Refresh::Configuration, &mut reader)
        .unwrap();
    assert_eq!(bodies(initial.documents()), ["here", "first"]);
    initial.commit();
    reader.text.insert(remote.clone(), "second".into());
    reader
        .text
        .insert(file("work/notes/new.md"), "added".into());
    reader
        .matches
        .insert(path("work/notes/*.md"), vec![path("work/notes/new.md")]);
    assert!(
        !state
            .refresh(&plan, Refresh::BeforeTurn, &mut reader)
            .unwrap()
            .changed()
    );
    let next = roots.plan(&config(), &mut reader).unwrap();
    assert!(
        state
            .refresh(&next, Refresh::BeforeTurn, &mut reader)
            .is_err()
    );
    let reload = state
        .refresh(&next, Refresh::Configuration, &mut reader)
        .unwrap();
    assert_eq!(bodies(reload.documents()), ["here", "second", "added"]);
    let mut restored = State::restore(reload.documents().to_vec()).unwrap();
    reader.unavailable.insert(remote);
    let other = path("other");
    let destination = Roots {
        workspace: &other,
        project: &other,
        ..roots
    };
    let moved = destination.plan(&config(), &mut reader).unwrap();
    let pending = restored
        .refresh(&moved, Refresh::Configuration, &mut reader)
        .unwrap();
    assert!(!pending.initial() && pending.changed());
    assert_eq!(bodies(pending.documents()), ["moved", "second"]);
    pending.commit();
    restored.revert();
    let reset = restored
        .refresh(&moved, Refresh::Configuration, &mut reader)
        .unwrap();
    assert!(reset.initial());
    assert_eq!(bodies(reset.documents()), ["moved"]);
}

#[test]
fn nested_guidance_follows_visible_history_and_stops_before_the_workspace() {
    let root = path("workspace");
    let roots = Roots {
        global: None,
        workspace: &root,
        project: &root,
        home: None,
    };
    let mut reader = Files::default();
    populate(
        &mut reader,
        &[
            ("workspace/AGENTS.md", "root"),
            ("workspace/u/AGENTS.md", "parent"),
            ("workspace/u/v/AGENTS.md", "nested"),
        ],
    );
    let area = path("workspace/u/v");
    let mut history = BTreeSet::new();
    let nested = roots.nested(&area, &history, &mut reader).unwrap();
    assert_eq!(bodies(&nested), ["nested", "parent"]);
    history.extend(nested.into_iter().map(|doc| doc.source));
    assert_eq!(
        bodies(&roots.nested(&area, &history, &mut reader).unwrap()),
        Vec::<&str>::new()
    );
    history.remove(&file("workspace/u/AGENTS.md"));
    assert_eq!(
        bodies(&roots.nested(&area, &history, &mut reader).unwrap()),
        ["parent"]
    );
    for name in ["outside", "workspace/u/../v"] {
        assert!(roots.nested(&path(name), &history, &mut reader).is_err());
    }
}

#[test]
fn file_reads_respect_precedence_and_never_reinject_the_first_guide() -> Result<(), Invalid> {
    use canonic_agent_kit::opencode::instructions::{Target, history};
    let root = path("workspace");
    let roots = Roots {
        workspace: &root,
        project: &root,
        home: None,
        global: None,
    };
    let mut reader = Files::default();
    let mut seen = BTreeSet::new();
    populate(
        &mut reader,
        &[
            ("workspace/AGENTS.md", "root"),
            ("workspace/a/AGENTS.md", "a"),
            ("workspace/a/b/CLAUDE.md", "b"),
            ("workspace/a/b/c/AGENTS.md", "c"),
            ("workspace/a/b/c/CLAUDE.md", "fallback"),
        ],
    );
    let primary = path("workspace/a/b/c/AGENTS.md");
    let names = ["AGENTS.md", "CLAUDE.md"];
    let docs = roots.after_read(Target::File(&primary), &names, &seen, &mut reader)?;
    assert_eq!(bodies(&docs), ["b", "a"]);
    let wire = history::files(&docs)?.ok_or(Invalid)?;
    let source = Path::new(wire[0]["path"].as_str().ok_or(Invalid)?);
    assert_eq!(source, path("workspace/a/b/CLAUDE.md"));
    assert_eq!(wire[1]["content"], "a");
    assert!(history::files(&[])?.is_none());
    seen.extend(docs.into_iter().map(|d| d.source));
    let target = path("workspace/a/b/c/items");
    reader
        .text
        .insert(file("workspace/a/b/AGENTS.md"), "preferred".into());
    reader.text.insert(
        file("workspace/a/b/c/AGENTS.md"),
        "x".repeat(512 * 1024 + 1),
    );
    let docs = roots.after_read(Target::Directory(&target), &names, &seen, &mut reader)?;
    assert_eq!(bodies(&docs), ["fallback", "preferred"]);
    reader.unavailable.insert(file("workspace/a/b/c/AGENTS.md"));
    let docs = roots.after_read(Target::Directory(&target), &names, &seen, &mut reader)?;
    assert_eq!(bodies(&docs), ["preferred"]);
    for filename in ["../other", "x/y", "..", "x\\y", "bad:stream"] {
        assert!(
            roots
                .after_read(Target::File(&target), &[filename], &seen, &mut reader)
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn linked_workspace_preserves_nested_aliases_and_deduplicates_visible_guides() -> Result<(), Invalid>
{
    use canonic_agent_kit::opencode::instructions::Target;
    let mut reader = Files::default();
    reader.links.extend([
        (path("workspace"), path("physical")),
        (path("physical/a/link"), path("outside/target")),
        (
            path("physical/a/link/b/AGENTS.md"),
            path("outside/target/AGENTS.md"),
        ),
        (path("physical/a/root"), path("physical")),
    ]);
    populate(
        &mut reader,
        &[
            ("physical/a/link/b/AGENTS.md", "deep"),
            ("physical/a/link/AGENTS.md", "alias"),
            ("physical/a/link/CLAUDE.md", "fallback"),
            ("physical/a/AGENTS.md", "parent"),
            ("physical/AGENTS.md", "base"),
            ("outside/AGENTS.md", "outside"),
        ],
    );
    let base = path("workspace");
    let roots = Roots {
        workspace: &base,
        project: &base,
        home: None,
        global: None,
    };
    let file_path = path("workspace/a/link/b/item");
    let target = Target::File(&file_path);
    let names = ["AGENTS.md", "CLAUDE.md"];
    let mut seen = BTreeSet::new();
    let docs = roots.nearby(&base, target, &names, &seen, &mut reader)?;
    assert_eq!(bodies(&docs), ["deep", "parent"]);
    assert_eq!(docs[0].source, file("physical/a/link/b/AGENTS.md"));
    assert!(!reader.visits.contains(&file("outside/AGENTS.md")));
    seen.insert(file("outside/target/AGENTS.md"));
    let docs = roots.nearby(&base, target, &names, &seen, &mut reader)?;
    assert_eq!(bodies(&docs), ["parent"]);
    reader.visits.clear();
    let back = path("workspace/a/root");
    assert!(
        roots
            .nearby(&base, Target::Directory(&back), &names, &seen, &mut reader)?
            .is_empty()
    );
    assert_eq!(reader.visits, Vec::<Source>::new());
    reader.denied.insert(file("physical/a/link"));
    assert!(
        roots
            .nearby(&base, target, &names, &seen, &mut reader)
            .is_err()
    );
    Ok(())
}

#[test]
fn deepest_working_directory_wins_and_unapproved_paths_are_rejected() -> Result<(), Invalid> {
    use canonic_agent_kit::opencode::instructions::Target;
    let mut reader = Files::default();
    reader.links.insert(path("work/cwd"), path("mounted"));
    populate(
        &mut reader,
        &[
            ("mounted/sub/AGENTS.md", "sub"),
            ("mounted/AGENTS.md", "cwd"),
        ],
    );
    let base = path("work");
    let roots = Roots {
        workspace: &base,
        project: &base,
        home: None,
        global: None,
    };
    let cwd = base.join("cwd");
    let names = ["AGENTS.md"];
    let seen = BTreeSet::new();
    let docs = roots.nearby(
        &cwd,
        Target::Directory(&cwd.join("sub")),
        &names,
        &seen,
        &mut reader,
    )?;
    assert_eq!(bodies(&docs), ["sub"]);
    assert_eq!(reader.visits, [file("mounted/sub/AGENTS.md")]);
    for invalid in [path("sibling"), base.join("../other")] {
        assert!(
            roots
                .nearby(
                    &cwd,
                    Target::Directory(&invalid),
                    &names,
                    &seen,
                    &mut reader
                )
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn reject_invalid_layers_and_expansion_beyond_the_pattern_root() {
    let invalid = Layer::parse(Origin::Global, r#"{"instructions":[1]}"#).unwrap();
    assert!(Settings::resolve([invalid]).is_err());
    let home = path("home");
    let root = path("project");
    let roots = Roots {
        global: None,
        workspace: &root,
        project: &root,
        home: Some(&home),
    };
    let mut reader = Files::default();
    reader
        .matches
        .insert(path("project/notes/*.md"), vec![path("escape.md")]);
    assert!(roots.plan(&config(), &mut reader).is_err());
    assert_eq!(reader.visits, Vec::<Source>::new());
    let first = Layer::parse(Origin::Global, r#"{"plugins":["*","-a.*"]}"#).unwrap();
    let second = Layer::parse(
        Origin::Hidden(0),
        r#"{"plugins":["a.one",{"package":"./tools"}]}"#,
    )
    .unwrap();
    let settings = Settings::resolve([second, first]).unwrap();
    let plugins = settings.plugin_entries().collect::<Vec<_>>();
    assert_eq!(plugins.len(), 4);
    assert_eq!(plugins[0], (Origin::Global, &json!("*")));
    assert_eq!(
        plugins[3],
        (Origin::Hidden(0), &json!({"package":"./tools"}))
    );
}
