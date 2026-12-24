//! Real Git ranges and immutable pull request context. No network or forge.
use canonic_agent_kit::worktree::review::Review;
use std::{fs, io, process::Command};

#[path = "worktree_review/branch.rs"]
mod branch;
#[path = "worktree_review/checkpoint.rs"]
mod checkpoint;
#[path = "worktree_review/fetch.rs"]
mod fetch;
#[path = "worktree_review/files.rs"]
mod files;

#[path = "support/git.rs"]
mod git;

struct Repo(tempfile::TempDir);

#[test]
fn fixture_commits_and_fetches_do_not_start_detached_maintenance() {
    let repo = Repo::new();
    assert_eq!(repo.git(&["config", "--get", "maintenance.auto"]), "false");
    assert_eq!(repo.git(&["config", "--get", "gc.auto"]), "0");
}

impl Repo {
    fn new() -> Self {
        let repo = Self(tempfile::tempdir().expect("repository"));
        repo.git(&["init", "-b", "release"]);
        repo.commit("old", &[("pr.md", "outdated")]);
        repo.git(&["tag", "release"]);
        repo.commit("base", &[("pr.md", "current"), ("base.txt", "on base")]);
        repo.git(&["switch", "-c", "feature/example"]);
        repo.commit("topic", &[("feature.txt", "this feature")]);
        repo
    }

    fn command(&self) -> Command {
        git::command(self.0.path())
    }

    fn run(&self, args: &[&str], limit: usize) -> io::Result<Option<Vec<u8>>> {
        let output = self.command().args(args).output()?;
        if output.status.code() == Some(1) && args.first() == Some(&"rev-parse") {
            return Ok(None);
        }
        if !output.status.success() {
            return Err(io::Error::other("fixture command failed"));
        }
        if output.stdout.len() > limit {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(Some(output.stdout))
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self.run(args, 8192).expect("fixture git").expect("present");
        String::from_utf8(output).expect("text").trim().to_owned()
    }

    fn commit(&self, subject: &str, files: &[(&str, &str)]) {
        for (path, contents) in files {
            fs::write(self.0.path().join(path), contents).expect("project file");
        }
        self.git(&["add", "."]);
        self.git(&["commit", "-m", subject]);
    }
}

#[test]
fn a_branch_beats_a_same_named_tag_and_provides_both_the_template_and_range() {
    let repo = Repo::new();
    let mut read = |args: &[&str], limit| repo.run(args, limit);
    let review = Review::pin(&mut read, "release", Some("upstream")).expect("select local branch");
    assert_eq!(review.target(), "release");
    let base = repo.git(&["rev-parse", "refs/heads/release"]);
    let tip = repo.git(&["rev-parse", "HEAD"]);
    assert_eq!(review.commits(), (base.as_str(), tip.as_str()));
    assert!(review.current(&mut read).expect("unchanged"));
    // A remote may appear and HEAD may move after the writer is admitted.
    repo.git(&[
        "update-ref",
        "refs/remotes/upstream/release",
        "refs/tags/release",
    ]);
    assert!(!review.current(&mut read).expect("tracking branch appeared"));
    let local = Review::pin(&mut read, "release", None).expect("local base");
    repo.commit(
        "later",
        &[("pr.md", "working copy"), ("later.txt", "newer")],
    );
    assert!(!local.current(&mut read).expect("HEAD advanced"));
    let evidence = review
        .context(&mut read, &["missing", "pr.md"], 8192)
        .expect("pinned data");
    let template = evidence.template.expect("branch template");
    assert_eq!(template.path, "pr.md");
    assert_eq!(template.bytes, b"current");
    assert_eq!(evidence.commits, format!("{tip}\0topic\0").as_bytes());
    assert_eq!(evidence.paths, b"feature.txt\0");
    let patch = String::from_utf8(evidence.patch).expect("fixture patch");
    assert!(patch.contains("+this feature"));
    assert!(!patch.contains("on base") && !patch.contains("newer"));

    let updated = Review::pin(&mut read, "release", Some("upstream")).expect("tracking");
    assert_eq!(updated.target(), "release");
    let old = repo.git(&["rev-parse", "refs/tags/release"]);
    assert_eq!(updated.commits().0, old);
    let explicit = Review::pin(&mut read, "refs/heads/release", Some("upstream")).expect("exact");
    assert_eq!(explicit.commits().0, base);
    repo.git(&["tag", "other", &old]);
    let legacy = Review::pin(&mut read, "other", None).expect("short form");
    assert_eq!(legacy.commits().0, old);
}

#[test]
fn failures_never_change_the_target_and_private_evidence_is_all_or_nothing() {
    let repo = Repo::new();
    let mut read = |args: &[&str], limit| repo.run(args, limit);
    let review = Review::pin(&mut read, "release", None).expect("pin");
    assert!(Review::pin(&mut read, "release~1", None).is_err());
    assert!(Review::pin(&mut read, "absent", None).is_err());
    let mut blocked = |args: &[&str], limit| {
        if args
            .iter()
            .any(|arg| arg.starts_with("refs/remotes/") && arg.ends_with("^{commit}"))
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        repo.run(args, limit)
    };
    assert!(matches!(
        Review::pin(&mut blocked, "release", Some("origin")),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied
    ));
    assert!(review.context(&mut read, &["../outside"], 8192).is_err());
    assert!(review.context(&mut read, &["pr.md"], 2).is_err());
    assert!(
        review
            .context(&mut read, &[], 8192)
            .expect("skip")
            .template
            .is_none()
    );
    let mut unbounded = |_: &[&str], _: usize| Ok(Some(vec![0; 3]));
    assert!(review.context(&mut unbounded, &[], 2).is_err());
    let mut linked = |_: &[&str], _: usize| {
        Ok(Some(
            format!("120000 blob {}\tpr.md\0", "a".repeat(40)).into_bytes(),
        ))
    };
    assert!(review.context(&mut linked, &["pr.md"], 8192).is_err());
}
