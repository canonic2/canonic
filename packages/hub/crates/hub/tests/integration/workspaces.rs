//! Real manager processes, concurrent CLI clients and private Unix protocol acceptance.

#[cfg(test)]
mod agent_parity;
#[cfg(test)]
mod everyday;
#[cfg(all(test, target_os = "macos"))]
mod gate;
#[cfg(test)]
mod git;
#[cfg(test)]
mod hook_approval;
#[cfg(test)]
pub(super) mod mcp;
#[cfg(test)]
mod portability;
#[cfg(test)]
mod removal;
#[cfg(all(test, target_os = "macos"))]
mod runtime;
#[cfg(all(test, target_os = "macos"))]
mod scaling;
#[cfg(test)]
mod shield_setup;

use assert_fs::TempDir;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt, symlink},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

/// Creates a fixture project folder with a `.hub/` marker, so Hub run inside
/// it finds it, and returns its project state folder.
fn project_dir(project: &Path) -> PathBuf {
    fs::create_dir_all(project.join(".hub")).expect("create fixture project");
    project.join(".hub/local/state")
}

/// The project holding fixture project state `root` (`<project>/.hub/local/state`).
fn project_of(root: &Path) -> &Path {
    assert!(
        root.ends_with(".hub/local/state"),
        "fixture state {} is not inside a project",
        root.display()
    );
    root.ancestors()
        .nth(3)
        .expect("project state has a project")
}

/// The committed private registry of fixture project state `root`: the
/// journal's opening checkpoint with its later deltas applied, as replay
/// rebuilds it. The snapshot file holds only the opening checkpoint.
fn committed_state(root: &Path) -> Value {
    let format: Value =
        serde_json::from_slice(&fs::read(root.join("format.json")).expect("format record"))
            .expect("format JSON");
    let journal = format["files"]["journal"]
        .as_str()
        .unwrap_or("journal.jsonl");
    let mut state = Value::Null;
    for line in fs::read_to_string(root.join(journal))
        .expect("journal")
        .lines()
    {
        let delta: Value = serde_json::from_str(line).expect("journal line");
        for change in delta["changes"].as_array().expect("delta changes") {
            let path: Vec<&str> = change["path"]
                .as_array()
                .expect("change path")
                .iter()
                .map(|key| key.as_str().expect("path key"))
                .collect();
            let Some((key, parents)) = path.split_last() else {
                state = change["value"].clone();
                continue;
            };
            let parent = parents
                .iter()
                .fold(&mut state, |value, key| &mut value[*key])
                .as_object_mut()
                .expect("delta parent object");
            if change["action"] == "remove" {
                parent.remove(*key);
            } else {
                parent.insert((*key).to_owned(), change["value"].clone());
            }
        }
    }
    state
}

/// The test-owned account folder Hub uses instead of `~/.hub/` for `root`'s project.
fn user_dir(root: &Path) -> PathBuf {
    project_of(root)
        .parent()
        .expect("fixture project has a parent")
        .join("u")
}

fn fixture_owner_path(root: &Path) -> PathBuf {
    user_dir(root).join("manager-fixture-owner.lock")
}

fn private_pty(size: Option<&nix::pty::Winsize>) -> nix::pty::OpenptyResult {
    use rustix::io::{FdFlags, fcntl_setfd};
    let pty = nix::pty::openpty(size, None).unwrap();
    // A launcher inheriting its own master can keep the terminal alive after
    // the fixture dies. Only the Stdio duplicates may cross exec.
    for descriptor in [&pty.master, &pty.slave] {
        fcntl_setfd(descriptor, FdFlags::CLOEXEC).unwrap();
    }
    pty
}

/// Where Hub keeps the manager lease and sockets of project state `root`.
fn endpoints(root: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    let project = project_of(root);
    let canonical = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_owned())
        .join(".hub/local/state");
    let digest = Sha256::digest(canonical.as_os_str().as_encoded_bytes())
        .iter()
        .fold(String::new(), |mut text, byte| {
            use std::fmt::Write;
            write!(text, "{byte:02x}").expect("writing a string cannot fail");
            text
        });
    user_dir(root).join("projects").join(&digest[..16])
}

/// Hub with `root`'s test-owned per-user endpoints, selecting `root`'s project
/// with `--project` unless `args` select one, so it can run in any folder.
fn scoped(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hub"));
    command.envs(scope_env(root));
    if !args
        .iter()
        .any(|arg| *arg == "--project" || arg.starts_with("--project="))
    {
        command.arg("--project").arg(project_of(root));
    }
    command.args(args);
    command
}

/// The environment that gives Hub `root`'s test-owned per-user endpoints.
fn scope_env(root: &Path) -> Vec<(&'static str, PathBuf)> {
    let mut env = vec![("HUB_TEST_USER_DIR", user_dir(root))];
    if fixture_owner_path(root).is_file() {
        env.push(("HUB_TEST_MANAGER_FIXTURE", "1".into()));
    }
    env
}

/// The arguments that select `root`'s project from any folder.
#[cfg(target_os = "macos")]
fn project_args(root: &Path) -> [std::ffi::OsString; 2] {
    ["--project".into(), project_of(root).into()]
}

/// The shell words that run Hub against `root`'s project from any folder.
#[cfg(target_os = "macos")]
fn shell_hub(root: &Path) -> String {
    use std::fmt::Write as _;
    let mut command = String::new();
    for (name, value) in scope_env(root) {
        write!(command, "{name}='{}' ", value.display()).unwrap();
    }
    write!(
        command,
        "'{}' --project '{}'",
        env!("CARGO_BIN_EXE_hub"),
        project_of(root).display()
    )
    .unwrap();
    command
}

/// Hub run inside `root`'s project, with test-owned per-user endpoints. A
/// suite run from a Hub terminal must not hand fixture managers to that
/// terminal's session owner.
fn command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hub"));
    command
        .current_dir(project_of(root))
        .env_remove("_HUB_SESSION_OWNER")
        .envs(scope_env(root))
        .arg("--json");
    command
}

/// Hub's ordinary IPC protocol, inside the background runtime's envelopes.
const IPC: u32 = 23;

/// A fresh 32-hex request ID for fixture frames.
fn fresh_id() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let count = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after the epoch")
        .as_nanos();
    let nanos = u64::try_from(nanos).expect("nanoseconds fit until 2554");
    format!("{nanos:016x}{:08x}{count:08x}", std::process::id())
}

/// A connection to the manager's ordinary or reserved control endpoint.
fn endpoint(root: &Path, control: bool) -> UnixStream {
    let stream = UnixStream::connect(endpoints(root).join(if control {
        "control.sock"
    } else {
        "manager.sock"
    }))
    .expect("connect fixture protocol");
    // Above the manager's provider-admission bound, so admission can finish.
    stream
        .set_read_timeout(Some(Duration::from_secs(40)))
        .expect("bound fixture protocol read");
    stream
}

/// Sends one runtime frame and returns the refusal or the final result frame.
fn exchange(mut stream: &UnixStream, envelope: &Value) -> Value {
    use canonic_supervisor_kit::frame::{DEFAULT_LIMIT, read_json, write_json};
    write_json(&mut stream, envelope, DEFAULT_LIMIT).expect("write fixture request");
    let ack: Value = read_json(&mut stream, DEFAULT_LIMIT).expect("read admission");
    if ack["accepted"] != true {
        return ack;
    }
    read_json(&mut stream, DEFAULT_LIMIT).expect("read result")
}

/// One ordinary request carrying `action` under `protocol`.
fn raw_with(root: &Path, protocol: u32, action: &Value) -> Value {
    let capability =
        raw_control(root, "details", Value::Null, None)["data"]["state_capability"].clone();
    exchange(
        &endpoint(root, false),
        &json!({"protocol":protocol,"request_id":fresh_id(),"requires":[capability],"payload":{"action":action}}),
    )
}

/// One ordinary request carrying `action`.
fn raw(root: &Path, action: &Value) -> Value {
    raw_with(root, IPC, action)
}

/// One control request on the reserved endpoint.
#[expect(
    clippy::needless_pass_by_value,
    reason = "fixture callers pass json! literals"
)]
fn raw_control(root: &Path, action: &str, arguments: Value, manager: Option<&str>) -> Value {
    exchange(
        &endpoint(root, true),
        &json!({"control_version":1,"request_id":fresh_id(),"action":action,"manager_id":manager,"arguments":arguments}),
    )
}

/// Admits a foreground execution; the returned stream is its owner channel.
#[cfg(target_os = "macos")]
fn raw_owner(root: &Path, action: &Value) -> (Value, UnixStream) {
    raw_owner_compatible(root, action, true)
}

#[cfg(target_os = "macos")]
fn raw_owner_compatible(root: &Path, action: &Value, handover: bool) -> (Value, UnixStream) {
    let capability =
        raw_control(root, "details", Value::Null, None)["data"]["state_capability"].clone();
    let stream = endpoint(root, false);
    let mut requires = vec![json!("connection-handoff-v1"), capability];
    if handover {
        requires.push(json!("hub-foreground-handover-v1"));
    }
    let reply = exchange(
        &stream,
        &json!({"connection":{"protocol":IPC,"request_id":fresh_id(),
            "requires":requires,"payload":{"action":action}}}),
    );
    // Darwin refuses timeout changes once the manager closed a non-owner
    // connection; that stream already reads EOF.
    let _ = stream.set_read_timeout(None);
    (reply, stream)
}

/// Hub's error code in a reply: product errors carry it in their data,
/// runtime refusals in their code. Empty for success.
fn error_code(reply: &Value) -> &str {
    if reply["code"] == "product" {
        reply["data"]["code"].as_str().unwrap_or_default()
    } else {
        reply["code"].as_str().unwrap_or_default()
    }
}

/// `workspace remove` arguments that keep every resource: a plain registration
/// removal that needs no confirmation.
fn keep_all(workspace: &str) -> [&str; 10] {
    [
        "workspace",
        "remove",
        "-w",
        workspace,
        "--keep",
        "checkout",
        "--keep",
        "branches",
        "--keep",
        "data",
    ]
}

fn call(root: &Path, args: &[&str]) -> Value {
    let output = command(root)
        .args(args)
        .output()
        .expect("run Hub fixture client");
    assert!(
        output.status.success(),
        "Hub {args:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    serde_json::from_slice(&output.stdout).expect("decode Hub JSON envelope")
}

/// Where a fixture's own manager writes its errors, to report an early exit.
fn manager_errors(root: &Path) -> PathBuf {
    user_dir(root).join("fixture-manager.log")
}

/// Waits until a manager answers its control identity; a `child` that exits
/// first fails the fixture.
fn wait_ready(root: &Path, mut child: Option<&mut Child>) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if endpoints(root).join("control.sock").exists()
            && UnixStream::connect(endpoints(root).join("control.sock")).is_ok()
            && raw_control(root, "identity", Value::Null, None)["data"]["manager_id"].is_string()
        {
            return;
        }
        if let Some(child) = child.as_deref_mut()
            && let Some(status) = child.try_wait().expect("observe manager")
        {
            let cause = fs::read_to_string(manager_errors(root)).unwrap_or_default();
            panic!("manager exited before readiness ({status}): {cause}");
        }
        assert!(Instant::now() < deadline, "manager ready within deadline");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Waits until `root`'s manager lease is seen free; false if it is not by
/// `deadline`.
fn released(root: &Path, deadline: Instant) -> bool {
    let Ok(endpoint) = canonic_supervisor_kit::endpoint::Root::explicit(endpoints(root)) else {
        return false;
    };
    while !endpoint.leased().is_ok_and(|leased| !leased) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

struct Manager {
    /// Keeps the fixture folder, which holds the project and checkout, until drop.
    _temp: TempDir,
    root: PathBuf,
    project: PathBuf,
    checkout: PathBuf,
    child: Option<Child>,
    fixture_owner: Option<fs::File>,
    /// Executable search path for the manager, when a fixture substitutes tools.
    path: Option<std::ffi::OsString>,
    git: Option<PathBuf>,
    /// Home for the manager's agent configuration, when a fixture isolates it.
    home: Option<PathBuf>,
    /// Debug-build overrides every manager start passes on, such as a shorter
    /// handover budget for tests that wait out a lost successor.
    environment: &'static [(&'static str, &'static str)],
}

impl Manager {
    /// The fixture folder; the project stays directly inside it when renamed.
    fn temp(&self) -> &Path {
        self.project.parent().expect("fixture project folder")
    }

    fn new() -> Self {
        Self::create(false)
    }

    fn create(isolate_home: bool) -> Self {
        Self::create_with(isolate_home, &[])
    }

    #[cfg(target_os = "macos")]
    fn with_environment(environment: &'static [(&'static str, &'static str)]) -> Self {
        Self::create_with(false, environment)
    }

    fn create_with(
        isolate_home: bool,
        environment: &'static [(&'static str, &'static str)],
    ) -> Self {
        let temp = TempDir::new_in(short_parent()).expect("create short-path fixture");
        let project = temp.path().join("project");
        let root = project_dir(&project);
        let checkout = temp.path().join("checkout with spaces");
        fs::create_dir(&checkout).expect("create checkout fixture");
        fs::write(checkout.join("sentinel"), "user changes").expect("write user sentinel");
        canonic_supervisor_kit::endpoint::prepare_directory(user_dir(&root)).unwrap();
        let fixture_owner = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(fixture_owner_path(&root))
            .expect("create fixture lifetime lease");
        fixture_owner.lock().expect("hold fixture lifetime lease");
        let home = isolate_home.then(|| {
            let home = temp.path().join("home");
            fs::create_dir(&home).expect("create fixture home");
            home
        });
        let mut manager = Self {
            _temp: temp,
            root,
            project,
            checkout,
            child: None,
            fixture_owner: Some(fixture_owner),
            path: None,
            git: None,
            home,
            environment,
        };
        if let Some(home) = &manager.home {
            let mut launcher =
                isolated_command(env!("CARGO_BIN_EXE_hub"), home, "/usr/bin:/bin".as_ref());
            launcher
                .current_dir(&manager.project)
                .envs(scope_env(&manager.root))
                .arg("--json");
            manager.start_with_command(launcher, None);
        } else {
            manager.start();
        }
        manager
    }
    fn start(&mut self) {
        self.start_with_trace(None);
    }
    fn start_with_trace(&mut self, trace: Option<&Path>) {
        self.start_with_command(command(&self.root), trace);
    }

    fn start_with_command(&mut self, mut manager: Command, trace: Option<&Path>) {
        if let Some(path) = &self.path {
            manager.env("PATH", path);
        }
        if let Some(git) = &self.git {
            manager.env("HUB_GIT", git);
        }
        if let Some(trace) = trace {
            manager.env("HUB_TRACE", trace);
        }
        manager.envs(self.environment.iter().copied());
        if let Some(home) = &self.home {
            manager
                .env("HOME", home)
                .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
                .env("CODEX_HOME", home.join(".codex"));
        }
        let errors = fs::File::create(manager_errors(&self.root)).expect("create manager log");
        let child = manager
            .args(["manager", "start"])
            .stdout(Stdio::null())
            .stderr(errors)
            .spawn()
            .expect("spawn owned manager");
        self.child = Some(child);
        wait_ready(&self.root, self.child.as_mut());
    }
    /// Switches the fixture to a new project `name` beside the old one, whose
    /// state does not exist yet. The checkout stays where it is.
    fn fresh(&mut self, name: &str) {
        self.project = self.project.with_file_name(name);
        self.root = project_dir(&self.project);
    }
    fn attach_args(&self) -> Vec<String> {
        vec![
            "--project".into(),
            self.project.to_str().expect("UTF-8 project fixture").into(),
            "workspace".into(),
            "attach".into(),
            "acme".into(),
            self.checkout
                .to_str()
                .expect("UTF-8 checkout fixture")
                .into(),
        ]
    }
    fn attach(&self) -> Value {
        let args = self.attach_args();
        call(
            &self.root,
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    }
    fn kill(&mut self) {
        let mut child = self.child.take().expect("owned manager is running");
        child.kill().expect("kill owned manager");
        child.wait().expect("reap killed manager");
    }
    fn stop(&mut self) {
        call(&self.root, &["manager", "stop"]);
        let deadline = Instant::now() + Duration::from_secs(5);
        if let Some(mut child) = self.child.take() {
            while child.try_wait().expect("observe manager exit").is_none()
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            if child.try_wait().expect("observe manager exit").is_none() {
                child.kill().expect("kill manager after shutdown deadline");
                child.wait().expect("reap manager after shutdown deadline");
                panic!("manager did not shut down");
            }
        }
        // An automatically started manager has no handle here; its lease ends
        // with it.
        assert!(
            released(&self.root, deadline),
            "manager kept its lease after stopping"
        );
    }
}

fn isolated_command(executable: &str, home: &Path, path: &std::ffi::OsStr) -> Command {
    const GIT_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/xdg/git");
    let mut command = Command::new(executable);
    command
        .env_clear()
        .env("PATH", path)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .env("CODEX_HOME", home.join(".codex"))
        // Claude Code's managed settings come from the fixture, not the host.
        .env("HUB_TEST_CLAUDE_MANAGED_ROOT", home.join("managed"))
        .env("TERM", "xterm-256color")
        .env("HUB_GIT", Path::new(GIT_DIR).join("run.sh"))
        .env("GIT_CONFIG_GLOBAL", Path::new(GIT_DIR).join("config"))
        .env("GIT_CONFIG_NOSYSTEM", "1");
    command
}

impl Drop for Manager {
    fn drop(&mut self) {
        // Retire if idle, then release the fixture lease so a busy manager can
        // drain while the project still exists. This also covers auto-started
        // managers, whose subprocess handles belong to their launching CLI.
        let _ = command(&self.root).args(["manager", "stop"]).output();
        drop(self.fixture_owner.take());
        let deadline = Instant::now() + Duration::from_secs(14);
        released(&self.root, deadline);
        if let Some(child) = self.child.take() {
            let mut child = crate::owned_child::OwnedChild(child);
            while matches!(child.0.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

/// Fixtures start managers in many ways, so Cargo's checked-in test environment,
/// not each launch, keeps a hosting Hub session's owner and hints from them.
#[test]
fn fixture_managers_never_receive_the_hosting_session() {
    for name in [
        "_HUB_SESSION_OWNER",
        "HUB_WORKSPACE_ID",
        "HUB_EXECUTION_ID",
        "HUB_COMMAND_ID",
    ] {
        assert_eq!(
            std::env::var_os(name).as_deref(),
            Some("".as_ref()),
            "{name} must be emptied by .cargo/config.toml"
        );
    }
}

#[test]
fn workspace_names_are_native_to_private_ipc_and_persisted_state() {
    let mut manager = Manager::new();
    let created = manager.attach();
    let workspace = &created["data"]["workspace"];
    let id = workspace["id"].as_str().unwrap();
    assert!(created["data"].get("task").is_none());
    let private = committed_state(&manager.root);
    assert!(private.get("workspaces").is_some());
    assert!(private.get("tasks").is_none());
    let listed = raw(&manager.root, &json!({"command":"list"}));
    assert!(
        listed["data"]["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|workspace| workspace["id"] == id)
    );
    assert!(listed["data"].get("tasks").is_none());
    let selected = raw(&manager.root, &json!({"command":"status","workspace":id}));
    assert_eq!(selected["data"]["id"], id);
    let journal = fs::read(manager.root.join("journal.jsonl")).unwrap();
    let refused = raw(&manager.root, &json!({"command":"status","task":id}));
    assert!(!refused["code"].is_null(), "{refused}");
    let old_protocol = raw_with(
        &manager.root,
        8,
        &json!({"command":"status","workspace":id}),
    );
    assert_eq!(old_protocol["code"], "incompatible");
    assert_eq!(
        fs::read(manager.root.join("journal.jsonl")).unwrap(),
        journal
    );
    let current = call(&manager.root, &["workspace", "show", "-w", id]);
    assert_eq!(current["data"]["id"], id);
    manager.kill();
    manager.start();
    assert_eq!(
        call(&manager.root, &["workspace", "show", "-w", id])["data"]["id"],
        id
    );
    assert_eq!(
        fs::read_to_string(manager.checkout.join("sentinel")).unwrap(),
        "user changes"
    );
    manager.stop();
}

#[test]
fn concurrent_clients_converge_and_manager_restart_preserves_borrowed_checkout() {
    let mut manager = Manager::new();
    fs::write(
        manager.checkout.join("hub.yml"),
        "not a recipe; attachment must not parse it",
    )
    .unwrap();
    let args = manager.attach_args();
    let clients: Vec<_> = (0..8)
        .map(|_| {
            command(&manager.root)
                .args(&args)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut workspace_ids = Vec::new();
    let mut operation_ids = Vec::new();
    for child in clients {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        workspace_ids.push(response["data"]["workspace"]["id"].clone());
        operation_ids.push(response["data"]["operation"]["id"].clone());
        assert_eq!(response["data"]["operation"]["phase"], "succeeded");
    }
    assert!(workspace_ids.iter().all(|id| id == &workspace_ids[0]));
    assert!(operation_ids.iter().all(|id| id == &operation_ids[0]));
    let status = call(
        &manager.root,
        &[
            "workspace",
            "show",
            "-w",
            workspace_ids[0].as_str().unwrap(),
        ],
    );
    let data = PathBuf::from(status["data"]["data_path"].as_str().unwrap());
    fs::write(data.join("counter"), "42").unwrap();
    let before = fs::read(manager.root.join("journal.jsonl")).unwrap();
    assert_eq!(
        call(&manager.root, &["workspace", "list"])["data"]["workspaces"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        fs::read(manager.root.join("journal.jsonl")).unwrap(),
        before
    );
    let old = call(&manager.root, &["manager", "status"])["data"]["manager_id"].clone();
    manager.kill();
    manager.start();
    assert_ne!(
        call(&manager.root, &["manager", "status"])["data"]["manager_id"],
        old
    );
    assert_eq!(
        call(&manager.root, &["workspace", "show", "-w", "acme"])["data"]["state"],
        "stopped"
    );
    assert_eq!(fs::read_to_string(data.join("counter")).unwrap(), "42");
    assert_eq!(
        fs::read_to_string(manager.checkout.join("sentinel")).unwrap(),
        "user changes"
    );
    // Attachment adds only its ignored link to the project.
    assert_eq!(fs::read_dir(&manager.checkout).unwrap().count(), 3);
    assert!(manager.checkout.join(".hub/local/workspace.json").is_file());
    assert_eq!(
        fs::read_to_string(manager.checkout.join(".hub/local/.gitignore")).unwrap(),
        "*\n"
    );
    manager.stop();
    assert!(!endpoints(&manager.root).join("manager.sock").exists());
}

#[test]
fn operation_retries_cancellation_and_stale_generations_are_explicit() {
    let mut manager = Manager::new();
    let mut args = manager.attach_args();
    let request = "00000000000000000000000000000001";
    args.extend(["--request-id".into(), request.into(), "--no-wait".into()]);
    let first = call(
        &manager.root,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let generation = first["data"]["operation"]["generation_id"]
        .as_str()
        .unwrap();
    let cancel = call(
        &manager.root,
        &["operation", "cancel", request, "--generation", generation],
    );
    assert_eq!(cancel["data"]["operation"]["id"], request);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let result = call(&manager.root, &["operation", "show", request]);
        if matches!(
            result["data"]["operation"]["phase"].as_str(),
            Some("cancelled" | "succeeded")
        ) {
            break;
        }
        assert!(Instant::now() < deadline);
    }
    let retry = call(
        &manager.root,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert_eq!(retry["data"]["operation"]["id"], request);
    let output = command(&manager.root)
        .args(["operation", "cancel", request, "--generation", "wrong"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["error"]["code"], "stale_generation");
    let alias = "00000000000000000000000000000002";
    let mut duplicate = manager.attach_args();
    duplicate.extend(["--request-id".into(), alias.into()]);
    call(
        &manager.root,
        &duplicate.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    duplicate[4] = "different".into();
    let output = command(&manager.root).args(duplicate).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("request_conflict"));
    manager.stop();
}

#[test]
fn protocol_versions_frames_and_private_endpoints_refuse_without_mutation() {
    let mut manager = Manager::new();
    let before = fs::read(manager.root.join("journal.jsonl")).unwrap();
    for protocol in [99, 3, 7, 1] {
        let result = raw_with(&manager.root, protocol, &json!({"command":"list"}));
        assert_eq!(result["accepted"], false, "{result}");
        assert_eq!(result["code"], "incompatible", "{result}");
    }
    // An unknown payload is admitted as a product request and refused there,
    // without reflecting its contents.
    let unknown = exchange(
        &endpoint(&manager.root, false),
        &json!({"protocol":IPC,"request_id":fresh_id(),"requires":[raw_control(&manager.root, "details", Value::Null, None)["data"]["state_capability"]],"payload":{"unexpected":"sensitive-value"}}),
    );
    assert_eq!(error_code(&unknown), "protocol_frame", "{unknown}");
    assert!(!unknown.to_string().contains("sensitive-value"));
    let bad = exchange(
        &endpoint(&manager.root, false),
        &json!({"unexpected":"sensitive-value"}),
    );
    assert_eq!(bad["code"], "invalid", "{bad}");
    assert!(!bad.to_string().contains("sensitive-value"));
    assert_eq!(
        fs::read(manager.root.join("journal.jsonl")).unwrap(),
        before
    );
    assert_eq!(
        fs::metadata(endpoints(&manager.root).join("manager.sock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    // A second helper loses the lease and exits; the first keeps serving.
    let serving =
        raw_control(&manager.root, "identity", Value::Null, None)["data"]["manager_id"].clone();
    let second = command(&manager.root)
        .args(["manager", "start"])
        .output()
        .unwrap();
    assert!(second.status.success());
    assert_eq!(
        raw_control(&manager.root, "identity", Value::Null, None)["data"]["manager_id"],
        serving
    );
    manager.stop();
    fs::write(
        endpoints(&manager.root).join("manager.sock"),
        "foreign endpoint",
    )
    .unwrap();
    let invalid = command(&manager.root)
        .args(["manager", "start"])
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert_eq!(
        fs::read_to_string(endpoints(&manager.root).join("manager.sock")).unwrap(),
        "foreign endpoint"
    );
}

#[test]
fn other_protocols_cannot_lock_out_inspection_or_retirement() {
    let mut manager = Manager::new();
    let before = fs::read(manager.root.join("journal.jsonl")).unwrap();
    // Controls decode independently of the ordinary protocol version.
    let identity = raw_control(&manager.root, "identity", Value::Null, None);
    let incarnation = identity["data"]["manager_id"].as_str().unwrap().to_owned();
    let details = raw_control(&manager.root, "details", Value::Null, None);
    assert_eq!(details["data"]["protocol"], IPC, "{details}");
    let refused = raw_with(&manager.root, 99, &json!({"command":"list"}));
    assert_eq!(refused["code"], "incompatible", "{refused}");
    assert_eq!(
        fs::read(manager.root.join("journal.jsonl")).unwrap(),
        before
    );
    // Retirement targets the exact incarnation.
    let stale = raw_control(
        &manager.root,
        "retire_if_empty",
        Value::Null,
        Some(&fresh_id()),
    );
    assert_eq!(stale["code"], "stale_manager", "{stale}");
    // A reply can arrive before the manager settles the request it answers, and
    // retirement then asks the caller to retry.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let retired = raw_control(
            &manager.root,
            "retire_if_empty",
            Value::Null,
            Some(&incarnation),
        );
        if retired["data"]["retired"] == true {
            break;
        }
        assert!(Instant::now() < deadline, "{retired}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut child = manager.child.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "manager did not shut down");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn manager_drain_exits_the_manager_keeps_registrations_and_reports_it_stopped() {
    let mut manager = Manager::new();
    manager.attach();
    let drained = call(&manager.root, &["manager", "drain"]);
    assert_eq!(drained["data"]["drained"], true, "{drained}");
    let mut child = manager.child.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "drained manager did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!endpoints(&manager.root).join("manager.sock").exists());
    let again = call(&manager.root, &["manager", "drain"]);
    assert_eq!(again["data"]["running"], false, "{again}");
    // Registrations survive the drain.
    assert_eq!(
        call(&manager.root, &["workspace", "list"])["data"]["workspaces"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

/// `hub status` run in `cwd`, with its caller context and every phase its
/// process traced.
#[cfg(target_os = "macos")]
fn traced_context(root: &Path, cwd: &Path, trace: &Path) -> (Value, Vec<String>) {
    let output = command(root)
        .args(["status"])
        .current_dir(cwd)
        .env("HUB_TRACE", trace)
        .output()
        .expect("run Hub context");
    assert!(output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).expect("decode Hub JSON envelope");
    let data = result["data"]["caller"].clone();
    let report: Value = fs::read_to_string(trace)
        .expect("trace file")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("trace line"))
        .find(|line| line["command"] == json!(["status"]))
        .expect("context trace");
    let phases = report["phases"]
        .as_array()
        .expect("phases")
        .iter()
        .map(|phase| phase["phase"].as_str().expect("phase").to_owned())
        .collect();
    (data, phases)
}

#[cfg(target_os = "macos")]
#[test]
fn context_asks_a_running_manager_and_reads_saved_state_without_one() {
    let mut manager = Manager::new();
    let workspace = manager.attach()["data"]["workspace"]["id"].clone();
    let traces = manager.project.with_file_name("traces");
    fs::create_dir(&traces).expect("trace folder");
    let (live, phases) = traced_context(&manager.root, &manager.checkout, &traces.join("live"));
    assert_eq!(
        live["directory_workspaces"][0]["workspace_id"], workspace,
        "{live}"
    );
    assert!(
        phases.iter().any(|phase| phase == "ipc.caller"),
        "{phases:?}"
    );
    assert!(
        !phases.iter().any(|phase| phase.contains("journal.replay")),
        "a running manager answers without a replay: {phases:?}"
    );
    manager.stop();
    let (offline, phases) =
        traced_context(&manager.root, &manager.checkout, &traces.join("offline"));
    assert!(phases.iter().any(|phase| phase.contains("journal.replay")));
    assert_eq!(offline, live);
}

#[test]
fn status_reports_the_directory_workspace_and_never_starts_a_manager() {
    let mut manager = Manager::new();
    manager.stop();
    manager.fresh("status-project");
    let empty = call(&manager.root, &["status"]);
    assert_eq!(empty["data"]["workspace"], Value::Null, "{empty}");
    assert!(empty["data"]["caller"].is_object(), "{empty}");
    assert!(!manager.root.exists());
    no_manager(&manager.root);
    let id = manager.attach()["data"]["workspace"]["id"].clone();
    let inside = manager.checkout.join("src");
    fs::create_dir(&inside).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_hub"))
        .current_dir(&inside)
        .env("HUB_TEST_USER_DIR", user_dir(&manager.root))
        .args(["--json", "status"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let status: Value = serde_json::from_slice(&output.stdout).unwrap();
    let workspace = &status["data"]["workspace"];
    assert_eq!(workspace["id"], id, "{status}");
    assert_eq!(workspace["selected_by"], "directory", "{status}");
    assert!(workspace["task"].is_object(), "{status}");
    no_manager(&manager.root);
}

#[test]
fn docs_list_and_read_work_outside_any_project() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let docs = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_hub"))
            .current_dir(temp.path())
            .env("HUB_TEST_USER_DIR", temp.path().join("u"))
            .args(["--json", "docs"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let listed = docs(&["list"]);
    let path = listed["data"]["documents"][0]["path"]
        .as_str()
        .expect("a bundled page")
        .to_owned();
    let read = docs(&["read", &path]);
    assert!(
        !read["data"]["content"].as_str().unwrap().is_empty(),
        "{read}"
    );
    assert!(!temp.path().join(".hub").exists());
    assert!(!temp.path().join("u").exists());
}

/// Asserts that no manager serves `root`: only work that outlives a command starts one.
fn no_manager(root: &Path) {
    let status = command(root)
        .args(["manager", "status"])
        .output()
        .expect("run manager status");
    assert!(!status.status.success());
    let value: Value = serde_json::from_slice(&status.stdout).expect("decode Hub JSON envelope");
    assert_eq!(value["error"]["code"], "manager_unavailable", "{value}");
}

#[test]
fn concurrent_clients_register_in_process_one_at_a_time_without_a_manager() {
    let mut manager = Manager::new();
    manager.stop();
    let other = manager.project.join("second");
    fs::create_dir(&other).unwrap();
    let mut first = command(&manager.root)
        .args(["workspace", "attach", "first"])
        .arg(&manager.checkout)
        .arg("--project")
        .arg(&manager.project)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let second = command(&manager.root)
        .args(["workspace", "attach", "second"])
        .arg(&other)
        .arg("--project")
        .arg(&manager.project)
        .output()
        .unwrap();
    let first = first.wait().unwrap();
    assert!(first.success());
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stdout)
    );
    no_manager(&manager.root);
    assert_eq!(
        call(&manager.root, &["workspace", "list"])["data"]["workspaces"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn background_attach_initializes_fresh_project_state_with_its_startup_log() {
    let mut manager = Manager::new();
    manager.stop();
    manager.fresh("fresh-project");
    assert!(!manager.root.exists());
    let queued = call(
        &manager.root,
        &[
            "--project",
            manager.project.to_str().unwrap(),
            "workspace",
            "attach",
            "acme",
            manager.checkout.to_str().unwrap(),
            "--no-wait",
        ],
    );
    let operation = queued["data"]["operation"]["id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let result = call(&manager.root, &["operation", "show", operation]);
        if result["data"]["operation"]["phase"] == "succeeded" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "background attach did not finish: {result}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(manager.root.join("format.json").is_file());
    assert!(manager.root.join("manager-start.log").is_file());
    assert_eq!(
        fs::read_to_string(manager.project.join(".hub/local/.gitignore")).unwrap(),
        "*\n"
    );
    manager.stop();
    assert_eq!(
        call(&manager.root, &["workspace", "show", "-w", "acme"])["data"]["name"],
        "acme"
    );
}

#[test]
fn concurrent_background_starts_share_one_fresh_project_manager() {
    let mut manager = Manager::new();
    manager.stop();
    manager.fresh("fresh-concurrent");
    let other = manager.checkout.with_file_name("other-checkout");
    fs::create_dir(&other).unwrap();
    assert!(!manager.root.exists());
    let barrier = std::sync::Barrier::new(2);
    let queued = std::thread::scope(|scope| {
        let root = &manager.root;
        let project = &manager.project;
        let barrier = &barrier;
        let clients = [("first", &manager.checkout), ("second", &other)].map(|(name, checkout)| {
            scope.spawn(move || {
                barrier.wait();
                call(
                    root,
                    &[
                        "--project",
                        project.to_str().unwrap(),
                        "workspace",
                        "attach",
                        name,
                        checkout.to_str().unwrap(),
                        "--no-wait",
                    ],
                )
            })
        });
        clients.map(|client| client.join().unwrap())
    });
    let incarnation = call(&manager.root, &["manager", "status"])["data"]["manager_id"].clone();
    for queued in queued {
        let operation = queued["data"]["operation"]["id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let result = call(&manager.root, &["operation", "show", operation]);
            if result["data"]["operation"]["phase"] == "succeeded" {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "background attach did not finish: {result}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert_eq!(
        call(&manager.root, &["workspace", "list"])["data"]["workspaces"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        call(&manager.root, &["manager", "status"])["data"]["manager_id"],
        incarnation
    );
    assert_eq!(
        call(&manager.root, &["manager", "drain"])["data"]["drained"],
        true
    );
}

#[test]
fn registration_runs_in_process_no_wait_starts_a_manager_and_read_only_commands_never_initialize() {
    let mut manager = Manager::new();
    manager.stop();
    let result = manager.attach();
    assert_eq!(result["data"]["operation"]["phase"], "succeeded");
    no_manager(&manager.root);
    assert!(!endpoints(&manager.root).join("manager.sock").exists());
    // --no-wait asks for work that continues after the command, so it needs a manager.
    let other = manager.project.join("background");
    fs::create_dir(&other).unwrap();
    let queued = call(
        &manager.root,
        &[
            "--project",
            manager.project.to_str().unwrap(),
            "workspace",
            "attach",
            "background",
            other.to_str().unwrap(),
            "--no-wait",
        ],
    );
    let operation = queued["data"]["operation"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let deadline = Instant::now() + Duration::from_secs(10);
    while call(&manager.root, &["operation", "show", &operation])["data"]["operation"]["phase"]
        != "succeeded"
    {
        assert!(
            Instant::now() < deadline,
            "background attach did not finish"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        call(&manager.root, &["manager", "status"])["data"]["protocol"],
        IPC
    );
    call(&manager.root, &["manager", "stop"]);
    let empty = project_dir(&manager.project.with_file_name("absent"));
    let listed = command(&empty)
        .args(["workspace", "list"])
        .output()
        .unwrap();
    assert!(listed.status.success());
    let value: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(value["data"]["workspaces"], json!([]));
    assert!(!empty.exists());
    for args in [
        vec!["workspace", "show", "-w", "missing"],
        vec!["manager", "status"],
    ] {
        let result = command(&empty).args(args).output().unwrap();
        assert!(!result.status.success());
        assert!(!empty.exists());
    }
    // A checkout inside the project's private state folder is refused.
    let inside = manager.project.join(".hub/local/inside");
    fs::create_dir(&inside).unwrap();
    let result = command(&manager.root)
        .args(["workspace", "attach", "unsafe"])
        .arg(&inside)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stdout).contains("path_overlap"),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    assert!(!inside.join(".hub").exists());
}

#[test]
fn replaced_checkout_or_data_remains_visible_and_corruption_is_never_reset() {
    let mut manager = Manager::new();
    let result = manager.attach();
    let data = PathBuf::from(result["data"]["workspace"]["data_path"].as_str().unwrap());
    let storage = data.parent().unwrap();
    let moved = storage.with_extension("moved");
    fs::rename(storage, &moved).unwrap();
    symlink(&moved, storage).unwrap();
    assert_eq!(
        call(&manager.root, &["workspace", "show", "-w", "acme"])["data"]["state"],
        "recovery_required"
    );
    // A checkout is its path: a folder at that path is the checkout, and a
    // missing one is reported.
    let checkout = manager.checkout.with_extension("moved");
    fs::rename(&manager.checkout, &checkout).unwrap();
    assert_eq!(
        call(&manager.root, &["workspace", "show", "-w", "acme"])["data"]["checkout_observation"],
        "missing_or_replaced"
    );
    fs::create_dir(&manager.checkout).unwrap();
    assert_eq!(
        call(&manager.root, &["workspace", "show", "-w", "acme"])["data"]["checkout_observation"],
        "verified"
    );
    manager.stop();
    let registry = manager.root.join("registry.json");
    fs::write(&registry, "corrupt sensitive-value").unwrap();
    let result = command(&manager.root)
        .args(["workspace", "list"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(!String::from_utf8_lossy(&result.stdout).contains("sensitive-value"));
    assert_eq!(
        fs::read_to_string(&registry).unwrap(),
        "corrupt sensitive-value"
    );
    assert_eq!(
        fs::read_to_string(checkout.join("sentinel")).unwrap(),
        "user changes"
    );
}

#[test]
fn racing_in_process_registrations_and_disconnected_requests_keep_one_durable_owner() {
    let mut manager = Manager::new();
    manager.stop();
    manager.fresh("fresh-state");
    let args = manager.attach_args();
    let clients: Vec<_> = (0..4)
        .map(|_| {
            command(&manager.root)
                .args(&args)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for client in clients {
        let output = client.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    // Retried registrations settled in-process; a raw client needs a manager.
    no_manager(&manager.root);
    manager.start();
    let other = manager.checkout.with_file_name("second-checkout");
    fs::create_dir(&other).unwrap();
    let request = "00000000000000000000000000000003";
    // An admitted request outlives a client that disconnects before its result.
    let mut stream = endpoint(&manager.root, false);
    let message = json!({"protocol":IPC,"request_id":request,"requires":[raw_control(&manager.root, "details", Value::Null, None)["data"]["state_capability"]],"payload":{"action":{"command":"attach","name":"detached-client","project":manager.project,"checkout":other,"request_id":request}}});
    canonic_supervisor_kit::frame::write_json(&mut stream, &message, 1024 * 1024).unwrap();
    let ack: Value = canonic_supervisor_kit::frame::read_json(&mut stream, 1024 * 1024).unwrap();
    assert_eq!(ack["accepted"], true, "{ack}");
    drop(stream);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = command(&manager.root)
            .args(["operation", "show", request])
            .output()
            .unwrap();
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        if response["data"]["operation"]["phase"] == "succeeded" {
            break;
        }
        assert!(Instant::now() < deadline, "{response}");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        call(&manager.root, &["workspace", "list"])["data"]["workspaces"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    call(&manager.root, &["manager", "stop"]);
}

#[test]
fn invalid_project_state_and_oversized_protocol_refuse_with_safe_errors() {
    let mut manager = Manager::new();
    // An oversized frame is refused from its length prefix, before its body.
    let mut stream = endpoint(&manager.root, false);
    let length = u32::try_from(1024 * 1024 + 1).unwrap();
    stream.write_all(&length.to_be_bytes()).unwrap();
    let refused: Value =
        canonic_supervisor_kit::frame::read_json(&mut stream, 1024 * 1024).unwrap();
    assert_eq!(refused["code"], "frame_too_large", "{refused}");
    manager.stop();
    // Manager endpoints that would exceed the Unix socket path bound refuse.
    let long = user_dir(&manager.root).join("a".repeat(101));
    let checkout = manager.project.join("long");
    fs::create_dir(&checkout).unwrap();
    let result = command(&manager.root)
        .env("HUB_TEST_USER_DIR", &long)
        .args(["workspace", "attach", "long"])
        .arg(&checkout)
        .output()
        .unwrap();
    assert!(!result.status.success());
    let refused: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(refused["error"]["code"], "socket_path", "{refused}");
    let message = refused["error"]["context"]["message"].as_str().unwrap();
    for part in [
        long.to_str().unwrap(),
        "over the 100-byte limit",
        "HUB_TEST_USER_DIR to a folder of at most",
    ] {
        assert!(message.contains(part), "{refused}");
    }
    // No manager can run there, so ending one has nothing to do.
    for (verb, outcome) in [("stop", "shutdown"), ("drain", "drained")] {
        let result = command(&manager.root)
            .env("HUB_TEST_USER_DIR", &long)
            .args(["manager", verb])
            .output()
            .unwrap();
        let ended: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert!(result.status.success(), "{ended}");
        assert_eq!(ended["data"], json!({outcome:true,"running":false}));
    }
}

#[test]
fn a_launch_in_a_project_without_workspaces_names_how_to_add_one() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let project = temp.path().join("acme");
    let root = project.join(".hub/local/state");
    fs::create_dir(&project).unwrap();
    fs::write(
        project.join("hub.yml"),
        "version: 2\ncommands:\n  greet:\n    command: [/bin/echo, hello]\n",
    )
    .unwrap();
    for args in [
        ["process", "run", "greet", "-w", "qa"].as_slice(),
        &["process", "run", "greet", "-w", "qa", "--detach"],
        &["process", "run", "greet"],
        &["process", "exec", "--", "/bin/echo", "hello"],
        &["process", "exec", "-w", "qa", "--", "/bin/echo", "hello"],
        &["workspace", "remove", "-w", "qa", "--dry-run"],
    ] {
        let result = command(&root).args(args).output().unwrap();
        assert_eq!(result.status.code(), Some(1), "{args:?}");
        let refused: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(refused["error"]["code"], "workspace_not_found", "{refused}");
        let message = refused["error"]["context"]["message"].as_str().unwrap();
        assert!(message.contains("workspace create NAME"), "{refused}");
        assert!(message.contains("workspace attach NAME PATH"), "{refused}");
    }
    let mut client = mcp::Client::start(&root, &project, json!({}));
    for (tool, arguments) in [
        ("process_run", json!({"targets":["greet"]})),
        ("process_exec", json!({"command":["/bin/echo","hello"]})),
    ] {
        let refused = client.call(tool, arguments);
        assert_eq!(refused["error"]["code"], "workspace_not_found", "{refused}");
    }
    assert!(client.close().success());
    assert!(!root.exists(), "a refused launch initializes no state");
    assert!(
        !endpoints(&root).exists(),
        "a refused launch starts no manager"
    );
}

#[test]
fn a_linked_checkout_finds_its_project_and_refuses_once_the_project_is_gone() {
    let mut manager = Manager::new();
    manager.stop();
    let id = manager.attach()["data"]["workspace"]["id"].clone();
    let inside = || {
        let output = Command::new(env!("CARGO_BIN_EXE_hub"))
            .current_dir(&manager.checkout)
            .env("HUB_TEST_USER_DIR", user_dir(&manager.root))
            .args(["--json", "workspace", "show"])
            .output()
            .unwrap();
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    // No --project: the checkout's link names the project.
    assert_eq!(inside()["data"]["id"], id);
    let away = manager.project.with_file_name("moved-away");
    fs::rename(&manager.project, &away).unwrap();
    let refused = inside();
    assert_eq!(refused["error"]["code"], "project_missing", "{refused}");
    assert!(!manager.checkout.join(".hub/local/state").exists());
    fs::rename(&away, &manager.project).unwrap();
    assert_eq!(inside()["data"]["id"], id);
}

#[test]
fn a_folder_outside_any_project_refuses_without_creating_state() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_hub"))
        .current_dir(temp.path())
        .env("HUB_TEST_USER_DIR", temp.path().join("u"))
        .args(["--json", "workspace", "list"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    let value: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(value["error"]["code"], "project_required", "{value}");
    assert!(!temp.path().join(".hub").exists());
}

#[test]
fn the_removed_data_dir_flag_is_an_invalid_argument() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_hub"))
        .current_dir(temp.path())
        .env("HUB_TEST_USER_DIR", temp.path().join("u"))
        .args(["--data-dir"])
        .arg(temp.path().join("state"))
        .args(["workspace", "list"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(!temp.path().join("state").exists());
}

/// A short temporary parent, so fixture socket paths stay within Unix limits.
fn short_parent() -> &'static str {
    if cfg!(target_os = "macos") {
        "/private/tmp"
    } else {
        "/tmp"
    }
}
