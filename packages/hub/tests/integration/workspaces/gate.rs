//! Installed Gate CLI acceptance in a disposable Gate main worktree that holds
//! its Hub project state.

use super::*;

struct Fixture {
    temporary: TempDir,
    home: PathBuf,
    source: PathBuf,
    /// The folder Hub uses instead of `~/.hub/` for manager endpoints.
    user: PathBuf,
    child: Option<Child>,
}

impl Fixture {
    fn new() -> Self {
        let temporary = TempDir::new_in("/private/tmp").expect("create short-path Gate fixture");
        let home = temporary.path().join("home");
        let source = temporary.path().join("source");
        fs::create_dir_all(home.join(".config")).expect("create isolated XDG config");
        fs::create_dir(&source).expect("create Gate source folder");
        fs::write(home.join(".gitconfig"), "[user]\n name = Acme\n email = dev@example.com\n[commit]\n gpgsign = false\n[tag]\n gpgsign = false\n[maintenance]\n auto = false\n[gc]\n auto = 0\n[init]\n defaultBranch = main\n").expect("write isolated Git identity and maintenance settings");
        fs::write(source.join("gate.yml"), "version: 2\nrepositories:\n  a:\n    exclude: [\"/b.txt\", \".env\"]\n  b:\n    exclude: [\"/a.txt\", \".env\"]\n").expect("write two-repository Gate policy");
        fs::write(source.join("hub.yml"), "version: 2\ncheckout:\n  provider: gate\n  copy:\n    .env: true\n    deps: true\nsandbox:\n  mode: write_guard\ncommands:\n  probe:\n    command: [\"/usr/bin/true\"]\n").expect("write guarded Hub recipe and copy patterns");
        fs::write(source.join(".gitignore"), "deps/\n").expect("ignore dependency fixture");
        fs::write(source.join("a.txt"), "committed a\n").expect("write repository a baseline");
        fs::write(source.join("b.txt"), "committed b\n").expect("write repository b baseline");
        fs::write(source.join(".env"), "LOCAL=disposable\n").expect("write unowned local fixture");
        fs::create_dir(source.join("deps")).expect("create ignored dependency folder");
        fs::write(source.join("deps/library.txt"), "fixture dependency\n")
            .expect("write ignored dependency fixture");
        let mut fixture = Self {
            user: temporary.path().join("u"),
            temporary,
            home,
            source,
            child: None,
        };
        fixture.gate(&fixture.source, &["init"]);
        for repository in ["a", "b"] {
            fixture.gate(&fixture.source, &["add", "-r", repository, "--all"]);
            fixture.gate(
                &fixture.source,
                &["commit", "-r", repository, "-m", "Fixture baseline"],
            );
        }
        fixture.start();
        fixture
    }

    fn command(&self, executable: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(executable);
        for (key, _) in std::env::vars_os().filter(|(key, _)| {
            let name = key.to_string_lossy();
            ["GIT_", "GATE_", "HUB_"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        }) {
            command.env_remove(key);
        }
        command
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null());
        command
    }

    fn hub_command(&self) -> Command {
        let mut command = self.command(env!("CARGO_BIN_EXE_hub"));
        command
            .env("HUB_TEST_USER_DIR", &self.user)
            .arg("--json")
            .arg("--project")
            .arg(&self.source);
        command
    }

    fn decode(output: &std::process::Output, description: &str) -> Value {
        assert!(
            output.status.success(),
            "{description}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&output.stdout).expect(description);
        assert_eq!(value["ok"], true, "{description}: {value}");
        value["data"].clone()
    }

    fn gate(&self, root: &Path, args: &[&str]) -> Value {
        let output = self
            .command("gate")
            .current_dir(root)
            .arg("--json")
            .args(args)
            .output()
            .expect("run installed Gate CLI");
        Self::decode(&output, &format!("gate {args:?}"))
    }

    fn call(&self, args: &[&str]) -> Value {
        let output = self
            .hub_command()
            .args(args)
            .output()
            .expect("run Hub fixture client");
        Self::decode(&output, &format!("hub {args:?}"))
    }

    fn git(&self, entry: &Path, args: &[&str]) -> String {
        let output = self
            .command("git")
            .current_dir(entry)
            .args(args)
            .output()
            .expect("run Git at Gate's public entry");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("decode Git fixture response")
            .trim_end_matches('\n')
            .into()
    }

    fn start(&mut self) {
        self.child = Some(
            self.hub_command()
                .args(["manager", "start"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start owned Hub manager"),
        );
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let output = self
                .hub_command()
                .args(["manager", "status"])
                .output()
                .expect("inspect manager startup");
            if output.status.success() {
                return;
            }
            assert!(
                self.child
                    .as_mut()
                    .expect("owned startup child")
                    .try_wait()
                    .expect("observe startup child")
                    .is_none(),
                "owned Hub manager exited before readiness"
            );
            assert!(
                Instant::now() < deadline,
                "owned Hub manager did not become ready"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn stop(&mut self) {
        let output = self
            .hub_command()
            .args(["manager", "stop"])
            .output()
            .expect("request owned manager shutdown");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let mut child = self.child.take().expect("owned manager");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait().expect("observe manager shutdown") {
                assert!(status.success(), "owned Hub manager failed: {status}");
                return;
            }
            if Instant::now() >= deadline {
                child.kill().expect("stop overdue owned manager");
                child.wait().expect("reap overdue owned manager");
                panic!("owned Hub manager did not stop");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn settled(&self, mut value: Value) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        while matches!(
            value["operation"]["phase"].as_str(),
            Some("accepted" | "effect_pending")
        ) {
            assert!(
                Instant::now() < deadline,
                "Hub operation did not settle: {value}"
            );
            std::thread::sleep(Duration::from_millis(20));
            value = self.call(&[
                "operation",
                "show",
                value["operation"]["id"]
                    .as_str()
                    .expect("pending operation ID"),
            ]);
        }
        assert_eq!(value["operation"]["phase"], "succeeded", "{value}");
        assert!(value["operation"]["detail"].is_null(), "{value}");
        value
    }

    fn create(&self, name: &str) -> (String, PathBuf, Value) {
        let target = self.temporary.path().join(name);
        let result = self.settled(self.call(&[
            "workspace",
            "create",
            name,
            "--provider",
            "gate",
            "--path",
            target.to_str().expect("UTF-8 checkout fixture"),
            "--repo-from",
            "a=HEAD",
            "--repo-from",
            "b=HEAD",
        ]));
        let workspace = result["workspace"]["id"]
            .as_str()
            .expect("created Hub workspace ID")
            .to_owned();
        let report = self.gate(&target, &["worktree", "status"]);
        assert_eq!(report["ready"], true, "{report}");
        assert_eq!(
            report["location"],
            target.to_str().expect("UTF-8 checkout fixture")
        );
        (workspace, target, report)
    }

    /// Removes `workspace`, keeping the named resources, after its confirmed preview.
    fn remove(&self, workspace: &str, keep: &[&str]) {
        let mut args = vec!["workspace", "remove", "-w", workspace];
        for resource in keep {
            args.extend(["--keep", *resource]);
        }
        let preview = self.call(&args);
        assert_eq!(preview["confirmation_required"], true, "{preview}");
        let digest = preview["digest"]
            .as_str()
            .expect("removal confirmation digest");
        args.extend(["--confirm", digest]);
        self.settled(self.call(&args));
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.hub_command().args(["manager", "drain"]).output();
        let _ = self.hub_command().args(["manager", "stop"]).output();
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_secs(5);
            while child.try_wait().is_ok_and(|status| status.is_none()) && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}

fn public_entry(report: &Value, repository: &str, field: &str) -> PathBuf {
    let path = PathBuf::from(
        report["repository_details"][repository][field]
            .as_str()
            .expect("Gate public Git entry"),
    );
    assert!(path.is_absolute());
    assert!(path.is_dir());
    path
}

fn guarded_execution_updates_shared_refs(
    fixture: &Fixture,
    workspace: &str,
    report: &Value,
    source: &Path,
) {
    fixture.call(&[
        "process",
        "exec",
        "--workspace",
        workspace,
        "--",
        "/usr/bin/true",
    ]);
    let worktree = public_entry(report, "a", "worktree_entry");
    fixture.call(&[
        "process",
        "exec",
        "--workspace",
        workspace,
        "--",
        "git",
        "-C",
        worktree.to_str().expect("UTF-8 public worktree entry"),
        "update-ref",
        "refs/heads/guard-probe",
        "HEAD",
    ]);
    assert_eq!(
        fixture.git(source, &["rev-parse", "guard-probe"]),
        report["repository_details"]["a"]["head_oid"]
            .as_str()
            .expect("reported checkout HEAD")
    );
    fixture.git(source, &["update-ref", "-d", "refs/heads/guard-probe"]);
}

fn cleanup_preserves_a_preexisting_branch(fixture: &Fixture, sources: &[PathBuf; 2]) {
    fixture.git(&sources[0], &["branch", "kept", "HEAD"]);
    let kept_head = fixture.git(&sources[0], &["rev-parse", "kept"]);
    let (kept, kept_target, kept_report) = fixture.create("kept");
    assert_eq!(
        kept_report["repository_details"]["a"]["branch_created"],
        false
    );
    assert_eq!(
        kept_report["repository_details"]["b"]["branch_created"],
        true
    );
    fixture.remove(&kept, &["data"]);
    assert!(!kept_target.exists());
    assert_eq!(fixture.git(&sources[0], &["rev-parse", "kept"]), kept_head);
    assert_eq!(
        fixture.git(&sources[1], &["for-each-ref", "refs/heads/kept"]),
        ""
    );
    assert_eq!(
        fixture.gate(&fixture.source, &["worktree", "list"])["worktrees"],
        json!([])
    );
}

#[test]
#[ignore = "disposable installed Gate CLI and macOS write-guard acceptance; run the Gate acceptance campaign"]
fn installed_gate_preserves_sources_copies_files_guards_execution_and_cleans_independent_resources()
{
    let mut fixture = Fixture::new();
    fs::write(fixture.source.join("a.txt"), "dirty source a\n").expect("edit source repository a");
    fs::write(fixture.source.join("b.txt"), "staged source b\n").expect("edit source repository b");
    fixture.gate(&fixture.source, &["add", "-r", "b", "b.txt"]);
    let (workspace, target, report) = fixture.create("review");
    let sources = ["a", "b"].map(|id| public_entry(&report, id, "source_entry"));
    for id in ["a", "b"] {
        public_entry(&report, id, "worktree_entry");
        assert_eq!(report["repository_details"][id]["branch_created"], true);
    }
    let source_status = sources
        .each_ref()
        .map(|entry| fixture.git(entry, &["status", "--porcelain=v1", "-z"]));
    assert!(
        source_status[0].contains(" M a.txt"),
        "{:?}",
        source_status[0]
    );
    assert!(
        source_status[1].contains("M  b.txt"),
        "{:?}",
        source_status[1]
    );
    assert_eq!(
        fs::read_to_string(target.join("a.txt")).expect("read checked-out repository a baseline"),
        "committed a\n"
    );
    assert_eq!(
        fs::read_to_string(target.join("b.txt")).expect("read checked-out repository b baseline"),
        "committed b\n"
    );
    assert_eq!(
        fs::read_to_string(target.join(".env")).expect("read copied local fixture"),
        "LOCAL=disposable\n"
    );
    assert_eq!(
        fs::read_to_string(target.join("deps/library.txt"))
            .expect("read copied dependency fixture"),
        "fixture dependency\n"
    );
    guarded_execution_updates_shared_refs(&fixture, &workspace, &report, &sources[0]);
    fixture.remove(&workspace, &["branches", "data"]);
    assert!(!target.exists());
    fixture.stop();
    fixture.start();
    fixture.remove(&workspace, &["checkout", "data"]);
    for entry in &sources {
        assert_eq!(
            fixture.git(entry, &["for-each-ref", "refs/heads/review"]),
            ""
        );
    }
    assert_eq!(
        fixture.gate(&fixture.source, &["worktree", "list"])["worktrees"],
        json!([])
    );

    cleanup_preserves_a_preexisting_branch(&fixture, &sources);
    assert_eq!(
        sources
            .each_ref()
            .map(|entry| fixture.git(entry, &["status", "--porcelain=v1", "-z"])),
        source_status
    );
    assert_eq!(
        fs::read_to_string(fixture.source.join("a.txt")).expect("read preserved dirty source a"),
        "dirty source a\n"
    );
    assert_eq!(
        fs::read_to_string(fixture.source.join("b.txt")).expect("read preserved staged source b"),
        "staged source b\n"
    );
    assert_eq!(
        fixture.git(&sources[1], &["show", ":b.txt"]),
        "staged source b"
    );
    assert_eq!(
        fixture.git(&sources[1], &["show", "HEAD:b.txt"]),
        "committed b"
    );
    fixture.stop();
}
