//! Named device apps, connection ownership and accessibility observations.
//! Never replay input after the platform cannot establish its outcome.

use canonic_driver_kit_core::MAX_TIMEOUT;
use canonic_driver_kit_core::element::MobileElement;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::OwnedMutexGuard;

use crate::ui::{Point, Query};
use canonic_driver_kit_core::command::{Direction, State};

mod matching;
use matching::{Prepared, center, edit_query, read_value, satisfies};
pub use matching::{checked, describe, enabled, find, nodes};

/// Replacement is never emulated by appending text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replacement {
    Unsupported,
    Focused,
    FreshQuery,
}

/// Native input. Hosts translate only after preflight, including the text
/// and the exact target that will be used after the field is focused.
#[derive(Clone, Debug)]
pub enum Action {
    Tap(Point),
    LongPress {
        point: Point,
        duration_ms: u64,
    },
    Swipe {
        from: Point,
        to: Point,
        duration_ms: u64,
    },
    Key {
        key: String,
        modifiers: Vec<String>,
    },
    Text {
        text: String,
        replace: bool,
        query: Option<Query>,
    },
    OpenUrl(String),
    Launch(String),
    Restart(String),
    Terminate(String),
    Delay(Duration),
}

impl Action {
    /// # Errors
    /// Reject invalid input before platform-specific admission.
    pub fn validate(&self) -> Result<(), Refusal> {
        let bad = |message| Refusal::new("INVALID_ARGUMENT", message);
        match self {
            Self::Tap(point) => {
                point.validate().map_err(invalid)?;
            }
            Self::LongPress { point, duration_ms } => {
                point.validate().map_err(invalid)?;
                crate::ui::validate_gesture_duration(*duration_ms).map_err(invalid)?;
            }
            Self::Swipe {
                from,
                to,
                duration_ms,
            } => {
                from.validate().map_err(invalid)?;
                to.validate().map_err(invalid)?;
                crate::ui::validate_gesture_duration(*duration_ms).map_err(invalid)?;
            }
            Self::Text { text, query, .. } => {
                if text.len() > 65_536 || text.contains('\0') {
                    return Err(bad("invalid text input"));
                }
                if let Some(query) = query {
                    query.validate().map_err(invalid)?;
                }
            }
            Self::Key { key, modifiers }
                if key.is_empty()
                    || modifiers.len() > 4
                    || modifiers
                        .iter()
                        .any(|m| !matches!(m.as_str(), "shift" | "alt" | "meta" | "control")) =>
            {
                return Err(bad("invalid key or modifiers"));
            }
            Self::OpenUrl(url) => {
                crate::batch::url(url).map_err(invalid)?;
            }
            Self::Launch(id) | Self::Restart(id) | Self::Terminate(id) if id.trim().is_empty() => {
                return Err(bad("missing app identity"));
            }
            Self::Delay(duration)
                if *duration > Duration::from_millis(crate::batch::DELAY_MAX_MS) =>
            {
                return Err(bad("invalid delay"));
            }
            _ => {}
        }
        Ok(())
    }
}

/// A connection is owned only when the backend positively reports it.
pub struct Connection {
    pub target: String,
    pub borrowed: bool,
}

/// Native adapters own platform setup, file authorization and wire encoding.
pub trait Backend: Send + Sync + 'static {
    fn connect(
        &self,
        target: &str,
        app: &str,
    ) -> impl Future<Output = Result<Connection, Refusal>> + Send;
    fn disconnect(&self, target: &str) -> impl Future<Output = Result<(), Refusal>> + Send;
    fn install(
        &self,
        target: &str,
        app: &str,
        path: &std::path::Path,
    ) -> impl Future<Output = Result<(), Refusal>> + Send;
    fn observe(
        &self,
        target: &str,
        app: &str,
    ) -> impl Future<Output = Result<Screen, Refusal>> + Send;
    fn screenshot(&self, target: &str) -> impl Future<Output = Result<Vec<u8>, Refusal>> + Send;
    fn replacement(&self, target: &str) -> Replacement;
    /// # Errors
    /// Reject unsupported options without dispatching any input.
    fn validate(&self, target: &str, action: &Action) -> Result<(), Refusal>;
    fn perform(
        &self,
        target: &str,
        action: Action,
    ) -> impl Future<Output = Result<(), Refusal>> + Send;
}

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
    #[must_use]
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            uncertain: false,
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
    /// Partial scope can prove presence, but never absence.
    pub complete: bool,
    /// Interrupted traversal cannot establish uniqueness or position.
    pub truncated: bool,
}

// Hold the exclusive target guard across disconnect, even when the caller
// cancels the close. A new run must never inherit an in-flight disconnect.
async fn disconnect<B: Backend>(client: &B, app: App) -> Result<(), Refusal> {
    let request = client.disconnect(&app.target);
    let result = tokio::time::timeout(Duration::from_secs(35), request).await;
    drop(app);
    match result {
        Ok(result) => result,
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

    pub(crate) fn selected(&self) -> Result<(&B, &str), Refusal> {
        Ok((&self.client, &self.app()?.target))
    }

    fn app(&self) -> Result<&App, Refusal> {
        self.current
            .as_ref()
            .and_then(|name| self.apps.get(name))
            .ok_or_else(|| Refusal::new("NO_APP", "This step needs an app; `open` one first"))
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
        let Connection {
            target: resolved,
            borrowed: reused,
        } = self.client.connect(target, app).await?;
        if resolved.trim().is_empty() {
            return Err(Refusal {
                code: "OWNERSHIP_UNKNOWN".into(),
                message: "missing device identity".into(),
                uncertain: true,
            });
        }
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
            let installed = self.client.install(&resolved, app, path).await;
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
        self.act(Action::Restart(app.identifier.clone())).await
    }

    /// # Errors
    /// Fails before dispatch on unsupported input or after an uncertain receipt.
    pub async fn act(&self, action: Action) -> Result<(), Refusal> {
        let target = &self.app()?.target;
        self.preflight(target, &action)?;
        self.client.perform(target, action).await
    }

    fn preflight(&self, target: &str, action: &Action) -> Result<(), Refusal> {
        action.validate()?;
        self.client.validate(target, action)
    }

    /// # Errors
    /// Propagates observation failures without treating them as an empty tree.
    pub async fn look(&self) -> Result<Screen, Refusal> {
        let app = self.app()?;
        self.client.observe(&app.target, &app.identifier).await
    }

    /// # Errors
    /// Fails if no app is selected or the host cannot produce a capture.
    pub async fn screenshot(&self) -> Result<Vec<u8>, Refusal> {
        self.client.screenshot(&self.app()?.target).await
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

fn invalid(error: canonic_driver_kit_core::error::Error) -> Refusal {
    Refusal::new(&error.code, error.message)
}

/// Where a swipe starts and ends, as display fractions. `Up` moves the
/// finger up, which shows what is further down.
fn swipe_points(direction: Direction) -> (Point, Point) {
    let (from, to) = match direction {
        Direction::Up => ((0.5, 0.75), (0.5, 0.3)),
        Direction::Down => ((0.5, 0.3), (0.5, 0.75)),
        Direction::Left => ((0.8, 0.5), (0.2, 0.5)),
        Direction::Right => ((0.2, 0.5), (0.8, 0.5)),
    };
    (
        Point {
            x: from.0,
            y: from.1,
        },
        Point { x: to.0, y: to.1 },
    )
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

/// A `press` key as a phone takes it: the key and its modifiers. The names a
/// terminal and a browser take work too, such as `Enter`, `Down` and
/// `Ctrl-A`, and so do a phone's own, such as `back` and `home_screen`.
/// # Errors
/// Returns an error for an unknown key.
pub fn mobile_key(key: &str) -> Result<(String, Vec<&'static str>), String> {
    let mut modifiers = Vec::new();
    let mut rest = key;
    while let Some((prefix, after)) = rest.split_once(['-', '+']) {
        let modifier = match prefix.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "control",
            "alt" => "alt",
            "shift" => "shift",
            "meta" | "cmd" => "meta",
            _ => break,
        };
        if after.is_empty() {
            break;
        }
        modifiers.push(modifier);
        rest = after;
    }
    let lower = rest.to_ascii_lowercase();
    let name = match lower.as_str() {
        "esc" | "escape" => "escape",
        "enter" | "return" => "enter",
        "up" | "arrowup" | "arrow_up" => "arrow_up",
        "down" | "arrowdown" | "arrow_down" => "arrow_down",
        "left" | "arrowleft" | "arrow_left" => "arrow_left",
        "right" | "arrowright" | "arrow_right" => "arrow_right",
        "pageup" | "page_up" => "page_up",
        "pagedown" | "page_down" => "page_down",
        "homescreen" | "home_screen" => "home_screen",
        "appswitch" | "app_switch" => "app_switch",
        "volumeup" | "volume_up" => "volume_up",
        "volumedown" | "volume_down" => "volume_down",
        name @ ("tab" | "space" | "backspace" | "delete" | "home" | "end" | "back" | "power") => {
            name
        }
        letter if letter.len() == 1 && letter.as_bytes()[0].is_ascii_lowercase() => letter,
        _ => {
            return Err(format!(
                "a phone has no key `{key}`; use a name such as Enter, Escape, Down, back or home_screen, or a letter, with optional Ctrl-, Alt-, Shift- or Meta-"
            ));
        }
    };
    Ok((name.to_owned(), modifiers))
}

impl<B: Backend> Devices<B> {
    /// Validate the entire sequence before dispatching the first action.
    /// # Errors
    /// A later failure after any dispatch is always marked uncertain.
    pub async fn sequence(&self, actions: Vec<Action>) -> Result<(), Refusal> {
        let target = &self.app()?.target;
        let failed = |index: usize, mut error: Refusal| {
            error.message = format!("action {} failed: {}", index + 1, error.message);
            error
        };
        for (index, action) in actions.iter().enumerate() {
            self.preflight(target, action)
                .map_err(|e| failed(index, e))?;
        }
        for (index, action) in actions.into_iter().enumerate() {
            self.client.perform(target, action).await.map_err(|mut e| {
                e.uncertain |= index != 0;
                failed(index, e)
            })?;
        }
        Ok(())
    }

    async fn look_before(&self, deadline: Instant) -> Result<Screen, Refusal> {
        let left = deadline.saturating_duration_since(Instant::now());
        let timeout = || Refusal::new("CONDITION_TIMEOUT", "observation timed out");
        if left.is_zero() {
            return Err(timeout());
        }
        tokio::time::timeout(left, self.look())
            .await
            .map_err(|_| timeout())?
    }

    /// Wait for the requested state, keeping the last selection for diagnostics.
    /// # Errors
    /// Fails on invalid or inconclusive evidence or observation failure.
    pub async fn expect(
        &self,
        element: &MobileElement,
        state: &State,
        deadline: Instant,
    ) -> Result<(Vec<Value>, bool), Refusal> {
        let (nodes, met, _) = self.poll(element, state, deadline).await?;
        Ok((nodes, met))
    }

    async fn poll(
        &self,
        element: &MobileElement,
        state: &State,
        deadline: Instant,
    ) -> Result<(Vec<Value>, bool, Screen), Refusal> {
        let prepared = Prepared::new(element)?;
        let mut previous = None;
        loop {
            let screen = match self.look_before(deadline).await {
                Ok(screen) => screen,
                Err(e) if e.code == "CONDITION_TIMEOUT" => return previous.unwrap_or(Err(e)),
                Err(e) => return Err(e),
            };
            let judged = prepared.find(&screen).and_then(|nodes| {
                let met = satisfies(state, &nodes, screen.complete)?;
                Ok((nodes, met, screen))
            });
            match &judged {
                Ok((_, true, _)) => return judged,
                Err(e) if e.code != "INCONCLUSIVE" => return judged,
                _ if Instant::now() + POLL_PAUSE >= deadline => return judged,
                _ => previous = Some(judged),
            }
            tokio::time::sleep(POLL_PAUSE).await;
        }
    }

    async fn one(
        &self,
        element: &MobileElement,
        deadline: Instant,
    ) -> Result<(Value, Screen), Refusal> {
        let (mut nodes, met, screen) = self.poll(element, &State::Visible, deadline).await?;
        if !met {
            if nodes.is_empty() {
                return Err(Refusal::new(
                    "ELEMENT_NOT_FOUND",
                    "no visible match in the observed scope",
                ));
            }
            return Err(ambiguous(&nodes));
        }
        Ok((nodes.remove(0), screen))
    }

    /// # Errors
    /// Refuses ambiguous, incomplete or protected evidence.
    pub async fn read(
        &self,
        element: &MobileElement,
        deadline: Instant,
    ) -> Result<String, Refusal> {
        let (node, _) = self.one(element, deadline).await?;
        read_value(&node).map(str::to_owned)
    }

    /// # Errors
    /// Refuses unproven positions and propagates dispatch failures.
    pub async fn tap(&self, element: &MobileElement, deadline: Instant) -> Result<(), Refusal> {
        let (node, _) = self.one(element, deadline).await?;
        self.act(Action::Tap(center(&node)?)).await
    }

    /// Validate the complete edit before changing focus. The backend resolves
    /// the supplied query again after the tap, immediately before replacement.
    /// # Errors
    /// Fails on unsupported edits, ambiguous targets or unconfirmed input.
    pub async fn fill(
        &self,
        element: &MobileElement,
        text: String,
        deadline: Instant,
    ) -> Result<(), Refusal> {
        let target = &self.app()?.target;
        let mode = self.client.replacement(target);
        if mode == Replacement::Unsupported {
            return Err(Refusal::new(
                "CAPABILITY_UNAVAILABLE",
                "this target cannot replace text",
            ));
        }
        let (node, screen) = self.one(element, deadline).await?;
        let query = if mode == Replacement::FreshQuery {
            if !matches!(
                crate::ui::canonical_role(node["role"].as_str().unwrap_or_default()),
                "text_field" | "secure_text_field" | "text_area"
            ) || node["states"]["enabled"] != true
            {
                return Err(Refusal::new(
                    "FOCUS_NOT_PROVEN",
                    "replacement needs an enabled editable field",
                ));
            }
            Some(edit_query(&screen, &node)?)
        } else {
            None
        };
        let edit = Action::Text {
            text,
            replace: true,
            query,
        };
        self.preflight(target, &edit)?;
        if Instant::now() >= deadline {
            return Err(Refusal::new(
                "CONDITION_TIMEOUT",
                "the field lookup deadline expired before focus",
            ));
        }
        self.act(Action::Tap(center(&node)?)).await?;
        // A confirmed focus commits us to one edit. The lookup timeout
        // cannot interrupt the sequence halfway through.
        self.client
            .perform(target, edit)
            .await
            .map_err(|mut error| {
                error.uncertain = true;
                error
            })
    }

    /// # Errors
    /// Refuses unsupported gestures and uncertain delivery.
    pub async fn swipe(&self, direction: Direction) -> Result<(), Refusal> {
        let (from, to) = swipe_points(direction);
        self.act(Action::Swipe {
            from,
            to,
            duration_ms: 300,
        })
        .await
    }

    /// # Errors
    /// Stops on ambiguous matches, incomplete evidence, cancellation or the limit.
    pub async fn scroll_to(
        &self,
        element: &MobileElement,
        direction: Direction,
        limit: usize,
        deadline: Instant,
    ) -> Result<(), Refusal> {
        let prepared = Prepared::new(element)?;
        let mut swipes = 0;
        while Instant::now() < deadline {
            let screen = self.look_before(deadline).await?;
            let nodes = match prepared.find(&screen) {
                Ok(nodes) => nodes,
                Err(e) if e.code == "INCONCLUSIVE" && Instant::now() + POLL_PAUSE < deadline => {
                    tokio::time::sleep(POLL_PAUSE).await;
                    continue;
                }
                Err(e) => return Err(e),
            };
            match nodes.len() {
                1 => return Ok(()),
                0 if swipes < limit && Instant::now() < deadline => {
                    self.swipe(scroll_swipe(direction)).await?;
                    swipes += 1;
                }
                0 => break,
                _ => return Err(ambiguous(&nodes)),
            }
        }
        Err(Refusal::new(
            "ELEMENT_NOT_FOUND",
            format!("no visible match after {swipes} swipes"),
        ))
    }
}

/// Number and describe only a bounded sample.
#[must_use]
pub fn describe_matches(nodes: &[Value]) -> String {
    const LIMIT: usize = 5;
    let mut message = format!("matches {} elements", nodes.len());
    for (index, node) in nodes.iter().take(LIMIT).enumerate() {
        let _ = write!(message, "\n  {}. {}", index + 1, describe(node));
    }
    if nodes.len() > LIMIT {
        let _ = write!(message, "\n  … and {} more", nodes.len() - LIMIT);
    }
    message
}

fn ambiguous(nodes: &[Value]) -> Refusal {
    Refusal::new("AMBIGUOUS_ELEMENT", describe_matches(nodes))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scrolling_down_swipes_up() {
        assert_eq!(scroll_swipe(Direction::Down), Direction::Up);
        let (from, to) = swipe_points(Direction::Up);
        assert!(from.y > to.y);
    }
}
