//! Clap argument models for public commands and owned native workers.
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Args)]
pub struct PageArgs {
    /// Continue the same query using its opaque cursor.
    #[arg(long, value_name = "CURSOR")]
    pub cursor: Option<String>,
    /// Maximum units; ordinary lists default to 50 and permit 1 to 100.
    #[arg(long, value_name = "N")]
    pub limit: Option<u64>,
}
impl PageArgs {
    pub(crate) fn arguments(&self) -> serde_json::Value {
        canonic_mcp_kit::page::arguments(self.cursor.as_deref(), self.limit)
    }
    pub(crate) fn add_to(&self, value: &mut serde_json::Value) {
        value.as_object_mut().expect("arguments").extend(
            self.arguments()
                .as_object()
                .expect("page arguments")
                .clone(),
        );
    }
}

/// One device command and the target it names, if any.
pub struct Mobile {
    pub target: Option<String>,
    pub command: Action,
}

#[derive(Args)]
pub struct MediaFixtureArgs {
    /// Chrome only. Play a host WAV as microphone input.
    #[arg(long, value_name = "WAV", requires = "engine")]
    microphone_fixture: Option<String>,
    /// Chrome only. Stream a host Y4M or MJPEG file as camera input.
    #[arg(long, value_name = "VIDEO", requires = "engine")]
    camera_fixture: Option<String>,
}

/// Connect options for command, terminal and MCP program targets.
#[derive(Args, Default)]
pub struct ProgramConnectArgs {
    /// Start a program instead of a device: command (pipes), terminal (PTY) or mcp (MCP client).
    #[arg(long, value_parser = ["command", "terminal", "mcp"], conflicts_with = "engine")]
    pub(crate) kind: Option<String>,
    /// A binary declared under cli.binaries, or an absolute path; its arguments follow `--`.
    #[arg(long, requires = "kind")]
    pub(crate) program: Option<String>,
    /// Streamable HTTP endpoint of a running MCP server, instead of --program.
    #[arg(long, requires = "kind", conflicts_with = "program")]
    pub(crate) url: Option<String>,
    /// HTTP header NAME=VALUE for --url; repeatable.
    #[arg(long = "header", value_name = "NAME=VALUE", requires = "url")]
    pub(crate) headers: Vec<String>,
    /// Project directory holding testrun.yml; default: the current directory.
    #[arg(long, requires = "kind")]
    pub(crate) root: Option<PathBuf>,
    /// Project in testrun.yml whose cli block applies.
    #[arg(long, requires = "kind")]
    pub(crate) project: Option<String>,
    /// Configuration file to use instead of testrun.yml or .config/testrun.yml.
    #[arg(long, requires = "kind")]
    pub(crate) config: Option<PathBuf>,
    /// Fixture from cli.fixtures that seeds the run's work directory.
    #[arg(long, requires = "kind")]
    pub(crate) fixture: Option<String>,
    /// Fixture parameter NAME=VALUE; repeatable.
    #[arg(long = "param", value_name = "NAME=VALUE", requires = "fixture")]
    pub(crate) params: Vec<String>,
    /// Service fixture to start first; repeatable.
    #[arg(long = "service", value_name = "NAME", requires = "kind")]
    pub(crate) services: Vec<String>,
    /// Environment variable NAME=VALUE added after isolation; repeatable.
    #[arg(long = "env", value_name = "NAME=VALUE", requires = "kind")]
    pub(crate) env: Vec<String>,
    /// Working directory relative to the run's work directory.
    #[arg(long, requires = "kind")]
    pub(crate) cwd: Option<String>,
    /// Terminal size as COLSxROWS; default 80x24.
    #[arg(long, value_name = "COLSxROWS", requires = "kind")]
    pub(crate) size: Option<String>,
    /// command: text written to stdin, which then closes.
    #[arg(long, requires = "kind")]
    pub(crate) stdin: Option<String>,
    /// Wait this long for command output and exit (default 1000 ms, zero returns immediately).
    #[arg(long, requires = "kind", value_parser = clap::value_parser!(u64).range(0..=10000))]
    pub(crate) wait_ms: Option<u64>,
    /// Skip a declared binary's build command.
    #[arg(long, requires = "kind")]
    pub(crate) no_build: bool,
    /// mcp: protocol version; by default Testrun negotiates.
    #[arg(long, value_parser = ["2025-06-18", "2025-11-25", "2026-07-28"], requires = "kind")]
    pub(crate) protocol: Option<String>,
    /// Program arguments, after `--`.
    #[arg(last = true, requires = "program")]
    pub(crate) args: Vec<String>,
}

fn pairs(
    values: &[String],
    flag: &str,
) -> crate::error::Result<serde_json::Map<String, serde_json::Value>> {
    values
        .iter()
        .map(|pair| {
            pair.split_once('=')
                .filter(|(name, _)| !name.is_empty())
                .map(|(name, value)| (name.to_owned(), serde_json::json!(value)))
                .ok_or_else(|| {
                    crate::error::Error::invalid(format!("--{flag} takes NAME=VALUE, not `{pair}`"))
                })
        })
        .collect()
}

impl ProgramConnectArgs {
    /// The program `connect` arguments, or None without --kind.
    pub(crate) fn arguments(&self) -> Option<crate::error::Result<serde_json::Value>> {
        use serde_json::json;
        let kind = self.kind.as_ref()?;
        let build = || -> crate::error::Result<serde_json::Value> {
            let root = match &self.root {
                Some(root) => std::path::absolute(root),
                None => std::env::current_dir(),
            }
            .map_err(|error| {
                crate::error::Error::invalid(format!(
                    "Cannot resolve the project directory: {error}"
                ))
            })?;
            let mut args = json!({"kind":kind,"root":root,"build":!self.no_build});
            if let Some(ms) = self.wait_ms {
                args["waitMs"] = json!(ms);
            }
            for (field, value) in [
                ("program", &self.program),
                ("url", &self.url),
                ("project", &self.project),
                ("fixture", &self.fixture),
                ("cwd", &self.cwd),
                ("stdin", &self.stdin),
                ("protocol", &self.protocol),
            ] {
                if let Some(value) = value {
                    args[field] = json!(value);
                }
            }
            if let Some(config) = &self.config {
                args["config"] = json!(config);
            }
            if !self.args.is_empty() {
                args["args"] = json!(self.args);
            }
            if !self.services.is_empty() {
                args["services"] = json!(self.services);
            }
            for (field, values, flag) in [
                ("headers", &self.headers, "header"),
                ("params", &self.params, "param"),
                ("env", &self.env, "env"),
            ] {
                if !values.is_empty() {
                    args[field] = serde_json::Value::Object(pairs(values, flag)?);
                }
            }
            if let Some(size) = &self.size {
                let (cols, rows) = size
                    .split_once('x')
                    .and_then(|(c, r)| Some((c.parse::<u16>().ok()?, r.parse::<u16>().ok()?)))
                    .ok_or_else(|| {
                        crate::error::Error::invalid("--size takes COLSxROWS, such as 100x30")
                    })?;
                args["size"] = json!({"cols":cols,"rows":rows});
            }
            Ok(args)
        };
        Some(build())
    }
}

#[derive(Args)]
pub struct BrowserConnectionArgs {
    /// Download missing pinned browser archives for this launch.
    #[arg(long, requires = "engine", conflicts_with_all = ["channel", "attach"])]
    pub(super) download_runtime: bool,
    /// Select installed Chrome Stable or Edge Stable with --engine chrome.
    #[arg(long, value_parser = ["chrome", "msedge"], requires = "engine")]
    channel: Option<String>,
    /// Use or create a named retained browser profile.
    #[arg(long, requires = "engine", conflicts_with_all = ["borrowed_profile", "disposable_profile"])]
    profile: Option<String>,
    /// Use a closed, compatible caller-owned browser profile directory.
    #[arg(long, requires = "engine", conflicts_with = "profile")]
    borrowed_profile: Option<String>,
    /// Use the regular context of a disposable Chrome for Testing profile.
    #[arg(long, requires = "engine", conflicts_with_all = ["profile", "borrowed_profile", "attach", "channel"])]
    disposable_profile: bool,
    /// Attach to an explicit loopback ws or TLS-verified wss browser endpoint.
    #[arg(long, requires = "engine")]
    attach: Option<String>,
    /// Approved private JSON credential containing the endpoint origin and token.
    #[arg(long, requires = "attach")]
    attachment_credential: Option<String>,
    /// Private PEM CA for this endpoint's TLS connection.
    #[arg(long, requires = "attach")]
    attachment_ca: Option<String>,
    /// Adopt this exact isolated Chrome CDP context.
    #[arg(long, requires = "attach")]
    adopt_context: Option<String>,
}

impl BrowserConnectionArgs {
    pub(crate) fn add_to(&self, args: &mut serde_json::Value) {
        use serde_json::json;
        if self.download_runtime {
            args["downloadRuntime"] = json!(true);
        }
        if let Some(channel) = &self.channel {
            args["channel"] = json!(channel);
        }
        if let Some(name) = &self.profile {
            args["profile"] = json!({"kind":"retained","name":name});
        } else if let Some(path) = &self.borrowed_profile {
            args["profile"] = json!({"kind":"borrowed","path":path});
        } else if self.disposable_profile {
            args["profile"] = json!({"kind":"disposable"});
        }
        let Some(endpoint) = &self.attach else { return };
        let mut attachment = json!({"endpoint":endpoint});
        if let Some(path) = &self.attachment_credential {
            attachment["credentialPath"] = json!(path);
        }
        if let Some(path) = &self.attachment_ca {
            attachment["caPath"] = json!(path);
        }
        if let Some(id) = &self.adopt_context {
            attachment["contextId"] = json!(id);
        }
        args["attachment"] = attachment;
    }
}

impl MediaFixtureArgs {
    pub(crate) fn add_to(&self, args: &mut serde_json::Value) {
        let mut fixtures = serde_json::Map::new();
        for (name, path) in [
            ("microphonePath", &self.microphone_fixture),
            ("cameraPath", &self.camera_fixture),
        ] {
            if let Some(path) = path {
                fixtures.insert(name.into(), serde_json::json!(path));
            }
        }
        if !fixtures.is_empty() {
            args["mediaFixtures"] = fixtures.into();
        }
    }
}

/// Device and browser commands. Each command's words, joined with `_`, name
/// the MCP tool it runs.
#[derive(Subcommand)]
pub enum Action {
    /// Validate optional project settings or inspect a specific mobile --target.
    Doctor,
    /// Connect a device with --target, a browser with --engine, or a program with --kind.
    Connect {
        #[command(flatten)]
        program: Box<ProgramConnectArgs>,
        /// Launch or attach to a browser with the selected engine.
        #[arg(long, value_parser = ["chrome", "firefox", "webkit"])]
        engine: Option<String>,
        #[arg(long, value_parser = ["headless", "headed"], requires = "engine")]
        mode: Option<String>,
        #[command(flatten)]
        browser_connection: Box<BrowserConnectionArgs>,
        /// Browser context options as JSON; defaults to a 1280x720 viewport.
        #[arg(long, requires = "engine")]
        context: Option<String>,
        /// Browser proxy defaults as JSON; individual context proxy options override them.
        #[arg(long, requires = "engine")]
        proxy: Option<String>,
        #[command(flatten)]
        media_fixtures: MediaFixtureArgs,
        /// Experimental Android capture backend; screenshot is the default.
        #[arg(long, value_parser = ["screenshot", "stream"])]
        android_capture: Option<String>,
        /// Start a shut-down simulator or an android:avd: emulator; disconnect stops it.
        #[arg(long)]
        boot: bool,
        /// Show the window of an emulator started with --boot.
        #[arg(long)]
        window: bool,
        /// Physical iPhone input path: hid (default) or xctest.
        #[arg(long, value_parser = ["hid", "xctest"])]
        control_path: Option<String>,
        /// App inspected over xctest on a physical iPhone.
        #[arg(long)]
        app_id: Option<String>,
        /// Prepare the signed XCTest runner on a physical iPhone.
        #[arg(long)]
        setup: bool,
        /// Install developer support first if the iPhone needs it.
        #[arg(long)]
        prepare_support: bool,
        /// Apple signing team for this connection only; does not change the host default.
        #[arg(long)]
        runner_team_id: Option<String>,
        /// Runner bundle ID for this connection only; Xcode adds .xctrunner.
        #[arg(long)]
        runner_bundle_id: Option<String>,
    },
    /// Release the --target device, or the only connected one, for every client.
    Disconnect {
        /// Program targets: save the session as a workflow at this .yml or .yaml path; never overwrites.
        #[arg(long, value_name = "PATH")]
        save_goal: Option<String>,
        /// Program targets: keep the run root for inspection.
        #[arg(long)]
        keep_root: bool,
    },
    /// Show connected devices and their last action, one action with --action-id, or a program --target's state.
    ///
    /// A program --target reports its exit, findings and applied isolation.
    Status {
        #[command(flatten)]
        page: PageArgs,
        #[arg(long)]
        action_id: Option<String>,
        /// Wait up to 30000 ms for a device or browser to finish preparation and pending work.
        #[arg(long, value_parser = clap::value_parser!(u64).range(0..=30000))]
        wait_ms: Option<u64>,
        /// Include browser resources and the full operation-summary list.
        #[arg(long)]
        include_details: bool,
        /// Page retained device actions or browser operations for the selected target.
        #[arg(long, conflicts_with_all = ["action_id", "include_details", "endpoint"])]
        history: bool,
        #[arg(long, hide = true)]
        endpoint: Option<PathBuf>,
        #[arg(long, hide = true, requires = "endpoint")]
        command_id: Option<String>,
    },
    /// Screenshot a device or submit a browser screenshot with --target and --page.
    Observe {
        /// Browser page reference as JSON; requires a browser --target.
        #[arg(long)]
        page: Option<String>,
        #[arg(long, value_parser = ["fast", "evidence"])]
        profile: Option<String>,
        /// Program targets: read output after this nextCursor.
        #[arg(long)]
        cursor: Option<String>,
        /// Terminal or command target: save a PNG and an inspectable frame.
        #[arg(long)]
        screenshot: bool,
        /// Program targets: maximum output bytes (default 16384).
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=262144))]
        limit: Option<u64>,
    },
    /// Perform one JSON action, or several in order, on the connected device or the --target.
    ///
    /// Devices and browsers take up to 8 actions. A browser --target submits
    /// typed actions asynchronously without implicit screenshots.
    ///
    /// A program --target takes up to 32: type, press, paste, resize, signal,
    /// click and close_stdin, or mcp_list, mcp_call, mcp_request and mcp_answer.
    /// Each action is an object whose "action" key names it, for example
    /// '[{"action":"type","text":"demo"},{"action":"press","keys":["Enter"]}]',
    /// '{"action":"resize","cols":100,"rows":30}',
    /// '{"action":"mcp_list","what":"tools"}' (what: tools, resources, prompts
    /// or templates) or
    /// '{"action":"mcp_call","tool":"greet","arguments":{"name":"Ada"}}'.
    ///
    /// On a physical iPhone over HID, the first type_text or key action attaches a
    /// hardware keyboard, and iOS hides the on-screen keyboard until disconnect.
    /// Screens with a focused field then show no keyboard, so keyboard layout,
    /// keyboard types, suggestions and dismissal are not observable in this mode.
    /// Disconnecting removes it; --control-path xctest attaches no hardware keyboard.
    Act {
        actions: String,
        /// Browser batch identity for deduplication and status.
        #[arg(long)]
        action_id: Option<String>,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=900000))]
        timeout_ms: Option<u64>,
        /// Return only the final screenshot.
        #[arg(long)]
        final_only: bool,
        #[arg(long, value_parser = ["fast", "evidence"])]
        profile: Option<String>,
    },
    /// Request cancellation of one or more browser actions without undoing dispatched work.
    Cancel {
        #[arg(long = "action-id", required = true)]
        action_ids: Vec<String>,
    },
    /// Wait until a condition holds, without sending input.
    ///
    /// A device or browser takes a JSON array of 1..8 conditions and waits
    /// until any of them holds.
    ///
    /// A program --target takes exactly one condition as a JSON object, such
    /// as '{"text":"Ready"}', '{"idleMs":500}', '{"exit":0}' or
    /// '{"message":"notifications/progress"}', and waits up to 600000 ms. It
    /// returns the newest output that no earlier result returned. Add "cursor"
    /// with an earlier nextCursor to get the output after it, "limit" to
    /// return fewer bytes, or "compact":true to leave out repeated output.
    Wait {
        conditions: String,
        #[arg(long, default_value = "10000", value_parser = clap::value_parser!(u64).range(0..=600000))]
        timeout_ms: u64,
        #[arg(long)]
        allow_partial: bool,
    },
    /// List iOS simulators, physical iPhones and Android devices and emulators.
    #[command(subcommand)]
    Target(TargetCommand),
    /// Show the Developer Mode setting on a physical iPhone.
    #[command(subcommand)]
    DeveloperMode(DeveloperModeCommand),
    /// Install the developer support a physical iPhone needs for testing.
    #[command(subcommand)]
    DeveloperSupport(DeveloperSupportCommand),
    /// Read the accessibility tree of the device's screen.
    #[command(subcommand)]
    Ui(UiCommand),
    /// List, install or uninstall apps on the device.
    #[command(subcommand)]
    App(AppCommand),
    /// Show or change whether the agent or a local viewer controls input.
    #[command(subcommand)]
    Control(ControlCommand),
    /// Measure the device's audio output.
    #[command(subcommand)]
    Audio(AudioCommand),
    /// Show media sessions or send media commands.
    #[command(subcommand)]
    Media(MediaCommand),
    /// Show or change the Android media volume.
    #[command(subcommand)]
    Volume(VolumeCommand),
    /// Change the Android device's network.
    #[command(subcommand)]
    Network(NetworkCommand),
    /// Read the iOS simulator's clipboard.
    #[command(subcommand)]
    Clipboard(ClipboardCommand),
    /// Start, inspect or stop a live video preview of an iOS device.
    #[command(subcommand)]
    Preview(PreviewCommand),
    /// Start, inspect or stop a screen recording.
    #[command(subcommand)]
    Recording(RecordingCommand),
    /// Prepare, connect and control isolated Chrome, Firefox and WebKit browsers.
    #[command(subcommand)]
    Browser(BrowserCommand),
    /// The user's manager for one data root; clients start it.
    #[command(hide = true)]
    ManagedOwner {
        #[arg(long)]
        root: PathBuf,
        #[cfg(target_os = "macos")]
        #[arg(long, hide = true)]
        handover: bool,
    },
    #[cfg(target_os = "macos")]
    #[command(hide = true)]
    ManagedProgram {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        generation: uuid::Uuid,
        #[arg(long)]
        target_id: String,
    },
    #[cfg(target_os = "macos")]
    #[command(hide = true)]
    ManagedDevice {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        generation: uuid::Uuid,
        #[arg(long)]
        target_id: String,
    },
    #[cfg(target_os = "macos")]
    #[command(hide = true)]
    ManagedBrowser {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        generation: uuid::Uuid,
        #[arg(long)]
        target_id: String,
    },
    #[cfg(target_os = "macos")]
    #[command(hide = true)]
    ManagedPublish,
    /// Advanced: retain a foreground controller for explicit socket clients.
    #[command(hide = true)]
    Session {
        #[arg(long, value_parser = ["screenshot", "stream"])]
        android_capture: Option<String>,
        #[arg(long)]
        boot: bool,
        #[arg(long)]
        window: bool,
        #[arg(long)]
        runner_team_id: Option<String>,
        #[arg(long)]
        runner_bundle_id: Option<String>,
        #[arg(long, value_parser = ["hid", "xctest"])]
        control_path: Option<String>,
        #[arg(long)]
        app_id: Option<String>,
        #[arg(long)]
        setup: bool,
        #[arg(long)]
        directory: Option<PathBuf>,
        #[arg(long, default_value = "300000", value_parser = clap::value_parser!(u64).range(1000..=600000))]
        idle_timeout_ms: u64,
        #[arg(long, value_parser = ["evidence", "fast"])]
        observation_profile: Option<String>,
    },
    /// Advanced: execute steps using an explicit retained socket.
    #[command(hide = true)]
    Batch {
        #[arg(long)]
        endpoint: PathBuf,
        #[arg(long)]
        command_id: Option<String>,
        #[arg(long)]
        no_observe: bool,
        #[arg(long, conflicts_with = "no_observe")]
        observe_after_each: bool,
        #[arg(long, value_parser = ["evidence", "fast"])]
        observation_profile: Option<String>,
        steps: String,
    },
    /// Advanced: finalize an explicit retained socket.
    #[command(hide = true)]
    Close {
        #[arg(long)]
        endpoint: PathBuf,
    },
}

#[derive(Subcommand)]
pub enum TargetCommand {
    /// List iOS simulators, physical iPhones and Android devices and emulators.
    List {
        #[command(flatten)]
        page: PageArgs,
        #[arg(long)]
        state: Option<String>,
        #[arg(long, value_parser = ["simulator", "device", "android"])]
        kind: Option<String>,
        /// Also check each physical device's readiness.
        #[arg(long)]
        probe: bool,
        /// Print only identity, state and readiness.
        #[arg(long)]
        compact: bool,
    },
}

#[derive(Subcommand)]
pub enum DeveloperModeCommand {
    /// Show the Developer Mode setting on the --target iPhone; the user turns it on and confirms the restart.
    Reveal,
}

#[derive(Subcommand)]
pub enum DeveloperSupportCommand {
    /// Download and install developer support on the unlocked --target iPhone.
    Install,
}

#[derive(Subcommand)]
pub enum UiCommand {
    /// Print the screen's accessibility tree.
    Snapshot {
        #[command(flatten)]
        page: PageArgs,
        #[command(flatten)]
        scope: Scope,
        #[arg(long)]
        allow_partial: bool,
    },
    /// Find on-screen elements by identifier, role or label substring.
    Find {
        #[arg(long)]
        identifier: Option<String>,
        #[arg(long)]
        role: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[command(flatten)]
        page: PageArgs,
        #[command(flatten)]
        scope: Scope,
        #[arg(long)]
        allow_partial: bool,
    },
    /// Read one element from a JSON {query} or {snapshotId, elementId}.
    Read {
        element: String,
        #[arg(long)]
        allow_partial: bool,
    },
}

#[derive(Subcommand)]
pub enum AppCommand {
    /// List the apps on the device that can be opened, with their home-screen names.
    List {
        #[command(flatten)]
        page: PageArgs,
        /// Also list apps that cannot be opened, such as Android system packages.
        #[arg(long)]
        all: bool,
        /// Show only apps whose name or app ID contains this text, ignoring case.
        #[arg(long)]
        name: Option<String>,
    },
    /// Install one or more local .app or .apk files; --replace updates an installed app without uninstalling it.
    Install {
        #[arg(
            required_unless_present = "artifact_ref",
            conflicts_with = "artifact_ref"
        )]
        paths: Vec<PathBuf>,
        /// Retained artifact from a build in this workspace.
        #[arg(long)]
        artifact_ref: Option<String>,
        #[arg(long)]
        replace: bool,
        /// Android: answer a Google Play Protect security-check prompt shown during the install.
        #[arg(long, value_parser = ["fail", "dont_send", "send"], default_value = "fail")]
        play_protect: String,
    },
    /// Uninstall one or more apps and their data.
    Uninstall {
        #[arg(required = true)]
        app_ids: Vec<String>,
    },
}

#[derive(Subcommand)]
pub enum ControlCommand {
    /// Show whether the agent or a local viewer controls input.
    Status,
    /// Give input control to the agent or a local viewer.
    Acquire {
        /// Browser viewer's exact page reference as JSON; omit for agent control.
        #[arg(long)]
        page: Option<String>,
        #[arg(value_parser = ["agent", "viewer"])]
        owner: String,
        #[arg(long)]
        viewer_id: Option<String>,
        #[arg(long)]
        expected_version: u64,
    },
    /// Release input control while screenshots and recordings continue.
    Release {
        #[arg(long)]
        expected_version: u64,
    },
}

#[derive(Subcommand)]
pub enum AudioCommand {
    /// Measure the device's audio output; Android needs --accept-route-change.
    Probe {
        #[arg(long, default_value = "2000", value_parser = clap::value_parser!(u64).range(100..=10000))]
        duration_ms: u64,
        #[arg(long)]
        retain_clip: bool,
        #[arg(long)]
        accept_route_change: bool,
    },
}

#[derive(Subcommand)]
pub enum MediaCommand {
    /// Show the Android device's media sessions and playback state.
    Status,
    /// Send one media command to an Android --media-session or the iOS --system-player.
    Send {
        #[arg(value_parser = ["play", "pause", "play_pause", "next", "previous", "stop", "volume_up", "volume_down"])]
        command: String,
        #[arg(
            long,
            conflicts_with = "system_player",
            required_unless_present = "system_player"
        )]
        media_session: Option<String>,
        #[arg(long)]
        system_player: bool,
        #[arg(long)]
        observe_for_ms: Option<u64>,
    },
}

#[derive(Subcommand)]
pub enum VolumeCommand {
    /// Show the Android music-stream volume, or a --media-session's.
    Get {
        #[arg(long)]
        media_session: Option<String>,
    },
    /// Set the Android music-stream volume, or a --media-session's.
    Set {
        #[arg(long)]
        media_session: Option<String>,
        #[arg(long, conflicts_with = "adjust", required_unless_present = "adjust")]
        value: Option<u32>,
        #[arg(long, value_parser = ["up", "down"])]
        adjust: Option<String>,
        #[arg(long)]
        observe_for_ms: Option<u64>,
    },
}

#[derive(Subcommand)]
pub enum NetworkCommand {
    /// Turn the Android device's network off or on; it stays that way until you change it.
    Set {
        #[arg(value_parser = ["offline", "online"])]
        mode: String,
        /// airplane (default; also turns Bluetooth off) or radios (Wi-Fi and mobile data).
        #[arg(long, value_parser = ["airplane", "radios"])]
        method: Option<String>,
        /// Milliseconds to wait for the switches to read back (1000..60000).
        #[arg(long, value_parser = clap::value_parser!(u64).range(1000..=60000))]
        timeout_ms: Option<u64>,
    },
}

#[derive(Subcommand)]
pub enum ClipboardCommand {
    /// Print the text on the connected iOS simulator's clipboard.
    Read,
}

#[derive(Subcommand)]
pub enum PreviewCommand {
    /// Start a live video preview of the connected iOS device and print its ID.
    Start {
        #[arg(long, value_parser = ["h264", "jpeg", "hevc"])]
        format: Option<String>,
    },
    /// Show one or more live previews' health, size and frame age.
    Status {
        #[arg(required = true)]
        preview_ids: Vec<String>,
    },
    /// Stop one or more live previews.
    Stop {
        #[arg(required = true)]
        preview_ids: Vec<String>,
    },
}

#[derive(Subcommand)]
pub enum RecordingCommand {
    /// Start recording the connected device's screen to an MP4 and print its ID.
    Start {
        #[arg(long, value_parser = clap::value_parser!(u64).range(100..=600000))]
        max_duration_ms: Option<u64>,
    },
    /// Show one or more recordings' progress or finished files.
    Status {
        #[arg(required = true)]
        recording_ids: Vec<String>,
    },
    /// Stop one or more recordings and save their MP4s.
    Stop {
        #[arg(required = true)]
        recording_ids: Vec<String>,
    },
}

#[derive(Subcommand)]
pub enum BrowserCommand {
    /// List private Chrome, Firefox and WebKit availability without launching.
    List {
        #[command(flatten)]
        page: PageArgs,
        /// Include the full capability contract for each engine.
        #[arg(long)]
        include_details: bool,
    },
    /// Check browser host support and private dependencies.
    Doctor {
        #[arg(long = "engine", required = true, value_parser = ["chrome", "firefox", "webkit"])]
        engines: Vec<String>,
        /// Include the engine's full capability contract.
        #[arg(long)]
        include_details: bool,
    },
    /// Launch a browser or attach to an explicit browser endpoint.
    Connect {
        #[arg(long,value_parser=["chrome","firefox","webkit"])]
        engine: String,
        #[arg(long,value_parser=["headless","headed"],default_value="headless")]
        mode: String,
        #[command(flatten)]
        browser_connection: Box<BrowserConnectionArgs>,
        /// Browser proxy defaults as JSON.
        #[arg(long)]
        proxy: Option<String>,
        /// Allow downloads into the browser's private incoming directory.
        #[arg(long)]
        downloads: bool,
        /// Enable touchscreen emulation for the initial context.
        #[arg(long)]
        touch: bool,
        #[command(flatten)]
        media_fixtures: MediaFixtureArgs,
    },
    /// Snapshot a cleared local fixture and return its registered browser reference.
    FixtureRegister {
        path: PathBuf,
        #[arg(long)]
        mime_type: String,
        #[arg(long,value_parser=["synthetic_generated","blank_template","seed_asset"])]
        provenance: String,
        #[arg(long)]
        cleared_by: String,
        #[arg(long)]
        clearance_method: String,
    },
    /// Show preparation, browser resources or one lifecycle operation.
    Status {
        #[command(flatten)]
        page: PageArgs,
        #[arg(long)]
        operation_id: Option<String>,
        /// Wait up to 30000 ms for browser preparation or a pending operation.
        #[arg(long,default_value="0",value_parser=clap::value_parser!(u64).range(0..=30000))]
        wait_ms: u64,
        /// Include browser resources and the full operation-summary list.
        #[arg(long)]
        include_details: bool,
        /// Page retained browser operations for the selected target.
        #[arg(long, conflicts_with_all = ["operation_id", "include_details"])]
        history: bool,
        /// Omit lost and closing browsers and failed preparations from the list.
        #[arg(long, conflicts_with_all = ["operation_id", "history"])]
        active_only: bool,
    },
    /// Send one JSON resource, page, environment or diagnostic request and print its operation ID.
    Send {
        request: String,
        #[command(flatten)]
        page: PageArgs,
        #[arg(long)]
        operation_id: Option<String>,
        #[arg(long,default_value="30000",value_parser=clap::value_parser!(u64).range(1..=900000))]
        timeout_ms: u64,
    },
    /// Request cancellation without replaying dispatched browser work.
    Cancel {
        #[arg(long = "operation-id", required = true)]
        operation_ids: Vec<String>,
    },
    /// Close one browser while keeping the other connected targets.
    Disconnect,
}

/// The part of the screen an accessibility read covers: the whole display by
/// default, or one app or the system UI, which physical iPhones over XCTest need.
#[derive(Args)]
pub struct Scope {
    /// Read only this app.
    #[arg(long, conflicts_with = "system")]
    pub app_id: Option<String>,
    /// Read only the system UI.
    #[arg(long)]
    pub system: bool,
}
impl Scope {
    pub(crate) fn value(&self) -> serde_json::Value {
        match (&self.app_id, self.system) {
            (Some(app), _) => serde_json::json!({"kind":"app","appId":app}),
            (None, true) => serde_json::json!({"kind":"system"}),
            (None, false) => serde_json::json!({"kind":"display"}),
        }
    }
}
/// A `ui_find` query from an identifier, a role and a label substring.
pub(crate) fn find_query(
    identifier: Option<String>,
    role: Option<String>,
    label: Option<String>,
) -> serde_json::Value {
    let mut query = serde_json::json!({});
    if let Some(identifier) = identifier {
        query["identifier"] = serde_json::json!(identifier);
    }
    if let Some(role) = role {
        query["role"] = serde_json::json!(role);
    }
    if let Some(label) = label {
        query["label"] = serde_json::json!({"text":label,"mode":"substring"});
    }
    query
}
/// Inspection and recovery through the user's manager.
#[derive(Subcommand)]
pub enum ManagerCommand {
    /// Show the manager's identity and its connected devices and browsers.
    Status,
    /// List what keeps devices or the manager from being released.
    Blockers,
    /// Run unfinished releases now: the --target device's, or every blocker's.
    Retry,
    /// Show a retry operation.
    #[command(subcommand)]
    Operation(ManagerOperationCommand),
    /// Stop the manager if no device or client needs it.
    Stop,
    /// Refuse new connections, release every device and stop.
    Drain,
}
#[derive(Subcommand)]
pub enum ManagerOperationCommand {
    /// Show one or more retry operations by ID.
    Show {
        #[arg(required = true)]
        operation_ids: Vec<String>,
    },
}

#[derive(Parser)]
#[command(
    name = "testrun",
    version,
    about = "QA for mobile devices, isolated browser sessions and command-line programs, from the command line or as an MCP server"
)]
pub struct CommandLine {
    /// Print one JSON result or error, with no prompts or human notices.
    #[arg(long, global = true)]
    pub json: bool,
    /// Target from `target list`, such as simulator:UDID, device:SERIAL or android:SERIAL; repeatable on multi-target commands.
    #[arg(long = "target", global = true)]
    pub(super) targets: Vec<String>,
    #[command(subcommand)]
    pub(super) command: Command,
}
#[derive(Subcommand)]
pub(super) enum Command {
    /// Install the latest stable release of the command.
    Update {
        /// Show whether an update is available without installing it.
        #[arg(long)]
        check: bool,
    },
    /// Read the bundled guides.
    #[command(subcommand)]
    Docs(DocsCommand),
    /// Detect apps and create optional project settings. Reuse existing settings.
    Init(super::init::Options),
    /// Install, repair or remove Testrun's agent integration (project scope by default).
    Setup(super::setup::SetupOptions),
    /// Initialize, validate or inspect optional test-build configuration.
    Config {
        /// Project directory that holds the configuration.
        #[arg(long, alias = "root", global = true, default_value = ".")]
        project: PathBuf,
        /// Configuration file to use instead of testrun.yml or .config/testrun.yml.
        #[arg(long, global = true)]
        config: Option<PathBuf>,
        #[command(subcommand)]
        command: super::builds::ConfigCommand,
    },
    /// Start, inspect or cancel test-app builds.
    #[command(subcommand)]
    Build(BuildCommand),
    /// Inspect project readiness or run a declared development task.
    Project {
        /// Configuration file to use instead of testrun.yml or .config/testrun.yml.
        #[arg(long, global = true)]
        config: Option<PathBuf>,
        #[command(subcommand)]
        command: super::projects::ProjectCommand,
    },
    /// Collect and inspect bounded application diagnostic evidence.
    #[command(subcommand)]
    Diagnostics(super::diagnostics::DiagnosticCommand),
    /// Run goal files for command, terminal and MCP programs.
    #[command(subcommand)]
    Suite(SuiteCommand),
    /// Accept the pending snapshots a suite run wrote.
    #[command(subcommand)]
    Snapshot(SnapshotCommand),
    /// Run Testrun's MCP server or register it with agents.
    #[command(subcommand)]
    Mcp(McpCommand),
    /// Save website logins by name. Passwords stay in your password manager or system store.
    #[command(subcommand)]
    Credential(canonic_connection_kit::setup::Command),
    /// Choose where your settings are kept, such as a folder that iCloud Drive or Dropbox syncs.
    #[command(subcommand)]
    Storage(canonic_storage_kit::command::Command),
    /// Check local development signing and choose the default XCTest signing team.
    #[command(subcommand)]
    Signing(SigningCommand),
    /// End this host task's hold on devices.
    #[command(subcommand)]
    Task(TaskCommand),
    /// Inspect the manager's devices and blockers and recover releases.
    Manager {
        #[command(subcommand)]
        command: ManagerCommand,
    },
    #[command(flatten)]
    Mobile(Action),
    #[command(hide = true)]
    NativeIdentity(Native),
    #[command(hide = true)]
    NativeInput {
        #[command(flatten)]
        native: Native,
        #[arg(long)]
        identity: String,
    },
    #[command(hide = true)]
    NativeSource(Native),
    #[command(hide = true)]
    NativeVerifyVideo {
        #[arg(long)]
        path: PathBuf,
    },
    #[command(hide = true)]
    NativeAccessibility(Native),
}
/// Where goal files live.
#[derive(Args, Clone, Debug, Default)]
pub(super) struct GoalLocation {
    /// Goal files or directories; default: goals.paths in testrun.yml, or goals/.
    pub(super) goals: Vec<String>,
    /// Project directory holding testrun.yml.
    #[arg(long, default_value = ".")]
    pub(super) root: PathBuf,
    /// Project in testrun.yml whose cli and goals blocks apply.
    #[arg(long)]
    pub(super) project: Option<String>,
    /// Configuration file to use instead of testrun.yml or .config/testrun.yml.
    #[arg(long)]
    pub(super) config: Option<PathBuf>,
}

fn goal_argument(pair: &str) -> Result<(String, String), String> {
    pair.split_once('=')
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .ok_or_else(|| "use NAME=VALUE".to_owned())
}

#[derive(Subcommand)]
pub(super) enum SuiteCommand {
    /// Run goals in parallel isolated runs; exits 1 when a goal fails.
    Run {
        #[command(flatten)]
        location: GoalLocation,
        /// Value of an argument goals declare; repeatable. Set secrets as TESTRUN_SECRET_NAME variables.
        #[arg(long = "arg", value_name = "NAME=VALUE", value_parser = goal_argument)]
        args: Vec<(String, String)>,
        /// Run only goals with this tag; repeatable.
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Run only goals whose path contains this text.
        #[arg(long)]
        filter: Option<String>,
        /// Run one shard, INDEX/TOTAL (1-based).
        #[arg(long, value_name = "INDEX/TOTAL")]
        shard: Option<String>,
        /// Goals run at once; default: up to 8.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=64))]
        jobs: Option<u32>,
        /// Retries of a failed goal; a goal that passes on retry is flaky.
        #[arg(long, value_parser = clap::value_parser!(u32).range(0..=5))]
        retries: Option<u32>,
        /// Write new and changed snapshots in place; refused under CI.
        #[arg(long)]
        update_snapshots: bool,
        /// Write junit.xml, ctrf.json, summary.json and failure evidence here.
        #[arg(long, value_name = "DIR")]
        report_dir: Option<PathBuf>,
        /// Remove the run roots of failed goals too.
        #[arg(long)]
        no_keep_failed: bool,
    },
}

#[derive(Subcommand)]
pub(super) enum SnapshotCommand {
    /// Render an asciinema v2 recording locally without running the program.
    Render {
        /// A .cast recording with output and optional resize events.
        recording: std::path::PathBuf,
        /// Stop at this elapsed millisecond. Defaults to the end.
        #[arg(long)]
        at_ms: Option<u64>,
    },
    /// Promote pending snapshots of the selected goals.
    Accept {
        #[command(flatten)]
        location: GoalLocation,
        /// Accept only this snapshot name; repeatable.
        #[arg(long = "name")]
        names: Vec<String>,
    },
}

#[derive(Subcommand)]
pub(super) enum BuildCommand {
    /// Read a bounded private operation log; it may contain project secrets.
    Log {
        operation_id: String,
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
        #[arg(long,default_value="16384",value_parser=clap::value_parser!(u64).range(1..=65536))]
        limit: u64,
    },
    /// Build an app, optionally install it and launch it on --target.
    Start(Box<super::builds::Options>),
    /// Show a retained test-app build without repeating it.
    Status {
        #[arg(conflicts_with = "submission_id")]
        operation_id: Option<String>,
        #[arg(long)]
        submission_id: Option<String>,
        #[arg(long,default_value="50",value_parser=clap::value_parser!(u64).range(1..=100))]
        limit: u64,
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
    },
    /// Cancel one or more builds or stop before their next device stage.
    Cancel {
        #[arg(
            required_unless_present = "submission_ids",
            conflicts_with = "submission_ids"
        )]
        operation_ids: Vec<String>,
        #[arg(long = "submission-id")]
        submission_ids: Vec<String>,
    },
}
#[derive(Subcommand)]
pub(super) enum McpCommand {
    /// Serve newline-delimited MCP over stdin/stdout.
    Serve {
        /// Validate server registration and list tools without opening stdio; add --json for their full schemas.
        #[arg(long)]
        check: bool,
    },
    /// Install, repair or remove Testrun's MCP registration; testrun setup is the primary entry point.
    Setup(super::setup::SetupOptions),
}
#[derive(Subcommand)]
pub(super) enum SigningCommand {
    /// Check local development signing and save the default XCTest signing team.
    Setup {
        /// Save this eligible team as the host default.
        #[arg(long)]
        runner_team_id: Option<String>,
        /// Build the runner under this bundle ID instead of com.canonic.testrun.RunnerTests.TEAM,
        /// for a team that must use an App ID it registered itself.
        #[arg(long, conflicts_with = "default_runner_bundle_id")]
        runner_bundle_id: Option<String>,
        /// Go back to the runner's default bundle ID for the saved team.
        #[arg(long)]
        default_runner_bundle_id: bool,
        /// Return structured choices instead of prompting, even in a terminal.
        #[arg(long)]
        non_interactive: bool,
    },
}
#[derive(Subcommand)]
pub(super) enum TaskCommand {
    /// End the host task; devices stay connected for other clients.
    Stop,
}
#[derive(Args)]
pub(super) struct Native {
    #[arg(long)]
    pub(super) developer: String,
    #[arg(long)]
    pub(super) id: String,
}

impl CommandLine {
    /// Whether this invocation owns the MCP stdin reader rather than a device runtime.
    #[must_use]
    pub fn is_mcp_server(&self) -> bool {
        matches!(
            self.command,
            Command::Mcp(McpCommand::Serve { check: false })
        )
    }
    /// Whether results and errors use JSON: `--json`, or a hidden entry point
    /// whose owned clients read a fixed protocol.
    #[must_use]
    pub fn machine_output(&self) -> bool {
        self.json
            || matches!(
                self.command,
                Command::Mobile(
                    Action::Session { .. }
                        | Action::ManagedOwner { .. }
                        | Action::Batch { .. }
                        | Action::Close { .. }
                        | Action::Status {
                            endpoint: Some(_),
                            ..
                        }
                )
            )
    }
}

/// Bundled documentation commands, with the same arguments as MCP.
#[derive(Debug, Clone, clap::Subcommand)]
pub(super) enum DocsCommand {
    /// List bundled page paths and titles.
    List {
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..=canonic_mcp_kit::docs::MAX_ROWS))]
        limit: Option<u64>,
    },
    /// Search bundled guides for lines matching all terms.
    Search {
        query: String,
        #[arg(long)]
        path: Option<String>,
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..=canonic_mcp_kit::docs::MAX_ROWS))]
        limit: Option<u64>,
    },
    /// Read lines of a bundled guide.
    Read {
        path: String,
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
        /// Number of lines to skip before reading.
        #[arg(long, value_name = "N", conflicts_with = "cursor", value_parser = clap::value_parser!(u64).range(0..=canonic_mcp_kit::docs::MAX_PAGE_BYTES as u64))]
        offset: Option<u64>,
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..=canonic_mcp_kit::docs::MAX_READ_LINES))]
        limit: Option<u64>,
    },
}

impl DocsCommand {
    pub(crate) fn tool(&self) -> (&'static str, serde_json::Value) {
        use canonic_mcp_kit::page::arguments;
        use serde_json::json;
        match self {
            Self::List { cursor, limit } => ("docs_list", arguments(cursor.as_deref(), *limit)),
            Self::Search {
                query,
                path,
                cursor,
                limit,
            } => {
                let mut args = arguments(cursor.as_deref(), *limit);
                args["query"] = json!(query);
                if let Some(path) = path {
                    args["path"] = json!(path);
                }
                ("docs_search", args)
            }
            Self::Read {
                path,
                cursor,
                offset,
                limit,
            } => {
                let mut args = arguments(cursor.as_deref(), *limit);
                args["path"] = json!(path);
                if let Some(offset) = offset {
                    args["offset"] = json!(offset);
                }
                ("docs_read", args)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn update_check_needs_no_target() {
        use clap::Parser as _;
        let cli = super::CommandLine::try_parse_from(["testrun", "update", "--check", "--json"])
            .expect("update");
        assert!(cli.machine_output() && cli.targets.is_empty());
        assert!(matches!(
            cli.command,
            super::Command::Update { check: true }
        ));
    }

    #[test]
    fn named_project_selectors_preserve_legacy_forms() {
        use super::CommandLine;
        use clap::Parser;
        for arguments in [
            vec!["testrun", "project", "list", "--root", "."],
            vec!["testrun", "project", "show", "mobile", "--root", "."],
            vec![
                "testrun",
                "project",
                "status",
                "mobile",
                "--profile",
                "dev",
                "--root",
                ".",
            ],
            vec![
                "testrun",
                "project",
                "start",
                "mobile",
                "--profile",
                "dev",
                "--root",
                ".",
                "--task",
                "build",
            ],
            vec!["testrun", "project", "status", "ios-dev", "--project", "."],
            vec![
                "testrun", "build", "start", "dev", "--app", "mobile", "--root", ".",
            ],
            vec!["testrun", "config", "schema", "--version", "1"],
            vec!["testrun", "config", "check", "--root", "."],
        ] {
            assert!(
                CommandLine::try_parse_from(arguments.clone()).is_ok(),
                "{arguments:?}"
            );
        }
        assert!(
            CommandLine::try_parse_from(["testrun", "project", "status", "mobile", "--root", "."])
                .is_err()
        );
    }
    #[test]
    fn shared_browser_verbs_parse_without_changing_mobile_defaults() {
        use super::{Action, Command, CommandLine};
        use clap::Parser;
        for arguments in [
            vec!["testrun", "connect", "--engine", "firefox"],
            vec![
                "testrun",
                "act",
                "[{\"action\":\"page_list\"}]",
                "--target",
                "browser:Acme",
                "--timeout-ms",
                "5000",
            ],
            vec![
                "testrun",
                "observe",
                "--target",
                "browser:Acme",
                "--page",
                "{}",
            ],
            vec![
                "testrun",
                "status",
                "--target",
                "browser:Acme",
                "--action-id",
                "Acme",
                "--wait-ms",
                "30000",
            ],
            vec![
                "testrun",
                "cancel",
                "--target",
                "browser:Acme",
                "--action-id",
                "Acme",
            ],
        ] {
            CommandLine::try_parse_from(arguments).unwrap();
        }
        let parsed =
            CommandLine::try_parse_from(["testrun", "connect", "--target", "android:Acme"])
                .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Mobile(Action::Connect {
                engine: None,
                mode: None,
                ..
            })
        ));
        assert!(CommandLine::try_parse_from(["testrun", "connect", "--mode", "headed"]).is_err());
    }
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> CommandLine {
        CommandLine::try_parse_from(std::iter::once("testrun").chain(args.iter().copied())).unwrap()
    }
    #[test]
    fn browser_media_fixture_flags_are_shared_by_both_connect_commands() {
        for mut words in [vec!["connect"], vec!["browser", "connect"]] {
            words.extend([
                "--engine",
                "chrome",
                "--microphone-fixture",
                "Acme speech.wav",
                "--camera-fixture",
                "Acme video.y4m",
            ]);
            let Command::Mobile(action) = parse(&words).command else {
                panic!("Expected connect");
            };
            let options = match action {
                Action::Connect { media_fixtures, .. }
                | Action::Browser(BrowserCommand::Connect { media_fixtures, .. }) => media_fixtures,
                _ => panic!("Expected connect"),
            };
            let mut args = serde_json::json!({});
            options.add_to(&mut args);
            assert_eq!(
                args["mediaFixtures"],
                serde_json::json!({
                    "microphonePath":"Acme speech.wav","cameraPath":"Acme video.y4m"
                })
            );
        }
        assert!(
            CommandLine::try_parse_from([
                "testrun",
                "connect",
                "--target",
                "simulator:acme",
                "--microphone-fixture",
                "audio.wav"
            ])
            .is_err()
        );
    }

    #[test]
    fn browser_attachment_and_profile_flags_are_shared_by_both_connect_commands() {
        for words in [
            vec!["connect", "--engine", "chrome", "--disposable-profile"],
            vec![
                "browser",
                "connect",
                "--engine",
                "chrome",
                "--disposable-profile",
            ],
        ] {
            let Command::Mobile(action) = parse(&words).command else {
                panic!("Expected connect");
            };
            let options = match action {
                Action::Connect {
                    browser_connection, ..
                }
                | Action::Browser(BrowserCommand::Connect {
                    browser_connection, ..
                }) => browser_connection,
                _ => panic!("Expected browser connect"),
            };
            let mut args = serde_json::json!({});
            options.add_to(&mut args);
            assert_eq!(args, serde_json::json!({"profile":{"kind":"disposable"}}));
        }
        for mut words in [vec!["connect"], vec!["browser", "connect"]] {
            words.extend([
                "--engine",
                "chrome",
                "--attach",
                "ws://127.0.0.1:9222/devtools/browser/acme",
                "--adopt-context",
                "acme",
            ]);
            let Command::Mobile(action) = parse(&words).command else {
                panic!("Expected connect");
            };
            let options = match action {
                Action::Connect {
                    browser_connection, ..
                }
                | Action::Browser(BrowserCommand::Connect {
                    browser_connection, ..
                }) => browser_connection,
                _ => panic!("Expected browser connect"),
            };
            let mut args = serde_json::json!({});
            options.add_to(&mut args);
            assert_eq!(
                args,
                serde_json::json!({"attachment":{
                    "endpoint":"ws://127.0.0.1:9222/devtools/browser/acme","contextId":"acme"
                }})
            );
        }
        assert!(
            CommandLine::try_parse_from([
                "testrun",
                "connect",
                "--engine",
                "chrome",
                "--profile",
                "acme",
                "--borrowed-profile",
                "/private/tmp/acme",
            ])
            .is_err()
        );
    }

    #[test]
    fn launch_proxy_arguments_require_browser_scope_and_preserve_json() {
        let proxy =
            "{\"server\":\"http://127.0.0.1:8080\",\"username\":\"Acme\",\"password\":\"example\"}";
        for arguments in [
            vec!["connect", "--engine", "chrome", "--proxy", proxy],
            vec![
                "browser", "connect", "--engine", "firefox", "--proxy", proxy,
            ],
        ] {
            let Command::Mobile(action) = parse(&arguments).command else {
                panic!("Expected browser launch");
            };
            let selected = match action {
                Action::Connect { proxy, .. }
                | Action::Browser(BrowserCommand::Connect { proxy, .. }) => proxy,
                _ => panic!("Expected browser launch"),
            };
            assert_eq!(selected.as_deref(), Some(proxy));
        }
        for arguments in [
            vec!["testrun", "connect", "--proxy", proxy],
            vec![
                "testrun",
                "connect",
                "--target",
                "android:Acme",
                "--proxy",
                proxy,
            ],
            vec![
                "testrun", "browser", "connect", "--engine", "chrome", "--proxy",
            ],
        ] {
            assert!(CommandLine::try_parse_from(arguments).is_err());
        }
        let catalog = crate::catalog::tools();
        for name in ["browser_connect", "connect"] {
            let tool = catalog.iter().find(|tool| tool["name"] == name).unwrap();
            crate::schema::validate(&tool["inputSchema"],&serde_json::json!({"engine":"chrome","mode":"headless","proxy":{"server":"127.0.0.1:8080"}})).unwrap();
            assert!(crate::schema::validate(&tool["inputSchema"],&serde_json::json!({"targetId":"android:Acme","proxy":{"server":"127.0.0.1:8080"}})).is_err());
        }
    }
    #[test]
    fn only_mcp_stdio_uses_nonblocking_runtime_shutdown() {
        assert!(parse(&["mcp", "serve"]).is_mcp_server());
        for args in [
            vec!["mcp", "serve", "--check"],
            vec!["target", "list"],
            vec!["manager", "status"],
            vec!["signing", "setup"],
        ] {
            assert!(!parse(&args).is_mcp_server());
        }
    }
    #[test]
    fn hidden_protocol_entry_points_always_use_machine_output() {
        for args in [
            vec!["close", "--endpoint", "/tmp/acme/control.sock"],
            vec!["batch", "--endpoint", "/tmp/acme/control.sock", "[]"],
            vec!["status", "--endpoint", "/tmp/acme/control.sock"],
            vec!["managed-owner", "--root", "/tmp/acme"],
            vec!["session"],
        ] {
            let input = parse(&args);
            assert!(!input.json && input.machine_output(), "{args:?}");
        }
        for args in [
            vec!["status"],
            vec!["target", "list"],
            vec!["signing", "setup"],
        ] {
            assert!(!parse(&args).machine_output(), "{args:?}");
        }
    }
    #[test]
    fn machine_output_is_explicit_and_global() {
        assert!(!parse(&["target", "list"]).json);
        for args in [
            vec!["--json", "target", "list"],
            vec!["target", "list", "--json"],
            vec!["signing", "setup", "--json"],
            vec!["manager", "blockers", "--json"],
        ] {
            assert!(parse(&args).json);
        }
    }
    #[test]
    fn signing_setup_is_independent_of_target_and_accepts_an_unattended_default_selection() {
        let CommandLine {
            targets,
            command:
                Command::Signing(SigningCommand::Setup {
                    runner_team_id,
                    runner_bundle_id,
                    default_runner_bundle_id,
                    non_interactive,
                }),
            ..
        } = parse(&[
            "signing",
            "setup",
            "--runner-team-id",
            "ACME000001",
            "--runner-bundle-id",
            "com.example.acme.RunnerTests",
            "--non-interactive",
        ])
        else {
            panic!("Expected signing setup");
        };
        assert!(targets.is_empty());
        assert_eq!(runner_team_id.as_deref(), Some("ACME000001"));
        assert_eq!(
            runner_bundle_id.as_deref(),
            Some("com.example.acme.RunnerTests")
        );
        assert!(!default_runner_bundle_id);
        assert!(non_interactive);
        parse(&["signing", "setup"]);
        parse(&["signing", "setup", "--default-runner-bundle-id"]);
        assert!(
            CommandLine::try_parse_from([
                "testrun",
                "signing",
                "setup",
                "--runner-bundle-id",
                "com.example.acme.RunnerTests",
                "--default-runner-bundle-id",
            ])
            .is_err()
        );
        for args in [["setup", "ios"], ["signing", "android"]] {
            assert!(CommandLine::try_parse_from(std::iter::once("testrun").chain(args)).is_err());
        }
    }
    #[test]
    fn setup_and_mcp_setup_default_to_project_and_keep_explicit_selection() {
        for prefix in [vec!["setup"], vec!["mcp", "setup"]] {
            let mut preview_args = prefix.clone();
            preview_args.extend([
                "--agent",
                "codex",
                "--agent",
                "claude",
                "--dry-run",
                "--json",
            ]);
            let input = parse(&preview_args);
            assert!(input.json);
            let setup = match input.command {
                Command::Setup(setup) | Command::Mcp(McpCommand::Setup(setup)) => setup,
                _ => panic!("Expected setup command for {prefix:?}"),
            };
            assert!(setup.project.is_none());
            assert_eq!(setup.options.scope, crate::agent_setup::Scope::Project);
            assert_eq!(setup.options.agents, ["codex", "claude"]);
            assert!(setup.options.dry_run);
            assert!(!setup.options.yes);

            let mut project_args = prefix.clone();
            project_args.extend(["--project", "acme-app", "--agent", "codex", "--dry-run"]);
            let setup = match parse(&project_args).command {
                Command::Setup(setup) | Command::Mcp(McpCommand::Setup(setup)) => setup,
                _ => panic!("Expected setup command for {prefix:?}"),
            };
            assert_eq!(setup.project, Some(PathBuf::from("acme-app")));
            assert_eq!(setup.options.agents, ["codex"]);

            let mut remove_args = prefix.clone();
            remove_args.extend(["--scope", "user", "--remove", "--agent", "kimi", "--yes"]);
            let setup = match parse(&remove_args).command {
                Command::Setup(setup) | Command::Mcp(McpCommand::Setup(setup)) => setup,
                _ => panic!("Expected setup command for {prefix:?}"),
            };
            assert_eq!(setup.options.scope, crate::agent_setup::Scope::User);
            assert!(setup.options.remove && setup.options.yes);
        }
        for args in [vec!["serve"], vec!["setup", "mcp"]] {
            assert!(CommandLine::try_parse_from(std::iter::once("testrun").chain(args)).is_err());
        }
    }
    #[test]
    fn reset_tool_permissions_is_exposed_by_testrun_setup() {
        for prefix in [vec!["setup"], vec!["mcp", "setup"]] {
            let mut args = prefix.clone();
            args.extend([
                "--agent",
                "codex",
                "--reset-tool-permissions",
                "--dry-run",
                "--json",
            ]);
            let input = parse(&args);
            let setup = match input.command {
                Command::Setup(setup) | Command::Mcp(McpCommand::Setup(setup)) => setup,
                _ => panic!("Expected setup command for {prefix:?}"),
            };
            assert!(setup.options.reset_tool_permissions && setup.options.dry_run && input.json);

            let mut conflict = vec!["testrun"];
            conflict.extend(prefix);
            conflict.extend(["--reset-tool-permissions", "--remove"]);
            assert!(CommandLine::try_parse_from(conflict).is_err());
        }
    }
    #[test]
    fn browser_commands_use_explicit_engines_and_strict_bounded_request_envelopes() {
        for args in [
            vec!["browser", "list"],
            vec!["browser", "connect", "--engine", "chrome"],
            vec!["browser", "doctor", "--engine", "chrome"],
            vec!["connect", "--engine", "chrome"],
            vec!["browser", "connect", "--engine", "firefox"],
            vec!["browser", "connect", "--engine", "firefox", "--downloads"],
            vec![
                "browser",
                "fixture-register",
                "Acme.csv",
                "--mime-type",
                "text/csv",
                "--provenance",
                "synthetic_generated",
                "--cleared-by",
                "Acme QA",
                "--clearance-method",
                "Generated",
            ],
            vec![
                "browser", "connect", "--engine", "webkit", "--mode", "headed",
            ],
            vec!["browser", "send", "{\"operation\":\"page_list\"}"],
            vec!["browser", "status", "--wait-ms", "30000"],
        ] {
            parse(&args);
        }
        for args in [
            vec!["browser", "connect", "--engine", "chromium"],
            vec!["browser", "connect"],
            vec!["browser", "status", "--wait-ms", "30001"],
            vec!["browser", "send", "{}", "--timeout-ms", "0"],
            vec!["browser", "operation", "{}"],
            vec!["browser-list"],
        ] {
            assert!(CommandLine::try_parse_from(std::iter::once("testrun").chain(args)).is_err());
        }
    }

    /// Published tools have matching commands; onboarding uses the top-level
    /// init workflow instead of spelling its MCP operation names.
    #[test]
    fn every_published_tool_has_the_matching_command() {
        let command = CommandLine::command();
        let path = |name: &str| -> Vec<String> {
            let mut words = Vec::new();
            let mut current = &command;
            let mut rest = match name {
                "project_init" | "project_init_preview" => "init",
                _ => name,
            };
            'words: while !rest.is_empty() {
                let mut subcommands: Vec<_> = current
                    .get_subcommands()
                    .filter(|sub| !sub.is_hide_set())
                    .collect();
                // Prefer the longest command name that matches the remaining words.
                subcommands.sort_by_key(|sub| std::cmp::Reverse(sub.get_name().len()));
                for sub in subcommands {
                    let word = sub.get_name().replace('-', "_");
                    if rest == word || rest.starts_with(&format!("{word}_")) {
                        words.push(sub.get_name().to_owned());
                        rest = rest[word.len()..].trim_start_matches('_');
                        current = sub;
                        continue 'words;
                    }
                }
                return Vec::new();
            }
            assert!(
                !current.has_subcommands(),
                "{name} names a command group, not a command"
            );
            words
        };
        for tool in crate::catalog::tools() {
            let name = tool["name"].as_str().unwrap();
            assert!(!path(name).is_empty(), "{name} has no matching command");
        }
        for (name, words) in [
            ("target_list", vec!["target", "list"]),
            ("browser_send", vec!["browser", "send"]),
            ("developer_mode_reveal", vec!["developer-mode", "reveal"]),
            ("build_start", vec!["build", "start"]),
            ("project_discover", vec!["project", "discover"]),
            ("project_init", vec!["init"]),
            ("project_init_preview", vec!["init"]),
            ("docs_read", vec!["docs", "read"]),
            ("act", vec!["act"]),
        ] {
            assert_eq!(path(name), words, "{name}");
        }
    }

    #[test]
    fn collection_tools_and_commands_publish_both_paging_arguments() {
        let command = CommandLine::command();
        let tools = crate::catalog::tools();
        for (name, path) in [
            ("target_list", vec!["target", "list"]),
            ("app_list", vec!["app", "list"]),
            ("project_list", vec!["project", "list"]),
            ("project_discover", vec!["project", "discover"]),
            ("browser_list", vec!["browser", "list"]),
            ("browser_status", vec!["browser", "status"]),
            ("status", vec!["status"]),
            ("ui_find", vec!["ui", "find"]),
            ("ui_snapshot", vec!["ui", "snapshot"]),
            ("diagnostics_read", vec!["diagnostics", "read"]),
            ("diagnostics_query", vec!["diagnostics", "query"]),
            ("build_log", vec!["build", "log"]),
            ("build_status", vec!["build", "status"]),
            ("docs_list", vec!["docs", "list"]),
            ("docs_search", vec!["docs", "search"]),
            ("docs_read", vec!["docs", "read"]),
        ] {
            let tool = tools
                .iter()
                .find(|tool| tool["name"] == name)
                .expect("published tool");
            canonic_mcp_kit::schema::PreparedSchema::new(&tool["inputSchema"])
                .expect("valid collection schema");
            let mut cli = &command;
            for part in path {
                cli = cli.find_subcommand(part).expect("matching CLI command");
            }
            for field in ["cursor", "limit"] {
                assert!(
                    !tool["inputSchema"]["properties"][field].is_null(),
                    "{name}: {field}"
                );
                assert!(
                    cli.get_arguments().any(|arg| arg.get_long() == Some(field)),
                    "{name}: --{field}"
                );
            }
        }
        for operation in ["events_read", "diagnostics_read"] {
            let request = crate::browser::contract::schemas();
            let branches = request["request"]["$defs"]["browserRequest"]["oneOf"]
                .as_array()
                .expect("browser operations");
            let branch = branches
                .iter()
                .find(|branch| branch["properties"]["operation"]["const"] == operation)
                .expect("read operation");
            let properties = if operation == "diagnostics_read" {
                &branch["properties"]["query"]["properties"]
            } else {
                &branch["properties"]
            };
            for field in ["cursor", "limit"] {
                assert!(!properties[field].is_null(), "browser {operation}: {field}");
            }
        }
    }

    #[test]
    fn commands_are_noun_verb_with_one_global_target() {
        let mut command = CommandLine::command();
        let help = command.render_long_help().to_string();
        for hidden in ["session", "batch", "close", "managed-owner", "native-input"] {
            assert!(
                !help
                    .lines()
                    .any(|line| line.trim_start().starts_with(hidden)),
                "{hidden}"
            );
        }
        for flat in [
            "targets-list",
            "apps-list",
            "app-install",
            "ui-find",
            "media-control",
            "network-set",
            "build-status",
            "task-end",
        ] {
            assert!(
                CommandLine::try_parse_from(["testrun", flat]).is_err(),
                "{flat}"
            );
        }
        let CommandLine {
            targets,
            command: Command::Mobile(Action::Act { actions, .. }),
            ..
        } = parse(&["act", "--target", "simulator:Acme", "{\"action\":\"tap\"}"])
        else {
            panic!("Expected act")
        };
        assert_eq!(targets, vec!["simulator:Acme"]);
        assert_eq!(actions, "{\"action\":\"tap\"}");
        // Clients name no session: every client reaches the same devices.
        assert!(CommandLine::try_parse_from(["testrun", "status", "--session", "acme"]).is_err());
        let CommandLine {
            targets,
            command:
                Command::Manager {
                    command: ManagerCommand::Retry,
                },
            ..
        } = parse(&["manager", "retry", "--target", "device:Acme"])
        else {
            panic!("Expected manager retry")
        };
        assert_eq!(targets, vec!["device:Acme"]);
        let CommandLine {
            command:
                Command::Manager {
                    command:
                        ManagerCommand::Operation(ManagerOperationCommand::Show { operation_ids }),
                },
            ..
        } = parse(&["manager", "operation", "show", "acme-1"])
        else {
            panic!("Expected manager operation show")
        };
        assert_eq!(operation_ids, vec!["acme-1"]);
        parse(&["manager", "stop"]);
        assert!(CommandLine::try_parse_from(["testrun", "manager", "retire"]).is_err());
        let CommandLine {
            command: Command::Config { project, .. },
            ..
        } = parse(&["config", "check", "--project", "/example/acme"])
        else {
            panic!("Expected config check")
        };
        assert_eq!(project, PathBuf::from("/example/acme"));
    }

    #[test]
    fn media_destination_is_one_explicit_choice() {
        let CommandLine {
            command:
                Command::Mobile(Action::Media(MediaCommand::Send {
                    media_session,
                    system_player,
                    ..
                })),
            ..
        } = parse(&["media", "send", "pause", "--media-session", "acme-1"])
        else {
            panic!("Expected media send")
        };
        assert_eq!(media_session.as_deref(), Some("acme-1"));
        assert!(!system_player);
        for args in [
            vec!["testrun", "media", "send", "pause"],
            vec![
                "testrun",
                "media",
                "send",
                "pause",
                "--system-player",
                "--media-session",
                "acme-1",
            ],
        ] {
            assert!(CommandLine::try_parse_from(args).is_err());
        }
    }

    #[test]
    fn commands_start_without_environment_configuration_and_reject_unknown_flags() {
        for args in [
            vec!["testrun", "mcp", "serve"],
            vec!["testrun", "connect", "--target", "device:Acme"],
            vec!["testrun", "observe", "--target", "android:Acme"],
        ] {
            CommandLine::try_parse_from(args).unwrap();
        }
        for args in [
            vec!["testrun", "mcp", "serve", "--config", "unused.json"],
            vec!["testrun", "connect", "--id", "device:Acme"],
            vec!["testrun", "ios", "connect"],
            // A retained command ID means nothing without its endpoint.
            vec!["testrun", "status", "--command-id", "acme-1"],
        ] {
            assert!(CommandLine::try_parse_from(args).is_err());
        }
        CommandLine::try_parse_from([
            "testrun",
            "status",
            "--endpoint",
            "/example/acme.sock",
            "--command-id",
            "acme-1",
        ])
        .unwrap();
        let CommandLine {
            command:
                Command::Mobile(Action::Connect {
                    runner_team_id,
                    setup,
                    ..
                }),
            ..
        } = parse(&[
            "connect",
            "--target",
            "device:Acme",
            "--setup",
            "--runner-team-id",
            "ACMETEAM",
        ])
        else {
            panic!("Expected connect")
        };
        assert!(setup);
        assert_eq!(runner_team_id.as_deref(), Some("ACMETEAM"));
    }

    #[test]
    fn connect_android_capture_is_explicit_and_rejects_unknown_modes() {
        for (argument, expected) in [
            (None, None),
            (Some("screenshot"), Some("screenshot")),
            (Some("stream"), Some("stream")),
        ] {
            let mut arguments = vec!["testrun", "connect", "--target", "android:Acme"];
            if let Some(mode) = argument {
                arguments.extend(["--android-capture", mode]);
            }
            let parsed = CommandLine::try_parse_from(arguments).unwrap();
            let Command::Mobile(Action::Connect {
                android_capture, ..
            }) = parsed.command
            else {
                panic!("Expected connect")
            };
            assert_eq!(android_capture.as_deref(), expected);
        }
        assert!(
            CommandLine::try_parse_from([
                "testrun",
                "connect",
                "--target",
                "android:Acme",
                "--android-capture",
                "auto"
            ])
            .is_err()
        );
    }
}
#[cfg(test)]
mod documentation_tests {
    use super::*;
    use clap::{CommandFactory, Parser};

    #[test]
    fn docs_cli_maps_cursor_and_limit_to_shared_tools() {
        let command = CommandLine::command();
        let docs_group = command.find_subcommand("docs").unwrap();
        for (verb, positional) in [
            ("list", None),
            ("search", Some("needle")),
            ("read", Some("mcp.md")),
        ] {
            let subcommand = docs_group.find_subcommand(verb).unwrap();
            for flag in ["cursor", "limit"] {
                assert!(
                    subcommand
                        .get_arguments()
                        .any(|argument| argument.get_long() == Some(flag))
                );
            }
            let mut words = vec!["testrun", "docs", verb];
            if let Some(value) = positional {
                words.push(value);
            }
            words.extend(["--cursor", "opaque", "--limit", "2"]);
            let input = CommandLine::try_parse_from(words.clone()).unwrap();
            let Command::Docs(command) = input.command else {
                panic!("docs command");
            };
            let (name, arguments) = command.tool();
            assert_eq!(name, format!("docs_{verb}"));
            assert_eq!(arguments["cursor"], "opaque");
            assert_eq!(arguments["limit"], 2);
            for invalid in ["0", if verb == "read" { "401" } else { "101" }] {
                *words.last_mut().unwrap() = invalid;
                assert!(CommandLine::try_parse_from(words.clone()).is_err());
            }
            let mut old = vec!["testrun", "docs", verb];
            if let Some(value) = positional {
                old.push(value);
            }
            old.extend([
                if verb == "read" {
                    "--start-line"
                } else {
                    "--offset"
                },
                "1",
            ]);
            assert!(CommandLine::try_parse_from(old).is_err());
        }
        let offset = ["testrun", "docs", "read", "mcp.md", "--offset", "2"];
        let input = CommandLine::try_parse_from(offset).unwrap();
        let Command::Docs(command) = input.command else {
            panic!("docs command");
        };
        assert_eq!(command.tool().1["offset"], 2);
        assert!(
            CommandLine::try_parse_from(offset.into_iter().chain(["--cursor", "opaque"])).is_err()
        );
        for tool in crate::catalog::tools()
            .into_iter()
            .filter(|tool| tool["name"].as_str().unwrap().starts_with("docs_"))
        {
            assert!(tool["inputSchema"]["properties"].get("cursor").is_some());
            assert!(tool["inputSchema"]["properties"].get("limit").is_some());
        }
    }
}
