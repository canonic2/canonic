//! Real checkpoint refs and Git paths in the private review fixture.
use super::Repo;
use canonic_agent_kit::worktree::checkpoint::{Checkpoint, Plan, Refusal, Restore, Scope, Target};
use std::{fs, path::PathBuf};

fn pair<'a>(before: &'a str, after: &'a str) -> Target<'a> {
    Target {
        before: Checkpoint {
            reference: "refs/heads/release",
            commit: before,
        },
        after: Checkpoint {
            reference: "refs/heads/feature/example",
            commit: after,
        },
    }
}

#[test]
fn rollback_admission_checks_every_worktree_first_and_leaves_unrelated_bytes_alone() {
    let repo = Repo::new();
    let before = repo.git(&["rev-parse", "refs/heads/release"]);
    let after = repo.git(&["rev-parse", "HEAD"]);
    let targets = [pair(&before, &after)];
    let mut read = |_: usize, args: &[&str], budget| repo.run(args, budget);
    let untouched = repo.0.path().join("pr.md");
    let private = b"one\ntwo\r\nthree\n";
    fs::write(&untouched, private).unwrap();
    let index = repo.git(&["rev-parse", "--path-format=absolute", "--git-path", "index"]);
    let lock = PathBuf::from(format!("{index}.lock"));
    let prepared = Plan::prepare(&targets, 64, |_| true, &mut read).unwrap();
    assert_eq!(
        prepared.validate(|_| false, &mut read),
        Err(Refusal::Shared)
    );
    fs::write(&lock, b"writer").unwrap();
    assert!(matches!(
        Plan::prepare(&targets, 64, |_| true, &mut read),
        Err(Refusal::Locked)
    ));
    assert_eq!(prepared.validate(|_| true, &mut read), Err(Refusal::Locked));
    fs::remove_file(lock).unwrap();
    prepared.validate(|_| true, &mut read).unwrap();
    let (_, paths) = prepared.selections().next().unwrap();
    assert_eq!(paths, b"feature.txt\0");
    let mut restore = prepared.restores(Scope::Changed).next().unwrap();
    restore.args.splice(..0, ["-c", "core.autocrlf=true"]);
    apply(&repo, &restore);
    assert!(!repo.0.path().join("feature.txt").exists());
    assert_eq!(fs::read(untouched).unwrap(), private);
}

#[test]
fn missing_and_replaced_refs_refuse_the_whole_selection_before_a_native_write() {
    let repo = Repo::new();
    let other = Repo::new();
    let before = repo.git(&["rev-parse", "refs/heads/release"]);
    let after = repo.git(&["rev-parse", "HEAD"]);
    let first = pair(&before, &after);
    let base = other.git(&["rev-parse", "refs/heads/release"]);
    let tip = other.git(&["rev-parse", "HEAD"]);
    let targets = [first, pair(&base, &tip)];
    let mut read = |index: usize, args: &[&str], budget| [&repo, &other][index].run(args, budget);
    let both = Plan::prepare(&targets, 24, |_| true, &mut read).unwrap();
    assert_eq!(both.selections().count(), 2);
    assert!(matches!(
        Plan::prepare(&targets, 23, |_| true, &mut read),
        Err(Refusal::Limit)
    ));
    assert!(matches!(
        Plan::prepare(&targets, 64, |n| n == 0, &mut read),
        Err(Refusal::Shared)
    ));
    other.git(&["update-ref", "refs/heads/release", &tip]);
    assert_eq!(both.validate(|_| true, &mut read), Err(Refusal::Checkpoint));
    other.git(&["update-ref", "-d", "refs/heads/release"]);
    let mut native_calls = 0;
    let admission = Plan::prepare(&targets, 64, |_| true, &mut read).map(|_| native_calls += 1);
    assert_eq!(admission, Err(Refusal::Checkpoint));
    assert_eq!(native_calls, 0);
}

fn apply(repo: &Repo, restore: &Restore<'_>) {
    use std::{io::Write, process::Stdio};
    let mut child = repo
        .command()
        .args(&restore.args)
        .stdin(Stdio::piped())
        .spawn()
        .expect("git restore");
    let mut pipe = child.stdin.take().expect("restore input");
    if let Some(bytes) = restore.stdin {
        pipe.write_all(bytes).expect("write paths");
    }
    drop(pipe);
    assert!(child.wait().expect("restore exit").success());
}

#[test]
fn a_parent_restore_preserves_a_later_submodule_checkout_even_with_recursion_enabled() {
    let child = Repo::new();
    for scope in [Scope::Changed, Scope::AllTracked] {
        let repo = Repo::new();
        let path = "vendor/lib";
        let source = child.0.path();
        repo.git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--",
            source.to_str().unwrap(),
            path,
        ]);
        repo.git(&["submodule", "deinit", "--force", "--", path]);
        repo.git(&["commit", "-m", "record unpopulated module"]);
        repo.git(&["update-ref", "refs/heads/release", "HEAD"]);
        let before = repo.git(&["rev-parse", "HEAD"]);
        repo.git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "--",
            path,
        ]);
        repo.git(&[
            "-C",
            path,
            "switch",
            "-c",
            "local-work",
            "refs/tags/release",
        ]);
        let literal = if cfg!(unix) {
            ":(glob)*"
        } else {
            "literal name.txt"
        };
        repo.commit(
            "change module and parent",
            &[("base.txt", "updated"), (literal, "new")],
        );
        let after = repo.git(&["rev-parse", "HEAD"]);
        let edited = repo.0.path().join(path).join("pr.md");
        fs::write(&edited, b"local module changes").unwrap();
        fs::write(repo.0.path().join("pr.md"), b"outside selection").unwrap();
        repo.git(&["config", "submodule.recurse", "true"]);
        let index = repo.git(&["write-tree"]);
        let targets = [pair(&before, &after)];
        let mut read = |_: usize, args: &[&str], limit| repo.run(args, limit);
        let plan = Plan::prepare(&targets, 4096, |_| true, &mut read).unwrap();
        assert!(
            plan.selections()
                .next()
                .unwrap()
                .1
                .split(|b| *b == 0)
                .any(|name| name == path.as_bytes())
        );
        plan.validate(|_| true, &mut read).unwrap();
        let restore = plan.restores(scope).next().unwrap();
        assert_eq!(restore.position, 0);
        apply(&repo, &restore);
        assert_eq!(fs::read(&edited).unwrap(), b"local module changes");
        assert_eq!(
            repo.git(&["-C", path, "branch", "--show-current"]),
            "local-work"
        );
        assert_eq!(
            repo.git(&["-C", path, "rev-parse", "HEAD"]),
            child.git(&["rev-parse", "refs/tags/release"])
        );
        assert_eq!(repo.git(&["config", "--get", "submodule.recurse"]), "true");
        assert_eq!(repo.git(&["write-tree"]), index);
        assert!(!repo.0.path().join(literal).exists());
        assert_eq!(
            fs::read(repo.0.path().join("base.txt")).unwrap(),
            b"on base"
        );
        let expected = match scope {
            Scope::Changed => "outside selection",
            Scope::AllTracked => "current",
        };
        assert_eq!(
            fs::read_to_string(repo.0.path().join("pr.md")).unwrap(),
            expected
        );
    }
}

#[test]
fn an_empty_selection_never_widens_to_the_whole_repository() {
    let repo = Repo::new();
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["update-ref", "refs/heads/release", &before]);
    let targets = [pair(&before, &before)];
    let mut read = |_: usize, args: &[&str], limit| repo.run(args, limit);
    let plan = Plan::prepare(&targets, 0, |_| true, &mut read).unwrap();
    for scope in [Scope::Changed, Scope::AllTracked] {
        assert_eq!(plan.restores(scope).count(), 0);
    }
}

#[test]
fn a_conversation_only_rewind_never_probes_git() {
    let mut never = |_: usize, _: &[&str], _: usize| panic!("no repository");
    let plan = Plan::prepare(&[], 0, |_| panic!("no file authority"), &mut never).unwrap();
    assert_eq!(plan.selections().count(), 0);
    plan.validate(|_| panic!("no workspace"), &mut never)
        .unwrap();
}
