//! Named device apps, connection ownership and accessibility observations.
//! Never replay input after the platform cannot establish its outcome.

use canonic_driver_kit_core::element::MobileElement;
use canonic_driver_kit_core::{MAX_TIMEOUT, error};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::OwnedMutexGuard;

/// A trusted device manager. It must enforce grants, return owned artifact
/// paths, and preserve the distinction between borrowed and new connections.
pub trait Backend: Send + Sync + 'static {
    fn call(&self, name: &str, args: Value) -> impl Future<Output = error::Result<Value>> + Send;
}

/// Bound of starting an app until its window is in front.
const LAUNCH_TIMEOUT_MS: u64 = 30_000;
/// Pause between two looks at the screen.
const POLL_PAUSE: Duration = Duration::from_millis(250);

/// Runs in this process that hold each device, so two never share one.
static HELD: LazyLock<Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// The apps one run opened.
pub struct Devices<B: Backend> {
    client: Arc<B>,
    apps: BTreeMap<String, App>,
    /// The app steps act on; `None` is a page or the program.
    current: Option<String>,
}

#[derive(Clone)]
struct App {
    requested: String,
    /// The target ID the manager reports for the device.
    target: String,
    identifier: String,
    /// Whether this run made the device's connection, and so disconnects it.
    owned: bool,
    held: Arc<OwnedMutexGuard<()>>,
}

/// A device request that did not succeed.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Refusal {
    pub code: String,
    pub message: String,
    /// Whether the device may have received the input.
    pub uncertain: bool,
}

impl Refusal {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            uncertain: false,
        }
    }

    fn from_error(error: error::Error) -> Self {
        let uncertain = matches!(
            error.code.as_str(),
            "BATCH_OUTCOME_UNKNOWN"
                | "BATCH_FAILED"
                | "SESSION_UNCERTAIN"
                | "SESSION_NOT_FOUND"
                | "TRANSPORT_IO"
                | "CLIENT_STOPPED"
                | "CONNECTION_CLOSED"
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

    fn uncertain_disconnect() -> Self {
        Self {
            code: "DISCONNECT_UNKNOWN".into(),
            message: "the device did not confirm disconnection".into(),
            uncertain: true,
        }
    }

    #[must_use]
    pub fn qualify(&self, mut message: String) -> String {
        if self.uncertain {
            message.push_str("; the device may have received part of the input");
        }
        message
    }
}

/// What the screen showed in one look.
pub struct Screen {
    pub root: Value,
    pub display: Value,
}

// Hold the exclusive target guard across disconnect, even when the caller
// cancels the close. A new run must never inherit an in-flight disconnect.
async fn disconnect<B: Backend>(client: &B, app: App) -> Result<(), Refusal> {
    let request = client.call("disconnect", json!({"targetId":app.target}));
    let result = tokio::time::timeout(Duration::from_secs(35), request).await;
    drop(app);
    match result {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => Err(Refusal::from_error(error)),
        Err(_) => Err(Refusal::uncertain_disconnect()),
    }
}

impl<B: Backend> Drop for Devices<B> {
    fn drop(&mut self) {
        if !self.apps.values().any(|app| app.owned) {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let client = self.client.clone();
            let apps = std::mem::take(&mut self.apps);
            runtime.spawn(async move {
                // Keep the device guards until the manager sees disconnect.
                for app in apps.into_values().filter(|app| app.owned) {
                    let _ = disconnect(client.as_ref(), app).await;
                }
            });
        }
    }
}

impl<B: Backend> Devices<B> {
    pub fn new(client: B) -> Self {
        Self {
            client: Arc::new(client),
            apps: BTreeMap::new(),
            current: None,
        }
    }

    pub fn select(&mut self, name: &str) -> bool {
        if !self.has(name) {
            return false;
        }
        self.current = Some(name.to_owned());
        true
    }

    pub fn deselect(&mut self) {
        self.current = None;
    }

    #[must_use]
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    #[must_use]
    pub fn on_device(&self) -> bool {
        self.current.is_some()
    }

    #[must_use]
    pub fn has(&self, name: &str) -> bool {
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
        self.client
            .call(name, args)
            .await
            .map_err(Refusal::from_error)
    }

    /// Holds `target` for this run, waiting while another run uses it.
    async fn hold(
        &self,
        target: &str,
        timeout: Duration,
    ) -> Result<Arc<OwnedMutexGuard<()>>, String> {
        if let Some(app) = self
            .apps
            .values()
            .find(|app| app.target == target || app.requested == target)
        {
            return Ok(app.held.clone());
        }
        let lock = {
            let mut held = HELD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            held.retain(|_, lock| lock.strong_count() > 0);
            let slot = held.entry(target.to_owned()).or_default();
            let lock = slot.upgrade().unwrap_or_default();
            *slot = Arc::downgrade(&lock);
            lock
        };
        tokio::time::timeout(timeout, lock.lock_owned())
            .await
            .map(Arc::new)
            .map_err(|_| format!("another run used {target} until the run's time ran out"))
    }

    /// Connects `target`, installs `install` when given, and starts `app`.
    ///
    /// # Errors
    /// Fails if the session cannot acquire the device or the manager rejects
    /// connection, installation or launch.
    pub async fn open(
        &mut self,
        name: &str,
        target: &str,
        app: &str,
        install: Option<&std::path::Path>,
        timeout: Duration,
    ) -> Result<(), Refusal> {
        if timeout.is_zero() || timeout > MAX_TIMEOUT {
            return Err(Refusal::new("INVALID_TIMEOUT", "invalid device timeout"));
        }
        if [name, target, app]
            .iter()
            .any(|name| name.trim().is_empty())
        {
            return Err(Refusal::new(
                "INVALID_ARGUMENT",
                "give an app name, target and app identifier",
            ));
        }
        if self.has(name) {
            return Err(Refusal::new(
                "DUPLICATE_APP",
                "the app name is already in use",
            ));
        }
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
        let (Some(resolved), Some(reused)) = (
            connected["targetId"].as_str().filter(|id| !id.is_empty()),
            connected["reused"].as_bool(),
        ) else {
            return Err(Refusal {
                code: "OWNERSHIP_UNKNOWN".into(),
                message: "the device manager did not identify the connection owner".into(),
                uncertain: true,
            });
        };
        let resolved = resolved.to_owned();
        let owned = !reused
            && !self
                .apps
                .values()
                .any(|other| other.target == resolved && other.owned);
        let opened = App {
            requested: target.to_owned(),
            target: resolved.clone(),
            identifier: app.to_owned(),
            owned,
            held,
        };
        // Retain ownership before any cancellable installation or launch.
        self.apps.insert(name.to_owned(), opened);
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
                let _ = self.close_app(name).await;
                return Err(refusal);
            }
        }
        self.current = Some(name.to_owned());
        if let Err(refusal) = self.restart().await {
            let _ = self.close_app(name).await;
            return Err(refusal);
        }
        Ok(())
    }

    /// Quits the current app and starts it again.
    ///
    /// # Errors
    /// Fails without a selected app or if the manager cannot confirm the restart.
    pub async fn restart(&mut self) -> Result<(), Refusal> {
        let app = self.app()?;
        self.act(restart_action(&app.target, &app.identifier)).await
    }

    /// Sends one action to the current device.
    ///
    /// # Errors
    /// Fails without a selected app or when the device rejects the action or
    /// reports an incomplete batch. Check `uncertain` before retrying.
    pub async fn act(&mut self, action: Value) -> Result<(), Refusal> {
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
    ///
    /// # Errors
    /// Fails without a selected app or when the manager cannot supply its UI tree.
    pub async fn look(&mut self) -> Result<Screen, Refusal> {
        let app = self.app()?;
        let found = self
            .call(
                "ui_snapshot",
                snapshot_request(&app.target, &app.identifier),
            )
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
    ///
    /// # Errors
    /// Returns a refusal if a screen observation fails during polling.
    pub async fn poll(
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

    /// # Errors
    /// Fails without a selected app or when capture fails, has the wrong media
    /// type or produces an unreadable file.
    pub async fn screenshot(&mut self) -> Result<Vec<u8>, Refusal> {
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

    /// Transfer ownership to another open app or release the last connection.
    /// Borrowed devices stay connected. Cancelling this wait does not cancel
    /// the underlying disconnect.
    ///
    /// # Errors
    /// Reports a failed disconnect or uncertain completion of the cleanup task.
    pub async fn close_app(&mut self, name: &str) -> Result<(), Refusal> {
        if self.current.as_deref() == Some(name) {
            self.current = None;
        }
        let Some(app) = self.apps.remove(name) else {
            return Ok(());
        };
        if !app.owned {
            return Ok(());
        }
        if let Some(other) = self
            .apps
            .values_mut()
            .find(|other| other.target == app.target)
        {
            other.owned = true;
            return Ok(());
        }
        let client = self.client.clone();
        tokio::spawn(async move { disconnect(client.as_ref(), app).await })
            .await
            .map_err(|_| Refusal::uncertain_disconnect())?
    }

    /// Try every owned connection and report the first disconnection failure.
    ///
    /// # Errors
    /// Returns the first failure encountered while releasing owned devices.
    pub async fn close(&mut self) -> Result<(), Refusal> {
        let mut result = Ok(());
        while let Some(name) = self.apps.keys().next().cloned() {
            result = result.and(self.close_app(&name).await);
        }
        result
    }
}

#[must_use]
pub fn restart_action(target: &str, app: &str) -> Value {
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
#[must_use]
pub fn nodes(root: &Value) -> Vec<&Value> {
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
#[must_use]
pub fn find(screen: &Screen, element: &MobileElement) -> Vec<Value> {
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
    let mut shown: Vec<Value> = found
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
    crate::ui::add_node_centers(&mut shown, &screen.display);
    shown.retain(|node| node["center"].is_object() && node["states"]["hidden"] != true);
    match element.nth {
        Some(nth) => nth
            .checked_sub(1)
            .and_then(|index| shown.into_iter().nth(index as usize))
            .into_iter()
            .collect(),
        None => shown,
    }
}

/// Whether a switch or check box is on.
#[must_use]
pub fn checked(node: &Value) -> bool {
    node["states"]["checked"] == true
        || (node["states"]["selected"] == true && node["role"] == "switch")
        || matches!(node["value"].as_str(), Some("1" | "true" | "on" | "On"))
}

#[must_use]
pub fn enabled(node: &Value) -> bool {
    node["states"]["enabled"] != false && node["states"]["disabled"] != true
}

#[must_use]
pub fn describe(node: &Value) -> String {
    let role = node["role"].as_str().unwrap_or("element");
    match node["label"].as_str().filter(|label| !label.is_empty()) {
        Some(label) => format!("{role} '{label}'"),
        None => node["identifier"]
            .as_str()
            .map_or_else(|| role.to_owned(), |id| format!("{role} #{id}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn a_device_failure_says_what_the_platform_refused() {
        let mut error = error::Error::new("RUNNER_BUILD_FAILED", "Runner setup failed.");
        error.details = Some(json!({"result":{"diagnostic":
            "/tmp/Runner.xcodeproj: error: Failed Registering Bundle Identifier: not available.\nmore"}}));
        assert_eq!(
            Refusal::from_error(error).message,
            "Runner setup failed. (RUNNER_BUILD_FAILED: Failed Registering Bundle Identifier: not available.)"
        );
    }

    struct Unused;
    impl Backend for Unused {
        async fn call(&self, _: &str, _: Value) -> error::Result<Value> {
            panic!("the connection still has another app");
        }
    }

    #[tokio::test]
    async fn the_last_app_keeps_responsibility_for_its_device_connection() {
        for owned in [true, false] {
            let held = Arc::new(Arc::new(tokio::sync::Mutex::new(())).lock_owned().await);
            let app = App {
                requested: "device:acme".into(),
                target: "device:acme".into(),
                identifier: "com.acme.first".into(),
                owned,
                held,
            };
            let mut devices = Devices::new(Unused);
            devices.apps.insert("first".into(), app.clone());
            devices.apps.insert(
                "second".into(),
                App {
                    identifier: "com.acme.second".into(),
                    owned: false,
                    ..app
                },
            );
            devices.current = Some("first".into());
            devices.close_app("first").await.unwrap();
            assert!(devices.current.is_none());
            assert_eq!(devices.apps["second"].owned, owned);
            devices.apps.clear();
        }
    }
}
