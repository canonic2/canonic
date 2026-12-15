//! Phone steps: a goal connects the device it names, starts its app, and finds
//! elements in the app's accessibility tree. Input goes through the Testrun
//! manager, which never repeats input whose outcome is unknown. A goal holds
//! the device until it ends, so two goals never drive one device at once, and
//! it disconnects only a connection it made.

use super::browser::{Screenshot, seconds};
use super::{Runner, Step0, expand};
use crate::goal::element::{Element, MobileElement};
use crate::goal::page::{Direction, State, mobile_key};
use crate::managed::remote::Client;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::OwnedMutexGuard;

/// Default bound of one `expect`, and of finding what a step acts on.
const EXPECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Bound of starting an app until its window is in front.
const LAUNCH_TIMEOUT_MS: u64 = 30_000;
/// Pause between two looks at the screen.
const POLL_PAUSE: Duration = Duration::from_millis(250);
/// Swipes `scroll to` makes before it gives up.
const MAX_SCROLLS: usize = 12;
/// Matches an ambiguous name lists.
const LISTED_MATCHES: usize = 5;

/// Goals in this process that hold each device, so two never share one.
static HELD: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// The apps one goal opened.
#[derive(Default)]
pub(super) struct Devices {
    client: Client,
    apps: BTreeMap<String, App>,
    /// The app steps act on; `None` is a page or the program.
    pub(super) current: Option<String>,
}

#[derive(Clone)]
struct App {
    /// The target ID the manager reports for the device.
    target: String,
    app: String,
    /// Whether this goal made the device's connection, and so disconnects it.
    owned: bool,
    held: Arc<OwnedMutexGuard<()>>,
}

/// A device request that did not succeed.
struct Refusal {
    code: String,
    message: String,
    /// Whether the device may have received the input.
    uncertain: bool,
}

impl Refusal {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            uncertain: false,
        }
    }

    fn from_error(error: crate::error::Error) -> Self {
        let uncertain = matches!(
            error.code.as_str(),
            "BATCH_OUTCOME_UNKNOWN"
                | "BATCH_FAILED"
                | "SESSION_UNCERTAIN"
                | "SESSION_NOT_FOUND"
                | "TRANSPORT_IO"
        );
        // The manager's message names the recovery; the platform's first
        // error line, such as Xcode's signing refusal, says what went wrong.
        let diagnostic = error
            .details
            .as_ref()
            .and_then(|details| details["result"]["diagnostic"].as_str())
            .and_then(|text| text.lines().find(|line| line.contains("error:")))
            .map(|line| line.rsplit("error: ").next().unwrap_or(line).trim())
            .map(|line| line.chars().take(300).collect::<String>());
        let message = match diagnostic {
            Some(cause) => format!("{} ({}: {cause})", error.message, error.code),
            None => format!("{} ({})", error.message, error.code),
        };
        Self {
            code: error.code,
            message,
            uncertain,
        }
    }

    fn qualify(&self, mut message: String) -> String {
        if self.uncertain {
            message.push_str("; the device may have received part of the input");
        }
        message
    }
}

/// What the screen showed in one look.
struct Screen {
    root: Value,
    display: Value,
}

impl Devices {
    pub(super) fn in_project(root: &std::path::Path, config: Option<&std::path::Path>) -> Self {
        Self {
            client: Client::for_project(root, config),
            apps: BTreeMap::new(),
            current: None,
        }
    }

    pub(super) fn on_device(&self) -> bool {
        self.current.is_some()
    }

    pub(super) fn has(&self, name: &str) -> bool {
        self.apps.contains_key(name)
    }

    fn app(&self) -> Result<App, Refusal> {
        self.current
            .as_ref()
            .and_then(|name| self.apps.get(name))
            .cloned()
            .ok_or_else(|| Refusal::new("NO_APP", "This step needs an app; `open` one first"))
    }

    async fn call(&mut self, name: &str, args: Value) -> Result<Value, Refusal> {
        // The manager client's future is built and driven on the blocking
        // pool: it is too deep to prove `Send` inside a goal's own future.
        let mut client = self.client.clone();
        let name = name.to_owned();
        crate::managed::service::detached(move || async move { client.call(&name, args).await })
            .await
            .map_err(|_| Refusal::new("CLIENT_STOPPED", "the device request stopped"))?
            .map_err(Refusal::from_error)
    }

    /// Holds `target` for this goal, waiting while another goal uses it.
    async fn hold(
        &self,
        target: &str,
        timeout: Duration,
    ) -> Result<Arc<OwnedMutexGuard<()>>, String> {
        if let Some(app) = self.apps.values().find(|app| app.target == target) {
            return Ok(app.held.clone());
        }
        let lock = HELD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(target.to_owned())
            .or_default()
            .clone();
        tokio::time::timeout(timeout, lock.lock_owned())
            .await
            .map(Arc::new)
            .map_err(|_| format!("another goal used {target} until the goal's time ran out"))
    }

    /// Connects `target`, installs `install` when given, and starts `app`.
    async fn open(
        &mut self,
        name: &str,
        target: &str,
        app: &str,
        install: Option<&std::path::Path>,
        timeout: Duration,
    ) -> Result<(), Refusal> {
        let held = self
            .hold(target, timeout)
            .await
            .map_err(|message| Refusal::new("DEVICE_BUSY", message))?;
        let mut connect = json!({"targetId":target});
        if target.starts_with("simulator:") || target.starts_with("android:avd:") {
            connect["boot"] = json!(true);
        }
        if target.starts_with("device:") {
            // Elements on an iPhone come from its XCTest runner, which `setup`
            // prepares with the host's saved signing team when it is missing.
            connect["controlPath"] = json!("xctest");
            connect["appId"] = json!(app);
            connect["setup"] = json!(true);
        }
        let connected = self.call("connect", connect).await?;
        let resolved = connected["targetId"].as_str().unwrap_or(target).to_owned();
        let owned = connected["reused"] != true
            && !self
                .apps
                .values()
                .any(|other| other.target == resolved && other.owned);
        let opened = App {
            target: resolved.clone(),
            app: app.to_owned(),
            owned,
            held,
        };
        if let Some(path) = install {
            let installed = async {
                match self
                    .call("app_uninstall", json!({"targetId":resolved,"appId":app}))
                    .await
                {
                    Err(refusal) if refusal.code != "APP_NOT_INSTALLED" => return Err(refusal),
                    _ => {}
                }
                self.call(
                    "app_install",
                    json!({"targetId":resolved,"path":path,"replace":true}),
                )
                .await
            }
            .await;
            if let Err(refusal) = installed {
                self.release(&opened).await;
                return Err(refusal);
            }
        }
        self.apps.insert(name.to_owned(), opened.clone());
        self.current = Some(name.to_owned());
        self.restart().await
    }

    /// Quits the current app and starts it again.
    async fn restart(&mut self) -> Result<(), Refusal> {
        let app = self.app()?;
        self.act(restart_action(&app.target, &app.app)).await
    }

    /// Sends one action to the current device.
    async fn act(&mut self, action: Value) -> Result<(), Refusal> {
        let target = self.app()?.target;
        let result = self
            .call(
                "act",
                json!({"targetId":target,"actions":[action],"observeAfterEach":false}),
            )
            .await?;
        action_result(&result)
    }

    /// Looks at the current app's screen.
    async fn look(&mut self) -> Result<Screen, Refusal> {
        let app = self.app()?;
        let found = self
            .call("ui_snapshot", snapshot_request(&app.target, &app.app))
            .await?;
        let path = found["artifactPath"]
            .as_str()
            .ok_or_else(|| Refusal::new("UI_UNREADABLE", "the device returned no element tree"))?;
        let mut snapshot: Value = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or_else(|| Refusal::new("UI_UNREADABLE", "the element tree could not be read"))?;
        Ok(Screen {
            root: snapshot["root"].take(),
            display: snapshot["display"].take(),
        })
    }
    /// Looks until `done` holds for the matches or `deadline` passes, then
    /// returns the last matches.
    async fn poll(
        &mut self,
        element: &MobileElement,
        deadline: Instant,
        done: impl Fn(&[Value]) -> bool,
    ) -> Result<(Vec<Value>, bool), Refusal> {
        loop {
            let screen = self.look().await?;
            let matches = find(&screen, element);
            if done(&matches) {
                return Ok((matches, true));
            }
            if Instant::now() + POLL_PAUSE >= deadline {
                return Ok((matches, false));
            }
            tokio::time::sleep(POLL_PAUSE).await;
        }
    }

    async fn screenshot(&mut self) -> Result<Vec<u8>, Refusal> {
        let target = self.app()?.target;
        let observed = self
            .call("observe", json!({"targetId":target,"profile":"evidence"}))
            .await?;
        let image = if observed["observation"].is_object() {
            &observed["observation"]
        } else {
            &observed
        };
        if image["mimeType"] != "image/png" {
            return Err(Refusal::new(
                "CAPTURE_FORMAT",
                "the device's screenshot is not a PNG",
            ));
        }
        image["path"]
            .as_str()
            .and_then(|path| std::fs::read(path).ok())
            .ok_or_else(|| Refusal::new("CAPTURE_UNREADABLE", "the screenshot could not be read"))
    }

    /// Disconnects a device this goal connected once no app uses it.
    async fn release(&mut self, app: &App) {
        if app.owned {
            // Closing the first app must not lose the connection's owner:
            // the last app on this device still has to disconnect it.
            if let Some(other) = self
                .apps
                .values_mut()
                .find(|other| other.target == app.target)
            {
                other.owned = true;
                return;
            }
            let _ = self
                .call("disconnect", json!({"targetId":app.target}))
                .await;
        }
    }

    pub(super) async fn close_app(&mut self, name: &str) {
        if self.current.as_deref() == Some(name) {
            self.current = None;
        }
        if let Some(app) = self.apps.remove(name) {
            self.release(&app).await;
        }
    }

    /// Disconnects every device this goal connected.
    pub(super) async fn close(&mut self) {
        let names: Vec<String> = self.apps.keys().cloned().collect();
        for name in names {
            self.close_app(&name).await;
        }
    }
}

fn restart_action(target: &str, app: &str) -> Value {
    let mut action = json!({"action":"app_restart","appId":app});
    // Physical iOS launches through CoreDevice; its adapter refuses
    // the simulator/Android readiness option before dispatching any action.
    if !target.starts_with("device:") {
        action["readiness"] = json!({"timeoutMs":LAUNCH_TIMEOUT_MS});
    }
    action
}

fn action_result(result: &Value) -> Result<(), Refusal> {
    // Client::call returns the batch itself, not its transport envelope.
    let status = &result["status"];
    if status == "completed" {
        return Ok(());
    }
    Err(Refusal {
        code: status.as_str().unwrap_or("UNKNOWN").to_owned(),
        message: format!("the device reported {status}"),
        uncertain: true,
    })
}

fn snapshot_request(target: &str, app: &str) -> Value {
    // Physical iOS exposes one app's tree, not a display-wide tree.
    let scope = if target.starts_with("device:") {
        json!({"kind":"app","appId":app})
    } else {
        json!({"kind":"display"})
    };
    json!({"targetId":target,"scope":scope,"allowPartial":true,"limit":1})
}

/// Every element in the tree, depth first.
fn nodes(root: &Value) -> Vec<&Value> {
    let mut stack = vec![root];
    let mut all = Vec::new();
    while let Some(node) = stack.pop() {
        all.push(node);
        if let Some(children) = node["children"].as_array() {
            stack.extend(children.iter().rev());
        }
    }
    all
}

fn queries(queries: &[Value]) -> Vec<crate::ui::Query> {
    queries
        .iter()
        .filter_map(|query| serde_json::from_value(query.clone()).ok())
        .collect()
}

fn matches_any(queries: &[crate::ui::Query], node: &Value) -> bool {
    queries
        .iter()
        .any(|query| query.matches_node(node).unwrap_or(false))
}

fn matching<'a>(all: &[&'a Value], wanted: &[Value]) -> Vec<&'a Value> {
    let wanted = queries(wanted);
    all.iter()
        .copied()
        .filter(|node| matches_any(&wanted, node))
        .collect()
}

/// The innermost matches under `node`: a match that holds another one, such
/// as a row whose label repeats its text's, gives way to it.
fn innermost<'a>(node: &'a Value, wanted: &[crate::ui::Query], found: &mut Vec<&'a Value>) {
    let before = found.len();
    for child in node["children"].as_array().into_iter().flatten() {
        innermost(child, wanted, found);
    }
    if found.len() == before && matches_any(wanted, node) {
        found.push(node);
    }
}

fn rectangle(node: &Value) -> Option<[f64; 4]> {
    let frame = &node["frame"];
    Some([
        frame["x"].as_f64()?,
        frame["y"].as_f64()?,
        frame["width"].as_f64()?,
        frame["height"].as_f64()?,
    ])
}

/// Whether `inner`'s frame lies within `outer`'s.
fn inside(inner: &Value, outer: &Value) -> bool {
    let (Some(a), Some(b)) = (rectangle(inner), rectangle(outer)) else {
        return false;
    };
    a[0] >= b[0] && a[1] >= b[1] && a[0] + a[2] <= b[0] + b[2] && a[1] + a[3] <= b[1] + b[3]
}

/// The shown matches of `element`, after its containers and `nth`. Each
/// carries the `center` a tap takes.
fn find(screen: &Screen, element: &MobileElement) -> Vec<Value> {
    let all = nodes(&screen.root);
    // The farthest container first: each nearer one must lie within it.
    let mut holders: Option<Vec<&Value>> = None;
    for queries in element.containers.iter().rev() {
        let found = matching(&all, queries);
        holders = Some(match holders {
            None => found,
            Some(outer) => found
                .into_iter()
                .filter(|node| outer.iter().any(|holder| inside(node, holder)))
                .collect(),
        });
    }
    let mut found = Vec::new();
    innermost(&screen.root, &queries(&element.target), &mut found);
    let targets: Vec<Value> = found
        .into_iter()
        .filter(|node| {
            holders
                .as_ref()
                .is_none_or(|holders| holders.iter().any(|holder| inside(node, holder)))
        })
        .map(|node| {
            let mut node = node.clone();
            node.as_object_mut().map(|object| object.remove("children"));
            node
        })
        .collect();
    let mut shown = Value::Array(targets);
    crate::ui::add_centers(&mut shown, &screen.display);
    let shown: Vec<Value> = shown
        .as_array()
        .into_iter()
        .flatten()
        .filter(|node| node["center"].is_object() && node["states"]["hidden"] != true)
        .cloned()
        .collect();
    match element.nth {
        Some(nth) => shown
            .into_iter()
            .nth(nth as usize - 1)
            .into_iter()
            .collect(),
        None => shown,
    }
}

/// Whether a switch or check box is on.
fn checked(node: &Value) -> bool {
    node["states"]["checked"] == true
        || (node["states"]["selected"] == true && node["role"] == "switch")
        || matches!(node["value"].as_str(), Some("1" | "true" | "on" | "On"))
}

fn enabled(node: &Value) -> bool {
    node["states"]["enabled"] != false && node["states"]["disabled"] != true
}

fn describe(node: &Value) -> String {
    let role = node["role"].as_str().unwrap_or("element");
    match node["label"].as_str().filter(|label| !label.is_empty()) {
        Some(label) => format!("{role} '{label}'"),
        None => node["identifier"]
            .as_str()
            .map_or_else(|| role.to_owned(), |id| format!("{role} #{id}")),
    }
}

/// Where a swipe starts and ends, as display fractions. `Up` moves the
/// finger up, which shows what is further down.
fn swipe_points(direction: Direction) -> (Value, Value) {
    let (from, to) = match direction {
        Direction::Up => ((0.5, 0.75), (0.5, 0.3)),
        Direction::Down => ((0.5, 0.3), (0.5, 0.75)),
        Direction::Left => ((0.8, 0.5), (0.2, 0.5)),
        Direction::Right => ((0.2, 0.5), (0.8, 0.5)),
    };
    (json!({"x":from.0,"y":from.1}), json!({"x":to.0,"y":to.1}))
}

/// The swipe that moves content in `direction` into view: scrolling down
/// swipes up.
fn scroll_swipe(direction: Direction) -> Direction {
    match direction {
        Direction::Up => Direction::Down,
        Direction::Down => Direction::Up,
        Direction::Left => Direction::Right,
        Direction::Right => Direction::Left,
    }
}

impl Runner<'_> {
    pub(super) async fn open_app(
        &mut self,
        line: usize,
        target: &str,
        app: &str,
        install: Option<&str>,
        name: &str,
    ) -> Step0 {
        let vars = self.vars().await;
        let target = expand(target, &vars);
        let app = expand(app, &vars);
        let install = install.map(|path| self.project.root.join(expand(path, &vars)));
        self.evidence.programs.push(json!({
            "line":line,"kind":"app","target":target,"app":app,
            "install":install.as_ref().map(|path| path.to_string_lossy().into_owned()),
        }));
        self.free_name(line, name).await?;
        self.browsers.select_program();
        let remaining = self.remaining();
        self.devices
            .open(name, &target, &app, install.as_deref(), remaining)
            .await
            .map_err(|refusal| {
                let message = match refusal.code.as_str() {
                    "DEVICE_BUSY" => format!("Cannot use {target}: {}", refusal.message),
                    _ => format!("Cannot open {app} on {target}: {}", refusal.message),
                };
                self.failure(line, refusal.qualify(message))
            })
    }

    pub(super) async fn relaunch(&mut self, line: usize) -> Step0 {
        self.devices.restart().await.map_err(|refusal| {
            let message = format!("Cannot relaunch the app: {}", refusal.message);
            self.failure(line, refusal.qualify(message))
        })
    }

    /// Finds the one shown match of `element`, waiting up to `timeout`.
    async fn one(
        &mut self,
        line: usize,
        element: &Element,
        timeout: Duration,
    ) -> Result<Value, Box<super::Failure>> {
        let mobile = element
            .mobile()
            .map_err(|message| self.failure(line, message))?;
        let deadline = Instant::now() + timeout;
        let polled = self
            .devices
            .poll(&mobile, deadline, |matches| matches.len() == 1)
            .await;
        match polled {
            Ok((mut matches, true)) => Ok(matches.remove(0)),
            Ok((matches, false)) => Err(self.failure(line, mismatch(element, &matches, timeout))),
            Err(refusal) => Err(self.failure(line, refusal.message)),
        }
    }

    /// Taps an element of the current app.
    pub(super) async fn tap(&mut self, line: usize, element: &Element) -> Step0 {
        let timeout = EXPECT_TIMEOUT.min(self.remaining());
        let node = self.one(line, element, timeout).await?;
        self.device_act(
            line,
            json!({"action":"tap","point":node["center"]}),
            element,
        )
        .await
    }

    pub(super) async fn type_into(&mut self, line: usize, element: &Element, value: &str) -> Step0 {
        self.tap(line, element).await?;
        let value = expand(value, &self.vars().await);
        self.device_act(
            line,
            json!({"action":"type_text","text":value,"replace":true}),
            element,
        )
        .await
    }

    pub(super) async fn press_keys(&mut self, line: usize, keys: &[String]) -> Step0 {
        for key in keys {
            let (name, modifiers) =
                mobile_key(key).map_err(|message| self.failure(line, message))?;
            let mut action = json!({"action":"key","key":name});
            if !modifiers.is_empty() {
                action["modifiers"] = json!(modifiers);
            }
            if let Err(refusal) = self.devices.act(action).await {
                let message = format!("Cannot press `{key}`: {}", refusal.message);
                return Err(self.failure(line, refusal.qualify(message)));
            }
        }
        Ok(())
    }

    pub(super) async fn swipe(&mut self, line: usize, direction: Direction) -> Step0 {
        let (from, to) = swipe_points(direction);
        let swiped = self
            .devices
            .act(json!({"action":"swipe","from":from,"to":to,"durationMs":300}))
            .await;
        swiped.map_err(|refusal| {
            let message = format!("Cannot swipe: {}", refusal.message);
            self.failure(line, refusal.qualify(message))
        })
    }

    pub(super) async fn scroll_to(
        &mut self,
        line: usize,
        direction: Direction,
        element: &Element,
    ) -> Step0 {
        let mobile = element
            .mobile()
            .map_err(|message| self.failure(line, message))?;
        for swipes in 0..=MAX_SCROLLS {
            let screen = self
                .devices
                .look()
                .await
                .map_err(|refusal| self.failure(line, refusal.message))?;
            let matches = find(&screen, &mobile);
            match matches.len() {
                1 => return Ok(()),
                0 => {}
                _ => return Err(self.failure(line, mismatch(element, &matches, Duration::ZERO))),
            }
            if swipes == MAX_SCROLLS || self.remaining().is_zero() {
                break;
            }
            self.swipe(line, scroll_swipe(direction)).await?;
        }
        Err(self.failure(
            line,
            format!("The screen shows no {element} after {MAX_SCROLLS} swipes"),
        ))
    }

    pub(super) async fn device_expect(
        &mut self,
        line: usize,
        element: &Element,
        state: &State,
        within: Option<Duration>,
    ) -> Step0 {
        let mobile = element
            .mobile()
            .map_err(|message| self.failure(line, message))?;
        let wanted = match state {
            State::Value(value) => Some(expand(value, &self.vars().await)),
            _ => None,
        };
        let timeout = within.unwrap_or(EXPECT_TIMEOUT).min(self.remaining());
        let deadline = Instant::now() + timeout;
        let holds = |matches: &[Value]| match state {
            State::Gone => matches.is_empty(),
            _ if matches.len() != 1 => false,
            State::Visible => true,
            State::Enabled => enabled(&matches[0]),
            State::Disabled => !enabled(&matches[0]),
            State::On => checked(&matches[0]),
            State::Off => !checked(&matches[0]),
            State::Value(_) => {
                matches[0]["value"].as_str() == wanted.as_deref()
                    || matches[0]["secure"] != true
                        && matches[0]["value"].is_null()
                        && matches[0]["label"].as_str() == wanted.as_deref()
            }
        };
        let (matches, met) = self
            .devices
            .poll(&mobile, deadline, holds)
            .await
            .map_err(|refusal| self.failure(line, refusal.message))?;
        if met {
            return Ok(());
        }
        let waited = seconds(timeout);
        let message = match (state, matches.as_slice()) {
            (State::Gone, _) => format!("{element} is still on the screen after {waited}"),
            (_, [node]) => {
                let what = match state {
                    State::Enabled => "is not enabled".to_owned(),
                    State::Disabled => "is not disabled".to_owned(),
                    State::On => "is not on".to_owned(),
                    State::Off => "is not off".to_owned(),
                    _ => match node["value"].as_str() {
                        Some(value) => format!("has the value `{}`", self.goal.mask.apply(value)),
                        None => "does not have that value".to_owned(),
                    },
                };
                format!("{element} {what} after {waited}")
            }
            _ => mismatch(element, &matches, timeout),
        };
        Err(self.failure(line, message))
    }

    pub(super) async fn device_screenshot(&mut self, line: usize, name: &str) -> Step0 {
        let png = self.devices.screenshot().await.map_err(|refusal| {
            self.failure(
                line,
                format!("Cannot take the screenshot: {}", refusal.message),
            )
        })?;
        self.keep_screenshot(line, name, png)
    }

    pub(super) async fn open_link(&mut self, line: usize, url: &str) -> Step0 {
        let url = expand(url, &self.vars().await);
        let opened = self
            .devices
            .act(json!({"action":"open_url","url":url}))
            .await;
        opened.map_err(|refusal| {
            let message = format!("Cannot open {url}: {}", refusal.message);
            self.failure(line, refusal.qualify(message))
        })
    }

    /// The value of a field, or the label of anything else, for `save`.
    pub(super) async fn device_value(
        &mut self,
        line: usize,
        element: &Element,
    ) -> Result<String, Box<super::Failure>> {
        let timeout = EXPECT_TIMEOUT.min(self.remaining());
        let node = self.one(line, element, timeout).await?;
        if node["secure"] == true {
            return Err(self.failure(
                line,
                format!("{element} is a secure field; its value cannot be read"),
            ));
        }
        Ok(node["value"]
            .as_str()
            .or_else(|| node["label"].as_str())
            .unwrap_or_default()
            .to_owned())
    }

    async fn device_act(&mut self, line: usize, action: Value, element: &Element) -> Step0 {
        self.devices.act(action).await.map_err(|refusal| {
            let message = format!("Cannot use {element}: {}", refusal.message);
            self.failure(line, refusal.qualify(message))
        })
    }

    /// Adds what the device showed to the failure of a step that used it.
    pub(super) async fn device_evidence(&mut self, failure: &mut super::Failure) {
        if let Ok(screen) = self.devices.look().await {
            let text: Vec<String> = nodes(&screen.root)
                .into_iter()
                .filter(|node| {
                    node["label"]
                        .as_str()
                        .is_some_and(|label| !label.is_empty())
                })
                .take(200)
                .map(describe)
                .collect();
            failure.screen = Some(self.shown(&text.join("\n")));
        }
        if self.goal.mask.is_empty()
            && let Ok(png) = self.devices.screenshot().await
        {
            self.evidence.screenshots.push(Screenshot {
                name: crate::goal::page::FAILURE_SCREENSHOT.to_owned(),
                png,
            });
        }
    }
}

/// Why no single match of `element` was found.
fn mismatch(element: &Element, matches: &[Value], timeout: Duration) -> String {
    let waited = seconds(timeout);
    if matches.is_empty() {
        if element.nth().is_some() {
            return format!(
                "The screen shows fewer matches of {element} than nth asks for after {waited}"
            );
        }
        return format!("The screen shows no {element} after {waited}");
    }
    let mut message = format!("{element} matches {} elements", matches.len());
    for (index, node) in matches.iter().take(LISTED_MATCHES).enumerate() {
        message.push_str(&format!("\n  {}. {}", index + 1, describe(node)));
    }
    if matches.len() > LISTED_MATCHES {
        message.push_str(&format!(
            "\n  … and {} more",
            matches.len() - LISTED_MATCHES
        ));
    }
    message.push_str("\nSay what holds the one you mean, such as `in row 'NAME'`, or add `nth N`");
    message
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goal::element::Kind;
    use crate::goal::syntax::words;

    fn node(role: &str, label: &str, frame: [f64; 4], children: Vec<Value>) -> Value {
        json!({
            "role":role,"label":label,"states":{"enabled":true},
            "frame":{"x":frame[0],"y":frame[1],"width":frame[2],"height":frame[3]},
            "children":children,
        })
    }

    fn screen() -> Screen {
        let row = |y: f64, name: &str| {
            node(
                "Cell",
                name,
                [0.0, y, 100.0, 40.0],
                vec![
                    node("text", name, [5.0, y + 5.0, 60.0, 30.0], vec![]),
                    node("button", "Remove", [70.0, y + 5.0, 25.0, 30.0], vec![]),
                ],
            )
        };
        Screen {
            root: node(
                "application",
                "Acme",
                [0.0, 0.0, 100.0, 200.0],
                vec![
                    row(0.0, "Sam Rivera"),
                    row(40.0, "Jo Park"),
                    node(
                        "switch",
                        "Corrected mode",
                        [0.0, 100.0, 100.0, 40.0],
                        vec![],
                    ),
                    node("button", "Hidden", [0.0, 300.0, 100.0, 40.0], vec![]),
                ],
            ),
            display: json!({"x":0,"y":0,"width":100,"height":200}),
        }
    }

    fn found(text: &str) -> Vec<String> {
        let element = Element::parse(&words(text), Kind::Own).unwrap();
        find(&screen(), &element.mobile().unwrap())
            .iter()
            .map(describe)
            .collect()
    }

    #[test]
    fn physical_iphone_snapshots_name_the_app_instead_of_the_display() {
        assert_eq!(
            snapshot_request("device:acme", "com.acme.app")["scope"],
            json!({"kind":"app","appId":"com.acme.app"})
        );
        for target in ["simulator:acme", "android:acme"] {
            assert_eq!(
                snapshot_request(target, "com.acme.app")["scope"],
                json!({"kind":"display"})
            );
        }
    }

    #[test]
    fn a_completed_action_uses_the_managers_batch_status() {
        assert!(action_result(&json!({"status":"completed","results":[]})).is_ok());
        for result in [
            json!({"status":"unknown"}),
            json!({"state":"recorded"}),
            json!({}),
        ] {
            assert!(action_result(&result).unwrap_err().uncertain);
        }
    }

    #[test]
    fn finds_elements_by_role_label_and_container() {
        assert_eq!(found("button Remove").len(), 2);
        assert_eq!(found("button Remove in row 'Jo'"), ["button 'Remove'"]);
        assert_eq!(found("button Remove nth 2"), ["button 'Remove'"]);
        assert_eq!(
            found("checkbox 'Corrected mode'"),
            ["switch 'Corrected mode'"]
        );
        // The row repeats its text's label; the text is what a person reads.
        assert_eq!(found("text sam"), ["text 'Sam Rivera'"]);
        assert_eq!(found("'Jo Park'"), ["text 'Jo Park'"]);
        assert_eq!(found("row 'Jo Park'"), ["Cell 'Jo Park'"]);
        // Off the screen, so a person can't see it.
        assert!(found("button Hidden").is_empty());
    }

    #[test]
    fn a_phone_has_no_frames() {
        let element = Element::parse(&words("button Save in frame Pay"), Kind::Own).unwrap();
        assert!(element.mobile().unwrap_err().contains("no frames"));
    }

    #[test]
    fn reads_switch_states() {
        assert!(checked(&json!({"states":{"checked":true}})));
        assert!(checked(&json!({"value":"1"})));
        assert!(!checked(&json!({"value":"0","states":{}})));
        assert!(!enabled(&json!({"states":{"enabled":false}})));
    }

    #[test]
    fn a_device_failure_says_what_the_platform_refused() {
        let mut error = crate::error::Error::new("RUNNER_BUILD_FAILED", "Runner setup failed.");
        error.details = Some(json!({"result":{"diagnostic":
            "/tmp/Runner.xcodeproj: error: Failed Registering Bundle Identifier: not available.\nmore"}}));
        assert_eq!(
            Refusal::from_error(error).message,
            "Runner setup failed. (RUNNER_BUILD_FAILED: Failed Registering Bundle Identifier: not available.)"
        );
    }

    #[test]
    fn restart_uses_only_the_platforms_supported_launch_options() {
        for target in ["device:acme", "simulator:acme", "android:acme"] {
            let action = restart_action(target, "com.acme.app");
            assert_eq!(action["action"], "app_restart");
            assert_eq!(action["appId"], "com.acme.app");
            assert_eq!(
                action.get("readiness").is_some(),
                !target.starts_with("device:")
            );
            crate::mobile::validate_backend_options(
                target.split(':').next().unwrap(),
                Some("xctest"),
                "app_restart",
                &action,
            )
            .unwrap();
        }
    }

    #[test]
    fn scrolling_down_swipes_up() {
        assert_eq!(scroll_swipe(Direction::Down), Direction::Up);
        let (from, to) = swipe_points(Direction::Up);
        assert!(from["y"].as_f64() > to["y"].as_f64());
    }

    #[tokio::test]
    async fn the_last_app_keeps_responsibility_for_its_device_connection() {
        for owned in [true, false] {
            let held = Arc::new(Arc::new(tokio::sync::Mutex::new(())).lock_owned().await);
            let app = App {
                target: "device:acme".into(),
                app: "com.acme.first".into(),
                owned,
                held,
            };
            let mut devices = Devices::default();
            devices.apps.insert("first".into(), app.clone());
            devices.apps.insert(
                "second".into(),
                App {
                    app: "com.acme.second".into(),
                    owned: false,
                    ..app
                },
            );
            devices.current = Some("first".into());
            devices.close_app("first").await;
            assert!(devices.current.is_none());
            assert_eq!(devices.apps["second"].owned, owned);
        }
    }
}
