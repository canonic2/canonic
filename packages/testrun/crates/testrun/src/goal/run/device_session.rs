//! Named device apps, connection ownership and step-target switching for Testrun goals.
//! Never replay input after the platform cannot establish its outcome.
#![allow(
    dead_code,
    reason = "Goal device session methods are shared by goal execution and session contract tests"
)]

use canonic_driver_kit::capability::Request;
use canonic_driver_kit::device::{Action, Connection, Refusal, Screen, Session};
use canonic_driver_kit_core::MAX_TIMEOUT;
use canonic_driver_kit_core::element::{Direction, MobileElement, State};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::OwnedMutexGuard;

/// Ownership and installation are managed by the workflow host.
pub(crate) trait Backend: canonic_driver_kit::device::Backend + 'static {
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
}

/// Optional device capabilities executed against the selected goal target.
pub(crate) trait Capabilities: Backend {
    type Output;
    fn execute(
        &self,
        target: &str,
        request: Request,
    ) -> impl Future<Output = Result<Self::Output, Refusal>> + Send;
}

/// Runs in this process that hold each device, so two never share one.
static HELD: LazyLock<Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// The apps one goal run opened.
pub(crate) struct Devices<B: Backend> {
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
                for app in apps.into_values().filter(|app| app.owned) {
                    let _ = disconnect(client.as_ref(), app).await;
                }
            });
        }
    }
}

impl<B: Backend> Devices<B> {
    pub(crate) fn new(client: B) -> Self {
        Self {
            client: Arc::new(client),
            apps: BTreeMap::new(),
            current: None,
        }
    }

    pub(crate) fn select(&mut self, name: &str) -> bool {
        if !self.has(name) {
            return false;
        }
        self.current = Some(name.to_owned());
        true
    }

    pub(crate) fn deselect(&mut self) {
        self.current = None;
    }

    #[must_use]
    pub(crate) fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    #[must_use]
    pub(crate) fn on_device(&self) -> bool {
        self.current.is_some()
    }

    #[must_use]
    pub(crate) fn has(&self, name: &str) -> bool {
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
    pub(crate) async fn open(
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

    pub(crate) async fn restart(&mut self) -> Result<(), Refusal> {
        let app = self.app()?;
        self.act(Action::Restart(app.identifier.clone())).await
    }

    fn session(&self) -> Result<Session<'_, B>, Refusal> {
        let app = self.app()?;
        Ok(Session::new(
            self.client.as_ref(),
            &app.target,
            &app.identifier,
        ))
    }

    pub(crate) async fn act(&self, action: Action) -> Result<(), Refusal> {
        self.session()?.act(action).await
    }

    pub(crate) async fn look(&self) -> Result<Screen, Refusal> {
        self.session()?.look().await
    }

    pub(crate) async fn screenshot(&self) -> Result<Vec<u8>, Refusal> {
        self.session()?.screenshot().await
    }

    pub(crate) async fn sequence(&self, actions: Vec<Action>) -> Result<(), Refusal> {
        self.session()?.sequence(actions).await
    }

    pub(crate) async fn expect(
        &self,
        element: &MobileElement,
        state: &State,
        deadline: Instant,
    ) -> Result<(Vec<Value>, bool), Refusal> {
        self.session()?.wait_for(element, state, deadline).await
    }

    pub(crate) async fn read(
        &self,
        element: &MobileElement,
        deadline: Instant,
    ) -> Result<String, Refusal> {
        self.session()?.read(element, deadline).await
    }

    pub(crate) async fn tap(
        &self,
        element: &MobileElement,
        deadline: Instant,
    ) -> Result<(), Refusal> {
        self.session()?.tap(element, deadline).await
    }

    pub(crate) async fn fill(
        &self,
        element: &MobileElement,
        text: String,
        deadline: Instant,
    ) -> Result<(), Refusal> {
        self.session()?.fill(element, text, deadline).await
    }

    pub(crate) async fn swipe(&self, direction: Direction) -> Result<(), Refusal> {
        self.session()?.swipe(direction).await
    }

    pub(crate) async fn scroll_to(
        &self,
        element: &MobileElement,
        direction: Direction,
        limit: usize,
        deadline: Instant,
    ) -> Result<(), Refusal> {
        self.session()?
            .scroll_to(element, direction, limit, deadline)
            .await
    }

    pub(crate) async fn close_app(&mut self, name: &str) -> Result<(), Refusal> {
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

    pub(crate) async fn close(&mut self) -> Result<(), Refusal> {
        let mut result = Ok(());
        while let Some(name) = self.apps.keys().next().cloned() {
            result = result.and(self.close_app(&name).await);
        }
        result
    }
}

impl<B: Capabilities> Devices<B> {
    #[allow(
        dead_code,
        reason = "Used by goal capability tests and future goal steps"
    )]
    pub(crate) async fn request(&self, request: Request) -> Result<B::Output, Refusal> {
        let (client, target) = self.selected()?;
        request
            .validate()
            .map_err(|error| Refusal::new(&error.code, error.message))?;
        client.execute(target, request).await
    }
}
