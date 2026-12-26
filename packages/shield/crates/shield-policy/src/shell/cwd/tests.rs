//! Effective directory outcomes use real request-owned filesystem observations.
use crate::{
    configuration::{Candidate, Evaluator},
    policy::Scope,
    shell::{self, Dialect},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

fn evaluator() -> Evaluator {
    let rules = crate::policy::rules::document(&[
        json!({"id":"read-subdirectory","decision":"allow","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}},"requirements":{"cwd":{"exact":{"root":"project","path":"sub"}}},"on_unmet":{"decision":"deny"}}),
        json!({"id":"literal-builtins","decision":"allow","conditions":{"domain":"argv","executable":{"one_of":["printf","echo","mkdir"]},"arguments":{"kind":"any"}}}),
        json!({"id":"read-files","decision":"allow","conditions":{"domain":"file","action":"read"},"requirements":{"sources":{"all":{"within":{"root":"project"}}}},"on_unmet":{"decision":"deny"}}),
        json!({"id":"write-files","decision":"allow","conditions":{"domain":"file","action":"write"},"requirements":{"destination":{"within":{"root":"project"}}},"on_unmet":{"decision":"deny"}}),
    ]).expect("valid cwd rules").to_string();
    let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .expect("valid cwd configuration")
        .capture(&[], Some(&rules))
        .expect("capture cwd rules");
    Evaluator::new(vec![(Scope::Project, snapshot)]).expect("prepare cwd rules")
}

fn fixture() -> assert_fs::TempDir {
    let root = assert_fs::TempDir::new().expect("create cwd fixture");
    std::fs::create_dir(root.path().join("sub")).expect("create subdirectory");
    std::fs::write(root.path().join("sub/note.txt"), "Acme note").expect("write subdirectory note");
    std::fs::write(root.path().join("note.txt"), "Acme root note").expect("write root note");
    root
}

fn analyze(source: &str, root: &Path) -> Value {
    let root = root.canonicalize().expect("canonical cwd fixture");
    shell::analyze(
        source,
        Dialect::Bash,
        root.to_str().expect("UTF-8 cwd fixture"),
        root.to_str().expect("UTF-8 project fixture"),
        &evaluator(),
    )
    .expect("analyze cwd fixture")
}

fn commands<'a>(value: &'a Value, executable: &str) -> Vec<&'a Value> {
    value["operations"]
        .as_array()
        .expect("operation array")
        .iter()
        .filter(|operation| operation["request"]["executable"] == executable)
        .collect()
}

#[test]
fn ordinary_relative_cd_uses_cwd_unless_directory_search_is_reported_or_changed() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    let scope = crate::location::WorkingFiles::default();
    let run = |source: &str, environment: Option<&BTreeMap<String, String>>, scoped: bool| {
        shell::analyze_with_working_files(
            source,
            Dialect::Bash,
            base.to_str().unwrap(),
            environment,
            base.to_str().unwrap(),
            &evaluator(),
            &|| Ok(()),
            scoped.then_some(&scope),
        )
        .unwrap()
    };
    let source = "cd sub && acme read";
    let reported_empty = BTreeMap::new();
    for observed in [
        run(source, Some(&reported_empty), true),
        run(source, None, false),
        run(source, None, true),
    ] {
        assert_eq!(observed["decision"], "allow", "{observed}");
        assert_eq!(
            commands(&observed, "acme")[0]["cwd"],
            base.join("sub").to_str().unwrap()
        );
    }
    let reported_search = BTreeMap::from([("CDPATH".into(), "/unverified/search-root".into())]);
    for value in [
        run(source, Some(&reported_search), true),
        run(
            "CDPATH=/unverified/search-root; cd sub && acme read",
            None,
            true,
        ),
        run("cd sub; acme read", None, true),
        run("cd sub && cd -L -- .. && acme read", None, true),
    ] {
        assert_ne!(value["decision"], "allow", "{value}");
    }
}

#[cfg(unix)]
#[test]
fn unreported_shell_local_cdpath_is_outside_the_preview_contract() {
    let root = fixture();
    let outside = fixture();
    let output = std::process::Command::new("/bin/bash")
        .args([
            "--noprofile",
            "--norc",
            "-c",
            "CDPATH=$1; export -n CDPATH; cd sub >/dev/null && /bin/pwd -P",
            "acme-cdpath-fixture",
        ])
        .arg(outside.path())
        .current_dir(root.path())
        .env_remove("BASH_ENV")
        .env_remove("ENV")
        .env_remove("CDPATH")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let actual = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        Path::new(actual.trim()),
        outside.path().join("sub").canonicalize().unwrap()
    );

    // Preview deliberately assumes normal lookup when the host supplies no
    // command-shell metadata, even if hidden shell-local settings differ.
    let preview = analyze("cd sub && acme read", root.path());
    assert_eq!(preview["decision"], "allow", "{preview}");
    assert_eq!(
        commands(&preview, "acme")[0]["cwd"],
        root.path()
            .join("sub")
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
}

#[test]
fn previous_directory_requires_established_logical_bookkeeping_and_preserves_branch_pairs() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    std::fs::create_dir(base.join("other")).unwrap();
    let run = |source: &str, environment: Option<&BTreeMap<String, String>>| {
        shell::analyze_controlled(
            source,
            Dialect::Bash,
            base.to_str().unwrap(),
            environment,
            base.to_str().unwrap(),
            &evaluator(),
            &|| Ok(()),
        )
        .unwrap()
    };
    let exact = BTreeMap::from([("PWD".into(), base.to_str().unwrap().into())]);
    let spoofed = BTreeMap::from([
        ("PWD".into(), "/unverified/pwd".into()),
        ("OLDPWD".into(), base.join("sub").to_str().unwrap().into()),
    ]);
    for environment in [None, Some(&spoofed)] {
        let result = run("cd -P -- ./sub && cd -P -- - && acme read", environment);
        assert!(
            commands(&result, "acme")
                .iter()
                .any(|operation| operation["context"]["cwd_known"] == false),
            "{result}"
        );
    }
    let result = run("cd -P -- ./sub && cd -P -- - && acme read", Some(&exact));
    assert_eq!(commands(&result, "acme")[0]["cwd"], base.to_str().unwrap());
    assert_eq!(commands(&result, "acme")[0]["context"]["cwd_known"], true);
    let result = run(
        "cd -P -- ./sub && cd -P -- .. && cd -P -- - && acme read",
        None,
    );
    assert_eq!(
        commands(&result, "acme")[0]["cwd"],
        base.join("sub").to_str().unwrap()
    );
    assert_eq!(result["decision"], "allow");
    let result = run(
        "if echo x; then cd -P -- ./sub && cd -P -- ..; else cd -P -- ./other && cd -P -- ..; fi && cd -P -- - && acme read",
        None,
    );
    let locations: Vec<_> = commands(&result, "acme")
        .iter()
        .map(|operation| operation["cwd"].as_str().unwrap())
        .collect();
    assert!(
        locations.contains(&base.join("sub").to_str().unwrap()),
        "{result}"
    );
    assert!(
        locations.contains(&base.join("other").to_str().unwrap()),
        "{result}"
    );
    assert_eq!(result["decision"], "deny");
}

#[test]
fn previous_directory_failure_scope_and_mutation_do_not_reuse_unproved_bookkeeping() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    let environment = BTreeMap::from([("PWD".into(), base.to_str().unwrap().into())]);
    let run = |source: &str| {
        shell::analyze_controlled(
            source,
            Dialect::Bash,
            base.to_str().unwrap(),
            Some(&environment),
            base.to_str().unwrap(),
            &evaluator(),
            &|| Ok(()),
        )
        .unwrap()
    };
    for source in [
        "cd -P -- ./sub; cd -P -- - && acme read",
        "cd -P -- ./sub && cd -P -- - > ./missing/out || cd -P -- - && acme read",
        "cd -P -- ./sub && ln -s .. new && cd -P -- - && acme read",
        "cd -P -- ./sub && OLDPWD=/unverified; cd -P -- - && acme read",
    ] {
        let result = run(source);
        assert!(
            commands(&result, "acme")
                .iter()
                .any(|operation| operation["context"]["cwd_known"] == false),
            "{source}: {result}"
        );
    }
    // A plain `mkdir` cannot redirect the previous folder.
    let result = run("cd -P -- ./sub && mkdir new && cd -P -- - && acme read");
    assert_eq!(commands(&result, "acme")[0]["cwd"], base.to_str().unwrap());
    assert_eq!(commands(&result, "acme")[0]["context"]["cwd_known"], true);
    let result = run("cd -P -- ./sub && (cd -P -- ..) && cd -P -- - && acme read");
    assert_eq!(commands(&result, "acme")[0]["cwd"], base.to_str().unwrap());
}

#[cfg(unix)]
#[test]
fn previous_logical_directory_is_resolved_fresh_when_its_symlink_changes() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    std::fs::create_dir(base.join("other")).unwrap();
    let alias = base.join("alias");
    let evaluator = evaluator();
    for target in [base.join("sub"), base.join("other")] {
        if std::fs::symlink_metadata(&alias).is_ok() {
            std::fs::remove_file(&alias).unwrap();
        }
        std::os::unix::fs::symlink(&target, &alias).unwrap();
        let environment = BTreeMap::from([("PWD".into(), alias.to_str().unwrap().into())]);
        let result = shell::analyze_controlled(
            "cd -P -- .. && cd -P -- - && acme read",
            Dialect::Bash,
            alias.to_str().unwrap(),
            Some(&environment),
            base.to_str().unwrap(),
            &evaluator,
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(
            commands(&result, "acme")[0]["cwd"],
            target.to_str().unwrap(),
            "{result}"
        );
        assert_eq!(commands(&result, "acme")[0]["context"]["cwd_known"], true);
    }
}

#[test]
fn windows_targets_name_the_folder_git_bash_changes_to() {
    for (target, expected) in [
        ("sub", Some("sub")),
        ("./sub/deep", Some("./sub/deep")),
        (r"sub\deep", Some(r"sub\deep")),
        ("..", Some("..")),
        ("/c", Some("c:/")),
        ("/c/", Some("c:/")),
        ("/c/Users/acme", Some("c:/Users/acme")),
        ("/D/acme", Some("D:/acme")),
        ("C:/acme", Some("C:/acme")),
        (r"C:\acme", Some(r"C:\acme")),
        // Other mounts, network paths and drive-relative names.
        ("/", None),
        ("/tmp/acme", None),
        ("/cc/acme", None),
        (r"/c\acme", None),
        ("//server/share", None),
        (r"\acme", None),
        (r"\\?\C:\acme", None),
        ("C:", None),
        ("C:acme", None),
        // Names Windows aliases to another entry.
        ("sub.", None),
        ("sub /deep", None),
        ("/c/acme./sub", None),
        ("sub:stream", None),
        ("...", None),
    ] {
        assert_eq!(
            super::windows_target(target).as_deref(),
            expected,
            "{target}"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_drive_paths_resolve_in_every_git_bash_spelling() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    let native = base.to_str().unwrap().strip_prefix(r"\\?\").unwrap();
    let forward = native.replace('\\', "/");
    let (drive, rest) = forward.split_once(':').unwrap();
    let mount = format!("/{}{rest}", drive.to_lowercase());
    for folder in [native, &forward, &mount] {
        for mode in ["", "-L ", "-P "] {
            let source = format!("cd {mode}'{folder}/sub' && acme read | tail -1");
            let value = analyze(&source, root.path());
            let acme = commands(&value, "acme");
            assert_eq!(
                acme[0]["cwd"],
                base.join("sub").to_str().unwrap(),
                "{source}: {value}"
            );
            assert_eq!(acme[0]["decision"], "allow", "{source}: {value}");
            let leading = shell::leading_folder(&source, Dialect::Bash).unwrap();
            assert_eq!(leading.canonicalize().unwrap(), base.join("sub"));
        }
    }
    assert_eq!(shell::leading_folder("cd /tmp", Dialect::Bash), None);
    // A folder outside the project is known, and refused as such.
    let outside = assert_fs::TempDir::new().unwrap();
    let source = format!("cd '{}' && acme read", outside.path().display());
    let value = analyze(&source, root.path());
    let acme = commands(&value, "acme");
    assert_eq!(acme[0]["context"]["cwd_known"], true, "{value}");
    assert_eq!(acme[0]["decision"], "deny", "{value}");
    for source in [
        "cd /tmp && acme read",
        "cd -P ./sub/../sub && acme read",
        "cd 'sub.' && acme read",
    ] {
        let value = analyze(source, root.path());
        assert_eq!(
            commands(&value, "acme")[0]["context"]["cwd_known"],
            false,
            "{source}: {value}"
        );
    }
}

#[test]
fn sequential_cd_keeps_success_and_failure_directories_separate() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    let sub = base.join("sub");
    for (source, expected, decision) in [
        ("cd ./sub && acme read", vec![sub.clone()], "allow"),
        (
            "cd ./sub || acme read",
            vec![base.clone(), sub.clone()],
            "deny",
        ),
        ("! cd -P -- ./sub || acme read", vec![sub.clone()], "allow"),
        (
            "! cd -P -- ./sub && acme read",
            vec![base.clone(), sub.clone()],
            "deny",
        ),
        (
            "cd ./sub; acme read",
            vec![base.clone(), sub.clone()],
            "deny",
        ),
        (
            "if cd ./sub; then acme read; else acme read; fi",
            vec![sub.clone(), base.clone(), sub.clone()],
            "deny",
        ),
    ] {
        let value = analyze(source, root.path());
        assert_eq!(value["decision"], decision, "{source}: {value}");
        let actual: Vec<_> = commands(&value, "acme")
            .iter()
            .map(|operation| Path::new(operation["cwd"].as_str().unwrap()).to_path_buf())
            .collect();
        assert_eq!(actual, expected, "{source}: {value}");
        assert!(
            commands(&value, "acme")
                .iter()
                .all(|operation| operation["context"]["cwd_known"] == true)
        );
    }
    for source in ["cd ./missing; acme read", "cd ./missing\nacme read"] {
        let value = analyze(source, root.path());
        assert!(
            commands(&value, "acme")
                .iter()
                .all(|run| run["context"]["cwd_known"] == false),
            "{source}: {value}"
        );
        assert_ne!(value["decision"], "allow", "{source}: {value}");
    }
    let failed = analyze("cd ./missing || acme read", root.path());
    assert_eq!(commands(&failed, "acme")[0]["cwd"], base.to_str().unwrap());
    assert_eq!(commands(&failed, "acme")[0]["context"]["cwd_known"], false);
}

#[test]
fn a_missing_project_folder_is_where_the_joined_commands_run() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    let value = analyze("cd ./missing/deep && printf x > t.txt", root.path());
    assert_eq!(value["decision"], "allow", "{value}");
    assert_eq!(
        commands(&value, "printf")[0]["cwd"],
        base.join("missing/deep").to_str().unwrap(),
        "{value}"
    );
    // The folder's own location rules still apply.
    let value = analyze("cd ./missing && acme read", root.path());
    assert_eq!(value["decision"], "deny", "{value}");
    // A file, a folder outside the project, and a name `..` could give a second
    // meaning are not such folders.
    let outside = fixture();
    let outside = outside.path().canonicalize().unwrap();
    for source in [
        "cd ./note.txt && printf x > t.txt".to_owned(),
        "cd ./missing/../other && printf x > t.txt".into(),
        format!(
            "cd '{}' && printf x > t.txt",
            outside.join("missing").display()
        ),
    ] {
        let value = analyze(&source, root.path());
        assert_ne!(value["decision"], "allow", "{source}: {value}");
    }
}

#[cfg(unix)]
#[test]
fn a_missing_folder_behind_a_link_out_of_the_project_stays_unresolved() {
    let root = fixture();
    let outside = fixture();
    std::os::unix::fs::symlink(outside.path(), root.path().join("out")).unwrap();
    std::os::unix::fs::symlink("nowhere", root.path().join("dangling")).unwrap();
    for source in [
        "cd ./out/missing && printf x > t.txt",
        "cd ./dangling && printf x > t.txt",
    ] {
        let value = analyze(source, root.path());
        assert_ne!(value["decision"], "allow", "{source}: {value}");
    }
}

#[test]
fn reads_after_a_cd_to_an_existing_folder_are_checked_only_there() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    let sub = base.join("sub");
    let folders = |source: &str, name: &str| -> Vec<_> {
        let value = analyze(source, root.path());
        commands(&value, name)
            .iter()
            .map(|run| Path::new(run["cwd"].as_str().unwrap()).to_path_buf())
            .collect()
    };
    for (source, name) in [
        ("cd ./sub; cat note.txt", "cat"),
        ("cd ./sub\nsed -n 1,5p note.txt", "sed"),
        ("cd ./sub; cat note.txt 2>/dev/null", "cat"),
        ("cd ./sub; echo start; cat note.txt", "cat"),
    ] {
        assert_eq!(
            folders(source, name),
            std::slice::from_ref(&sub),
            "{source}"
        );
    }
    // Both folders matter when the command changes something, when the shell
    // got there because something failed, or after a skipped read.
    for (source, name) in [
        ("cd ./sub; cat note.txt > copy.txt", "cat"),
        ("cd ./sub; sed -i s/a/b/ note.txt", "sed"),
        ("cd ./sub || cat note.txt", "cat"),
        ("! cd ./sub && cat note.txt", "cat"),
        ("cd ./sub; cat note.txt; acme read", "acme"),
    ] {
        let mut actual = folders(source, name);
        actual.sort();
        actual.dedup();
        assert_eq!(actual, [base.clone(), sub.clone()], "{source}");
    }
}

#[test]
fn cd_failure_includes_a_destination_where_unknown_bookkeeping_can_fail() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    let rules = crate::policy::rules::document(&[
        json!({"id":"root-only","decision":"allow","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}},"requirements":{"cwd":{"exact":{"root":"project"}}},"on_unmet":{"decision":"deny"}}),
    ]).unwrap().to_string();
    let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&rules))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap();
    let value = shell::analyze(
        "cd -P -- ./sub || acme read",
        Dialect::Bash,
        base.to_str().unwrap(),
        base.to_str().unwrap(),
        &evaluator,
    )
    .unwrap();
    // A pre-chdir failure permits the fallback in the root; a post-chdir
    // bookkeeping failure reaches the forbidden destination. Check both.
    assert_eq!(value["decision"], "deny", "{value}");
    let outcomes: Vec<_> = commands(&value, "acme")
        .iter()
        .map(|operation| operation["decision"].clone())
        .collect();
    assert_eq!(outcomes, [json!("allow"), json!("deny")]);
}

#[test]
fn independent_status_nodes_and_redirection_failures_do_not_reuse_cd_success() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    for source in [
        "cd ./sub; [[ x = x ]] && acme read",
        "cd ./sub; f() { :; } && acme read",
        "cd ./sub; for item in; do :; done && acme read",
        "cd ./sub; case x in esac && acme read",
        "{ ! cd -P -- ./sub; } < note.txt || acme read",
    ] {
        let value = analyze(source, root.path());
        assert_eq!(value["decision"], "deny", "{source}: {value}");
        assert!(
            commands(&value, "acme")
                .iter()
                .any(|operation| operation["cwd"] == base.to_str().unwrap()),
            "{source}: {value}"
        );
    }
}

#[test]
fn subshells_background_functions_and_lastpipe_preserve_directory_scope() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    for source in [
        "(cd -P -- ./sub); acme read",
        "cd -P -- ./sub & acme read",
        "coproc cd -P -- ./sub && acme read",
    ] {
        let value = analyze(source, root.path());
        assert_eq!(
            commands(&value, "acme")[0]["cwd"],
            base.to_str().unwrap(),
            "{value}"
        );
    }
    for source in [
        "f() { cd -P -- ./sub; }; f && acme read",
        "command cd -P -- ./sub && acme read",
    ] {
        let value = analyze(source, root.path());
        assert_eq!(
            commands(&value, "acme")[0]["cwd"],
            base.join("sub").to_str().unwrap(),
            "{value}"
        );
        assert_eq!(commands(&value, "acme")[0]["context"]["cwd_known"], true);
    }
    // Bash lastpipe decides whether the pipeline's `cd` moves the shell.
    let pipeline = analyze("echo x | cd -P -- ./sub; acme read", root.path());
    let folders: std::collections::BTreeSet<_> = commands(&pipeline, "acme")
        .iter()
        .map(|operation| operation["cwd"].as_str().unwrap().to_owned())
        .collect();
    let expected = [base.clone(), base.join("sub")].map(|path| path.to_str().unwrap().to_owned());
    assert_eq!(folders, expected.into(), "{pipeline}");
    let pipeline = analyze("rm -rf x | cd -P -- ./sub; acme read", root.path());
    assert_eq!(
        commands(&pipeline, "acme")[0]["context"]["cwd_known"],
        false
    );
}

#[cfg(unix)]
#[test]
fn logical_and_physical_cd_preserve_symlink_parent_semantics() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    std::fs::create_dir_all(base.join("physical/deep")).unwrap();
    std::os::unix::fs::symlink(base.join("physical/deep"), base.join("alias")).unwrap();
    let alias = format!(
        "'{}'",
        base.join("alias").to_str().unwrap().replace('\'', "'\\''")
    );
    for (mode, expected) in [("-L", base.clone()), ("-P", base.join("physical"))] {
        let value = analyze(
            &format!("cd -L -- {alias} && cd {mode} -- .. && acme read"),
            root.path(),
        );
        assert_eq!(
            commands(&value, "acme")[0]["cwd"],
            expected.to_str().unwrap(),
            "{value}"
        );
        assert_eq!(commands(&value, "acme")[0]["context"]["cwd_known"], true);
    }
    let sub = base.join("sub");
    let environment = BTreeMap::from([("PWD".into(), sub.to_str().unwrap().into())]);
    let observed = shell::analyze_controlled(
        "cd -L -- .. && acme read",
        Dialect::Bash,
        sub.to_str().unwrap(),
        Some(&environment),
        base.to_str().unwrap(),
        &evaluator(),
        &|| Ok(()),
    )
    .unwrap();
    assert_eq!(
        commands(&observed, "acme")[0]["cwd"],
        base.to_str().unwrap()
    );
    let unknown = shell::analyze(
        "cd -L -- .. && acme read",
        Dialect::Bash,
        sub.to_str().unwrap(),
        base.to_str().unwrap(),
        &evaluator(),
    )
    .unwrap();
    // Without a reported PWD the resolved folder is the shell's own spelling.
    assert_eq!(commands(&unknown, "acme")[0]["cwd"], base.to_str().unwrap());
    assert_eq!(commands(&unknown, "acme")[0]["context"]["cwd_known"], true);
}

#[cfg(unix)]
#[test]
fn implicit_parent_cd_resolves_only_where_both_shell_modes_agree() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    std::fs::create_dir_all(base.join("packages/app/src")).unwrap();
    std::fs::create_dir_all(base.join("physical/deep")).unwrap();
    std::fs::create_dir(base.join("deep")).unwrap();
    std::os::unix::fs::symlink(base.join("physical/deep"), base.join("alias")).unwrap();
    std::os::unix::fs::symlink(base.join("packages"), base.join("near")).unwrap();
    let run = |source: &str, cwd: &std::path::Path, spelling: Option<&std::path::Path>| {
        let files = crate::location::WorkingFiles {
            shell_folder: spelling.map(|path| path.to_str().unwrap().to_owned()),
            ..Default::default()
        };
        shell::analyze_with_working_files(
            source,
            Dialect::Bash,
            cwd.to_str().unwrap(),
            None,
            base.to_str().unwrap(),
            &evaluator(),
            &|| Ok(()),
            Some(&files),
        )
        .unwrap()
    };
    let app = base.join("packages/app");
    for (source, cwd, spelling, expected) in [
        ("cd ../.. && acme read", &app, None, base.clone()),
        (
            "cd .. && cd app/src && acme read",
            &app,
            None,
            app.join("src"),
        ),
        ("cd src/.. && acme read", &app, None, app.clone()),
        ("cd . && cd ../.. && acme read", &app, None, base.clone()),
        (
            "cd ./src && cd ../../.. && acme read",
            &app,
            None,
            base.clone(),
        ),
        // Both spellings of a linked start share this parent.
        (
            "cd .. && acme read",
            &base.join("packages"),
            Some(base.join("near")),
            base.clone(),
        ),
        // Cleaning this spelling would name the project's own `deep`.
        (
            "cd ./deep && acme read",
            &base.join("physical"),
            Some(base.join("alias/..")),
            base.join("physical/deep"),
        ),
    ] {
        let value = run(source, cwd, spelling.as_deref());
        let acme = commands(&value, "acme");
        assert_eq!(acme[0]["context"]["cwd_known"], true, "{source}: {value}");
        assert_eq!(
            acme[0]["cwd"],
            expected.to_str().unwrap(),
            "{source}: {value}"
        );
    }
    for (source, cwd, spelling) in [
        ("cd ../missing && acme read", &app, None),
        ("cd ./alias && cd .. && acme read", &base, None),
        ("cd ./alias && cd . && cd .. && acme read", &base, None),
        (
            "cd .. && acme read",
            &base.join("physical/deep"),
            Some(base.join("alias")),
        ),
        ("PWD=/elsewhere; cd .. && acme read", &app, None),
        ("ln -s x y; cd .. && acme read", &app, None),
    ] {
        let value = run(source, cwd, spelling.as_deref());
        assert_eq!(
            commands(&value, "acme")[0]["context"]["cwd_known"],
            false,
            "{source}: {value}"
        );
        assert_ne!(value["decision"], "allow", "{source}: {value}");
    }
}

#[test]
fn cd_after_an_opened_output_resolves_like_without_it() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    for source in [
        "cat > ./new.txt <<'EOF'\nAcme\nEOF\ncd ./sub && acme read",
        "printf text > new.txt && cd -P -- ./sub && acme read",
        "printf text >> note.txt; mkdir made; cd ./sub && acme read",
        "mkdir made; printf text > made/new.txt; cd ./sub && acme read",
        "printf text > new.txt; (echo text); cd ./sub && acme read",
        "(printf text > new.txt); cd ./sub && acme read",
        "(true && { printf text > new.txt; exit; }); cd ./sub && acme read",
    ] {
        let value = analyze(source, root.path());
        let acme = commands(&value, "acme");
        assert_eq!(acme[0]["context"]["cwd_known"], true, "{source}: {value}");
        assert_eq!(
            acme[0]["cwd"],
            base.join("sub").to_str().unwrap(),
            "{source}: {value}"
        );
        assert_eq!(acme[0]["decision"], "allow", "{source}: {value}");
    }
    for source in [
        // Only `mkdir` can create the folder a missing target names.
        "printf text > new.txt; cd ./missing && acme read",
        "printf text > new.txt; ln -s .. other; cd ./sub && acme read",
        "ln -s .. other; printf text > new.txt; cd ./sub && acme read",
        "(ln -s .. other); cd ./sub && acme read",
        "(true && { ln -s .. other; exit; }); cd ./sub && acme read",
    ] {
        let value = analyze(source, root.path());
        assert_eq!(
            commands(&value, "acme")[0]["context"]["cwd_known"],
            false,
            "{source}: {value}"
        );
    }
}

#[test]
fn a_piped_command_after_cd_keeps_its_folder_and_output() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    // Git Bash commands name a drive path, without the prefix Windows adds here.
    let base = base.to_str().unwrap().trim_start_matches(r"\\?\");
    let source = format!("cd '{base}/sub' && acme read | acme read > '{base}/found.txt'");
    let value = analyze(&source, root.path());
    assert_eq!(value["decision"], "allow", "{value}");
    for acme in commands(&value, "acme") {
        assert_eq!(acme["context"]["cwd_known"], true, "{value}");
    }
}

#[test]
fn leading_folder_names_only_an_absolute_cd_that_runs_first() {
    let root = fixture();
    let base = root.path().to_str().unwrap().to_owned();
    for source in [
        format!("cd '{base}'"),
        format!("cd -P -- '{base}' && acme read | sort"),
        format!("cd '{base}'; acme read"),
    ] {
        let found = shell::leading_folder(&source, Dialect::Bash);
        assert_eq!(found.as_deref(), Some(root.path()), "{source}");
        assert_eq!(shell::leading_folder(&source, Dialect::Powershell), None);
    }
    for source in [
        "acme read".to_owned(),
        "cd ./sub && acme read".into(),
        "cd \"$HOME\" && acme read".into(),
        format!("cd '{base}' | acme read"),
        // `||` runs its right side when the `cd` fails too.
        format!("cd '{base}' && acme read || acme write"),
        format!("cd '{base}' > out && acme read"),
        format!("acme read; cd '{base}'"),
        format!("(cd '{base}'); acme read"),
    ] {
        assert_eq!(
            shell::leading_folder(&source, Dialect::Bash),
            None,
            "{source}"
        );
    }
}

#[cfg(unix)]
#[test]
fn implicit_cd_does_not_infer_the_hosts_logical_shell_mode() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    std::fs::create_dir_all(base.join("physical/deep")).unwrap();
    std::os::unix::fs::symlink(base.join("physical/deep"), base.join("alias")).unwrap();
    let alias = format!(
        "'{}'",
        base.join("alias").to_str().unwrap().replace('\'', "'\\''")
    );
    for source in [
        format!("cd {alias}/.. && acme read"),
        format!("cd {alias} && cd -L -- .. && acme read"),
        format!("cd -L -- {alias} && cd . && cd -L -- .. && acme read"),
    ] {
        let value = analyze(&source, root.path());
        assert_eq!(
            commands(&value, "acme")[0]["context"]["cwd_known"],
            false,
            "{source}: {value}"
        );
        assert_ne!(value["decision"], "allow");
    }
    let value = analyze(
        &format!("cd -L -- {alias} && cd -L -- . && cd -L -- .. && acme read"),
        root.path(),
    );
    assert_eq!(commands(&value, "acme")[0]["cwd"], base.to_str().unwrap());
    assert_eq!(commands(&value, "acme")[0]["context"]["cwd_known"], true);
}

#[test]
fn derived_directories_apply_to_typed_reads_redirections_and_survive_later_mutations() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    let value = analyze(
        "cd ./sub && printf text > note.txt && sed -n 1p note.txt",
        root.path(),
    );
    assert_eq!(value["decision"], "allow", "{value}");
    for operation in value["operations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|operation| {
            operation["coverage"] == "file-redirection"
                || operation["request"]["executable"] == "sed"
        })
    {
        assert_eq!(operation["cwd"], base.join("sub").to_str().unwrap());
    }
    assert_eq!(commands(&value, "sed")[0]["policy_request"]["kind"], "file");
    // A plain `mkdir` adds directories only, so a later `cd` still resolves.
    let value = analyze("mkdir existing; cd -P -- ./sub && acme read", root.path());
    assert_eq!(value["decision"], "allow", "{value}");
    assert_eq!(commands(&value, "acme")[0]["context"]["cwd_known"], true);
    for source in [
        "ln -s .. existing; cd -P -- ./sub && acme read",
        "mkdir existing; ln -s .. other; cd -P -- ./sub && acme read",
        "ACME=1 mkdir existing; cd -P -- ./sub && acme read",
        "mkdir existing & cd -P -- ./sub && acme read",
        "mkdir existing | echo x; cd -P -- ./sub && acme read",
        "mkdir existing | { cd -P -- ./sub && acme read; }",
        "{ cd -P -- ./sub && acme read; } | mkdir existing",
        "{ cd -P -- ./sub && acme read; } & mkdir existing",
        "coproc { cd -P -- ./sub && acme read; }; mkdir existing",
        "printf '%s' \"$(mkdir existing)\"; cd -P -- ./sub && acme read",
        "command --unknown mkdir existing; cd -P -- ./sub && acme read",
        "builtin --unknown eval 'mkdir existing'; cd -P -- ./sub && acme read",
        // A later `cd` after a possible mutation stays unresolved too.
        "cd -P -- ./sub && ln -s . inner && cd -P -- ./inner && acme read",
        "cd -P -- ./sub && command --unknown mkdir inner; cd -P -- . && acme read",
    ] {
        let value = analyze(source, root.path());
        assert_ne!(value["decision"], "allow", "{source}: {value}");
        assert_eq!(
            commands(&value, "acme")[0]["context"]["cwd_known"],
            false,
            "{source}: {value}"
        );
    }
    // Once `cd` has run, the shell is bound to that folder. A later possible
    // mutation leaves it known, as it leaves the starting folder known.
    let sub = base.join("sub");
    for source in [
        "cd ./sub && mkdir existing && acme read",
        "cd -P -- ./sub && ln -s .. existing && acme read",
        "cd -P -- ./sub && command --unknown mkdir existing && acme read",
        "cd -P -- ./sub && printf '%s' \"$(mkdir existing)\" && acme read",
        "cd -P -- ./sub || exit; mkdir existing & acme read",
        "cd -P -- ./sub || exit; mkdir existing | echo x; acme read",
        "cd -P -- ./sub || exit; coproc mkdir existing; acme read",
    ] {
        let value = analyze(source, root.path());
        let acme = commands(&value, "acme");
        assert_eq!(acme[0]["decision"], "allow", "{source}: {value}");
        assert_eq!(acme[0]["cwd"], sub.to_str().unwrap(), "{source}: {value}");
        assert_eq!(acme[0]["context"]["cwd_known"], true, "{source}: {value}");
    }
    // A plain `mkdir` after `cd` still lets a later `cd` resolve.
    let value = analyze(
        "cd -P -- ./sub && mkdir inner && cd -P -- ./inner && acme read",
        root.path(),
    );
    let acme = commands(&value, "acme");
    assert_eq!(
        acme[0]["cwd"],
        sub.join("inner").to_str().unwrap(),
        "{value}"
    );
    assert_eq!(acme[0]["context"]["cwd_known"], true, "{value}");
}

#[test]
fn relative_paths_after_an_unclassified_command_resolve_in_the_cd_folder() {
    let root = fixture();
    let sub = root.path().canonicalize().unwrap().join("sub");
    let value = analyze(
        "cd ./sub && acme-tool diff -r public && sed -n 1p note.txt",
        root.path(),
    );
    let sed = commands(&value, "sed");
    assert_eq!(sed[0]["cwd"], sub.to_str().unwrap(), "{value}");
    assert_eq!(sed[0]["context"]["cwd_known"], true, "{value}");
    assert_eq!(sed[0]["policy_request"]["kind"], "file", "{value}");
    assert_eq!(sed[0]["decision"], "allow", "{value}");
}

#[test]
fn derived_directories_reach_every_pipeline_stage() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    let sub = base.join("sub");
    let sequential = analyze("cd -P -- ./sub && acme read", root.path());
    assert_eq!(sequential["decision"], "allow", "{sequential}");
    // A sibling stage that may change files cannot move a stage's folder,
    // so the checked command keeps the derived directory beside any of them,
    // and so does a command after the pipeline.
    for source in [
        "cd -P -- ./sub && acme read | tail -1",
        "cd -P -- ./sub && acme read | jq -r .name",
        "cd -P -- ./sub && acme read 2>&1 | tail -1",
        "cd -P -- ./sub && acme read |& tail -1",
        "cd -P -- ./sub && acme read 2>&1 | grep -v x | tail -1",
        "cd -P -- ./sub && tail -1 < note.txt | acme read",
        "cd -P -- ./sub && acme read | mkdir existing",
        "cd -P -- ./sub && mkdir existing | acme read",
        "cd -P -- ./sub && acme read | tail -1 > out.txt",
        "cd -P -- ./sub && acme read | echo \"$(mkdir existing)\"",
        "cd -P -- ./sub && acme read | tail -1 | mkdir existing",
        "cd -P -- ./sub && acme read | { tail -1; }",
        "f() { mkdir existing; }; cd -P -- ./sub && acme read | f",
        "cd -P -- ./sub && echo x | mkdir existing && acme read",
        "cd -P -- ./sub && acme read | ./tail -1",
        "cd -P -- ./sub && acme read |& mkdir existing",
        "cd -P -- ./sub && acme read | mkdir existing | tail -1",
    ] {
        let value = analyze(source, root.path());
        let acme = commands(&value, "acme");
        assert_eq!(acme.len(), 1, "{source}: {value}");
        // The fixture has no rule for the filters, so compare the checked
        // command's own decision with the sequential form.
        assert_eq!(
            acme[0]["decision"],
            commands(&sequential, "acme")[0]["decision"],
            "{source}: {value}"
        );
        assert_eq!(acme[0]["cwd"], sub.to_str().unwrap(), "{source}: {value}");
        assert_eq!(acme[0]["context"]["cwd_known"], true, "{source}: {value}");
    }
    // The other stages keep it too, whether they read standard input or name
    // a path, and wherever the possible writer sits.
    for (source, executables) in [
        (
            "cd -P -- ./sub && tail -1 note.txt | jq -r .",
            &["tail", "jq"][..],
        ),
        ("cd -P -- ./sub && head -c 10 | acme read", &["head"][..]),
        ("cd -P -- ./sub && acme read | tail -1 <&0", &["tail"][..]),
        (
            "cd -P -- ./sub && acme read | tail -1 note.txt",
            &["tail"][..],
        ),
        (
            "cd -P -- ./sub && acme read | tail -1 < note.txt",
            &["tail"][..],
        ),
        ("cd -P -- ./sub && acme read | grep -r x", &["grep"][..]),
        (
            "cd -P -- ./sub && acme read | jq -r . note.txt",
            &["jq"][..],
        ),
        ("cd -P -- ./sub && acme read | ls", &["ls"][..]),
        (
            "cd -P -- ./sub && head -c 10 | grep -v x | mkdir existing",
            &["head", "grep"][..],
        ),
        (
            "cd -P -- ./sub && tail -1 note.txt | grep -v x | mkdir existing",
            &["tail", "grep"][..],
        ),
        (
            "cd -P -- ./sub && mkdir existing | tail -1 note.txt | grep -v x",
            &["tail", "grep"][..],
        ),
    ] {
        let value = analyze(source, root.path());
        for executable in executables {
            let stage = commands(&value, executable);
            assert_eq!(stage[0]["cwd"], sub.to_str().unwrap(), "{source}: {value}");
            assert_eq!(stage[0]["context"]["cwd_known"], true, "{source}: {value}");
        }
    }
}

#[test]
fn cd_inside_a_stage_resolves_while_the_other_stages_only_read() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    let sub = base.join("sub");
    for (source, folder, decision) in [
        (
            "cd -P -- ./sub && echo x | (cd . && acme read)",
            &sub,
            "allow",
        ),
        (
            "cd -P -- ./sub && echo x | (cd -P -- .. && acme read)",
            &base,
            "deny",
        ),
    ] {
        let value = analyze(source, root.path());
        let acme = commands(&value, "acme");
        assert_eq!(acme[0]["decision"], decision, "{source}: {value}");
        assert_eq!(
            acme[0]["cwd"],
            folder.to_str().unwrap(),
            "{source}: {value}"
        );
        assert_eq!(acme[0]["context"]["cwd_known"], true, "{source}: {value}");
    }
    // Beside or after a stage that may change files, `cd` derives nothing new.
    // That includes logical `cd .`: Bash changes to `$PWD` by name, which a
    // sibling may have swapped.
    for source in [
        "cd -P -- ./sub && echo x | mkdir existing && cd -P -- .. && acme read",
        "cd -P -- ./sub && mkdir existing | (cd ./ && acme read)",
        "cd -P -- ./sub && (cd . && acme read) | mkdir existing",
    ] {
        let value = analyze(source, root.path());
        let acme = commands(&value, "acme");
        assert_ne!(acme[0]["decision"], "allow", "{source}: {value}");
        assert_eq!(acme[0]["context"]["cwd_known"], false, "{source}: {value}");
    }
}

#[test]
fn logical_dot_cd_after_a_possible_mutation_stays_unresolved() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    // Logical `cd .` changes to `$PWD` by name, so after a command that may
    // have swapped a component of that name it is a fresh target.
    for source in [
        "cd ./sub && ln -s .. other && cd . && acme read",
        "cd ./sub && command --unknown mkdir x && cd -- ./ && acme read",
        "ln -s .. other; cd . && acme read",
    ] {
        let value = analyze(source, root.path());
        let acme = commands(&value, "acme");
        assert_ne!(acme[0]["decision"], "allow", "{source}: {value}");
        assert_eq!(acme[0]["context"]["cwd_known"], false, "{source}: {value}");
    }
    // Before any mutation, or when only `mkdir` ran, it still resolves.
    for source in [
        "cd ./sub && cd . && acme read",
        "cd ./sub && mkdir x && cd . && acme read",
    ] {
        let value = analyze(source, root.path());
        let acme = commands(&value, "acme");
        assert_eq!(
            acme[0]["cwd"],
            base.join("sub").to_str().unwrap(),
            "{source}: {value}"
        );
        assert_eq!(acme[0]["context"]["cwd_known"], true, "{source}: {value}");
    }
}

#[test]
fn redirected_groups_resolve_every_possible_directory() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    for source in [
        "cd -P -- ..; { printf text; } > out",
        "cd -P -- ..; if printf condition; then printf yes; else printf no; fi > out",
        "cd -P -- ./sub; { printf text; } > ../out",
    ] {
        let value = analyze(source, root.path());
        let redirects = value["operations"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|operation| operation["coverage"] == "file-redirection")
            .collect::<Vec<_>>();
        assert_eq!(redirects.len(), 2, "{source}: {value}");
        assert!(
            redirects
                .iter()
                .any(|operation| operation["cwd"] == base.to_str().unwrap())
        );
        assert_eq!(value["decision"], "deny", "{source}: {value}");
    }
}

#[test]
fn directory_alternative_widening_and_observation_limits_are_bounded() {
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    let mut sources = Vec::new();
    for number in 0..9 {
        let target = base.join(format!("dir-{number}"));
        std::fs::create_dir(&target).unwrap();
        sources.push(format!(
            "cd -P -- '{}'",
            target.to_str().unwrap().replace('\'', "'\\''")
        ));
    }
    sources.push("acme read".into());
    let value = analyze(&sources.join("; "), root.path());
    assert_eq!(commands(&value, "acme")[0]["context"]["cwd_known"], false);
    let observer = crate::location::directory::Directories::new();
    for _ in 0..128 {
        assert!(
            observer
                .observe(&base, false, &|| Ok(()))
                .unwrap()
                .is_some()
        );
    }
    assert!(matches!(
        observer.observe(&base, false, &|| Ok(())),
        Err(crate::policy::Error::Limit)
    ));
    assert!(matches!(
        crate::location::directory::Directories::new()
            .observe(&base, false, &|| Err(crate::policy::Error::Interrupted)),
        Err(crate::policy::Error::Interrupted)
    ));
}

#[cfg(unix)]
#[test]
fn cd_into_a_folder_created_earlier_in_the_command_resolves_through_its_parent() {
    fn redirect(value: &Value) -> &Value {
        value["operations"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|operation| {
                operation["coverage"]
                    .as_str()
                    .is_some_and(|coverage| coverage.ends_with("redirection"))
            })
            .unwrap_or_else(|| panic!("redirect in {value}"))
    }

    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    std::os::unix::fs::symlink(outside.path(), base.join("alias")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("gone"), base.join("dangling")).unwrap();
    let new = base.join("new/deeper");
    for (folder, physical) in [
        (new.clone(), new.clone()),
        (base.join("sub"), base.join("sub")),
        (
            base.join("alias/made"),
            outside.path().canonicalize().unwrap().join("made"),
        ),
    ] {
        let folder = folder.to_str().unwrap();
        let source = format!("mkdir -p '{folder}' && cd '{folder}' && printf x > t.sh");
        let value = analyze(&source, root.path());
        let write = redirect(&value);
        assert_eq!(write["context"]["cwd_known"], true, "{source}: {value}");
        assert_eq!(
            write["cwd"],
            physical.to_str().unwrap(),
            "{source}: {value}"
        );
        if physical == new {
            assert_eq!(value["decision"], "allow", "{source}: {value}");
        }
    }
    let value = analyze(
        "mkdir -p fresh && cd ./fresh && printf x > t.sh",
        root.path(),
    );
    assert_eq!(
        redirect(&value)["cwd"],
        base.join("fresh").to_str().unwrap(),
        "{value}"
    );
    // A missing folder after another file change, one an earlier link may
    // have created (also with unresolved operands, in a heredoc substitution
    // or on another branch), a dangling link with or without a trailing
    // separator, a file ancestor, a logical `..` that Bash may retry
    // physically, and `..` below a missing folder all stay unresolved.
    let target = outside.path().to_str().unwrap();
    for source in [
        format!(
            "printf x > made.txt; cd '{}' && printf x > t.sh",
            new.to_str().unwrap()
        ),
        format!("mkdir -p x && ln -s '{target}' made && cd made && printf x > t.sh"),
        format!(
            "mkdir -p x && ln -s '{target}'\"${{RANDOM:0:0}}\" made && cd made && printf x > t.sh"
        ),
        format!(
            "mkdir -p x && cat <<EOF\n$(ln -s '{target}' made)\nEOF\ncd made && printf x > t.sh"
        ),
        format!(
            "if true; then mkdir -p x; else ln -s '{target}' made; fi; cd made && printf x > t.sh"
        ),
        format!(
            "mkdir -p x && cd -P '{}/' && printf x > t.sh",
            base.join("dangling").to_str().unwrap()
        ),
        format!(
            "mkdir -p x && cd -L '{}' && printf x > t.sh",
            base.join("alias/../fresh-logical").to_str().unwrap()
        ),
        format!(
            "mkdir -p x && cd '{}' && printf x > t.sh",
            base.join("dangling/made").to_str().unwrap()
        ),
        format!(
            "mkdir -p x && cd '{}' && printf x > t.sh",
            base.join("note.txt/made").to_str().unwrap()
        ),
        format!(
            "mkdir -p x && cd -P '{}' && printf x > t.sh",
            base.join("missing/../sub").to_str().unwrap()
        ),
    ] {
        let value = analyze(&source, root.path());
        assert_eq!(
            redirect(&value)["context"]["cwd_known"],
            false,
            "{source}: {value}"
        );
    }
}

#[test]
fn filtered_build_output_keeps_cwd_conditioned_allow_rules() {
    let rules = crate::policy::rules::document(&[
        json!({"id":"cargo-in-sub","decision":"allow","conditions":{"domain":"argv","executable":"cargo","arguments":{"kind":"any"}},"requirements":{"cwd":{"within":{"root":"project","path":"sub"}}},"on_unmet":{"decision":"ask"}}),
        json!({"id":"filters","decision":"allow","conditions":{"domain":"argv","executable":{"one_of":["tail","jq","grep","mkdir"]},"arguments":{"kind":"any"}}}),
    ])
    .expect("valid filter rules")
    .to_string();
    let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .expect("valid filter configuration")
        .capture(&[], Some(&rules))
        .expect("capture filter rules");
    let evaluator = Evaluator::new(vec![(Scope::Project, snapshot)]).expect("prepare filter rules");
    let root = fixture();
    let base = root.path().canonicalize().unwrap();
    let decide = |source: &str| {
        shell::analyze(
            source,
            Dialect::Bash,
            base.to_str().unwrap(),
            base.to_str().unwrap(),
            &evaluator,
        )
        .unwrap()
    };
    for (source, expected) in [
        ("cd sub && cargo build --release --locked", "allow"),
        (
            "cd sub && cargo build --release --locked 2>&1 | tail -20",
            "allow",
        ),
        (
            "cd sub && cargo metadata --format-version 1 --no-deps | jq -r '.packages[].name'",
            "allow",
        ),
        (
            "cd sub && cargo build --release --locked 2>&1 | grep -v warning | tail -20",
            "allow",
        ),
        // The rule's directory condition still decides.
        ("cargo build --release --locked 2>&1 | tail -20", "ask"),
        // A sibling that may change files keeps the folder; a filter that
        // writes a file asks for that write.
        (
            "cd sub && cargo build --release --locked 2>&1 | mkdir x",
            "allow",
        ),
        (
            "cd sub && cargo build --release --locked 2>&1 | tail -20 > out.txt",
            "ask",
        ),
    ] {
        let value = decide(source);
        assert_eq!(value["decision"], expected, "{source}: {value}");
    }
}
