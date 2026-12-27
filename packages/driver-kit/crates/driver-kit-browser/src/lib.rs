//! Launch owned headless sessions, keep page names scoped to a run, and
//! settle actions against the right document before returning to the caller.

mod management;
use canonic_driver_kit_core::element::Element;
use canonic_driver_kit_core::locator::Locator;
use canonic_driver_kit_core::{MAX_TIMEOUT, error};
pub use canonic_driver_kit_core::{
    browser::{Platform, Portable, Request, Viewport},
    browser_reference::Reference,
    input, page,
};
pub use management::{Management, Session};

pub type Action<P> = page::Action<<P as Platform>::AutomationDebuggerLocation>;
pub type Condition<P> =
    page::Condition<<P as Platform>::RoutingMatcher, <P as Platform>::CompiledUrl>;
pub type Page = Reference;

mod reply;
pub use reply::{Dialog, Download, DownloadState, Reading, Refusal, Reply};

pub type Response<B> = Reply<<B as Backend>::Output, <B as Backend>::Artifact>;
pub type Outcome<T> = Result<T, Refusal>;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// A trusted runtime. Implementations resolve only resources owned by the
/// given pool and connection. Artifact paths must be local and host-verified.
/// The driver never connects to an existing personal profile.
pub trait Backend: Clone + Send + Sync + 'static {
    type Engine: Send;
    type Platform: Platform;
    type Output: Send;
    type Artifact: Send;
    type Receipt: Send + Sync;
    fn connect(
        &self,
        pool: &str,
        directory: &std::path::Path,
        connection: Uuid,
        engine: Self::Engine,
    ) -> impl Future<Output = error::Result<()>> + Send;
    /// Return the selected page once startup completes. None means still starting.
    fn ready(
        &self,
        pool: &str,
        connection: Uuid,
        wait: Duration,
    ) -> impl Future<Output = error::Result<Option<Page>>> + Send;
    /// Submit once. Unsupported operations must fail before dispatch.
    fn submit(
        &self,
        pool: &str,
        connection: Uuid,
        request: Request<Self::Platform>,
        timeout: Duration,
    ) -> impl Future<Output = Outcome<Self::Receipt>> + Send;
    /// None means still pending. Report lost replies as uncertain.
    fn poll(
        &self,
        pool: &str,
        connection: Uuid,
        receipt: &Self::Receipt,
        wait: Duration,
    ) -> impl Future<Output = Outcome<Option<Response<Self>>>> + Send;
    fn dialogs(&self, pool: &str, page: Page) -> impl Future<Output = Outcome<Vec<Dialog>>> + Send;
    fn dialog_response(
        accept: bool,
        prompt: Option<String>,
    ) -> <Self::Platform as Platform>::CallbackResponse;
    fn active(&self, pool: &str) -> bool;
    fn close_connection(
        &self,
        pool: &str,
        connection: Uuid,
    ) -> impl Future<Output = error::Result<()>> + Send;
    fn close(&self, pool: &str) -> impl Future<Output = error::Result<()>> + Send;
}

/// Bound of one click, fill or key press.
const ACTION_TIMEOUT: Duration = Duration::from_secs(10);
/// Bound of one read that explains a failure.
const EVIDENCE_TIMEOUT: Duration = Duration::from_secs(5);
/// Bound of closing every browser; one disconnect takes up to 31 s.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(35);
/// Page text a failure keeps.
const PAGE_BYTES: usize = 8192;
/// Pause before repeating a step whose document was replaced.
const RETRY_PAUSE: Duration = Duration::from_millis(50);

/// The browsers one run opened.
pub struct Browsers<B: Backend> {
    owners: B,
    pool: String,
    pages: BTreeMap<String, Page>,
    /// The page `click`, `press` and `close` act on; `None` is the program.
    current: Option<String>,
}

impl<B: Backend> Drop for Browsers<B> {
    /// Closes what a cancelled run left open.
    fn drop(&mut self) {
        if !self.owners.active(&self.pool) {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let (owners, pool) = (self.owners.clone(), self.pool.clone());
            runtime.spawn(async move {
                let _ = owners.close(&pool).await;
            });
        }
    }
}

impl<B: Backend + Default> Default for Browsers<B> {
    fn default() -> Self {
        Self::new(B::default())
    }
}

impl<B: Backend> Browsers<B> {
    pub fn new(owners: B) -> Self {
        Self {
            owners,
            pool: Uuid::new_v4().to_string(),
            pages: BTreeMap::new(),
            current: None,
        }
    }

    /// Adopt an additional page such as a popup from one of our connections.
    ///
    /// # Errors
    /// Rejects empty or reused names, invalid or duplicate page references,
    /// and connections that this run does not own.
    pub fn attach(&mut self, name: &str, page: Page) -> Result<(), String> {
        if name.is_empty()
            || page.id.is_nil()
            || page.generation.is_nil()
            || self.pages.contains_key(name)
            || !self.owns(page.connection_id)
            || self.pages.values().any(|p| *p == page)
        {
            return Err("the page name is in use or its browser is not open".into());
        }
        self.insert(name, page);
        Ok(())
    }

    fn owns(&self, connection: Uuid) -> bool {
        self.pages
            .values()
            .any(|page| page.connection_id == connection)
    }

    fn insert(&mut self, name: &str, page: Page) {
        self.pages.insert(name.to_owned(), page);
        self.current = Some(name.to_owned());
    }

    pub fn select(&mut self, name: &str) -> bool {
        if !self.pages.contains_key(name) {
            return false;
        }
        self.current = Some(name.to_owned());
        true
    }

    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    pub fn pages(&self) -> impl Iterator<Item = &Page> {
        self.pages.values()
    }

    /// Open a fresh session. A failed start also releases the connection.
    ///
    /// # Errors
    /// Fails on invalid session settings, a connection failure or a missing
    /// initial page before the startup deadline.
    pub async fn open(
        &mut self,
        name: &str,
        engine: B::Engine,
        directory: &std::path::Path,
        timeout: Duration,
    ) -> Result<(), String> {
        if name.is_empty()
            || self.pages.contains_key(name)
            || timeout.is_zero()
            || timeout > MAX_TIMEOUT
        {
            return Err("the page name is in use or the deadline has passed".to_owned());
        }
        let connection = Uuid::new_v4();
        let start = async {
            self.owners
                .connect(&self.pool, directory, connection, engine)
                .await
                .map_err(|e| e.message)?;
            self.start(connection, timeout).await
        };
        match tokio::time::timeout(timeout, start)
            .await
            .unwrap_or_else(|_| Err("the browser did not start before the deadline".to_owned()))
        {
            Ok(page) => {
                self.insert(name, page);
                Ok(())
            }
            Err(error) => {
                let _ = tokio::time::timeout(
                    CLOSE_TIMEOUT,
                    self.owners.close_connection(&self.pool, connection),
                )
                .await;
                Err(error)
            }
        }
    }

    /// Steps act on the program again.
    pub fn select_program(&mut self) {
        self.current = None;
    }

    pub fn on_page(&self) -> bool {
        self.current.is_some()
    }

    /// Closes every browser.
    ///
    /// # Errors
    /// Reports failure to release the run's browser connections.
    pub async fn close(&mut self) -> Result<(), String> {
        self.pages.clear();
        self.current = None;
        if !self.owners.active(&self.pool) {
            return Ok(());
        }
        // A browser that is still downloading can't be interrupted. Dropping
        // this closes it later, so the run doesn't wait for the download.
        match tokio::time::timeout(CLOSE_TIMEOUT, self.owners.close(&self.pool)).await {
            Ok(closed) => closed.map_err(|error| error.message),
            Err(_) => Err("it is still closing".to_owned()),
        }
    }

    /// # Errors
    /// Reports a refused page close or failure to release its last connection.
    pub async fn close_page(&mut self, name: &str) -> Result<(), String> {
        if self.current.as_deref() == Some(name) {
            self.current = None;
        }
        let Some(page) = self.pages.remove(name) else {
            return Ok(());
        };
        // Popups share their opener's connection. Keep it alive until the
        // last named page closes, or closing a popup also kills its opener.
        if self.owns(page.connection_id) {
            return self
                .request(
                    page.connection_id,
                    Request::PageClose { page },
                    ACTION_TIMEOUT,
                )
                .await
                .map(|_| ())
                .map_err(|refusal| refusal.code);
        }
        self.owners
            .close_connection(&self.pool, page.connection_id)
            .await
            .map_err(|error| error.message)
    }

    /// # Errors
    /// Returns `NO_PAGE` when no open page is selected.
    pub fn page(&self) -> Result<Page, Refusal> {
        self.current
            .as_ref()
            .and_then(|name| self.pages.get(name))
            .copied()
            .ok_or_else(|| Refusal::new("NO_PAGE"))
    }

    async fn start(&self, connection: Uuid, timeout: Duration) -> Result<Page, String> {
        let deadline = Instant::now() + timeout;
        while !left(deadline).is_zero() {
            if let Some(page) = self
                .owners
                .ready(&self.pool, connection, left(deadline))
                .await
                .map_err(|e| e.message)?
            {
                return scoped(connection, page).map_err(|e| e.code);
            }
        }
        Err("browser startup timed out".into())
    }

    /// Submit a typed request to an owned session. Only the backend knows
    /// the transport, receipt representation and storage of artifacts.
    /// # Errors
    /// Reject invalid deadlines, foreign connections and failed operations.
    pub async fn request(
        &self,
        connection: Uuid,
        request: Request<B::Platform>,
        timeout: Duration,
    ) -> Outcome<Response<B>> {
        if timeout.is_zero() || timeout > MAX_TIMEOUT {
            return Err(Refusal::new("INVALID_TIMEOUT"));
        }
        if !self.owns(connection) {
            return Err(Refusal::new("NO_BROWSER"));
        }
        B::Platform::preflight(&request).map_err(Refusal::new)?;
        let input = match &request {
            Request::PageAction { page, .. } | Request::PageInput { page, .. } => {
                Some(scoped(connection, *page)?)
            }
            _ => None,
        };
        let wait = Duration::from_millis(if input.is_some() { 250 } else { 1000 });
        let settle = async {
            let receipt = self
                .owners
                .submit(&self.pool, connection, request, timeout)
                .await?;
            loop {
                if let Some(reply) = self
                    .owners
                    .poll(&self.pool, connection, &receipt, wait)
                    .await?
                {
                    return Ok(reply);
                }
                // Input opening a modal is delivered but its receipt may
                // stay pending until the next step answers that dialog.
                if let Some(page) = input
                    && !self
                        .owners
                        .dialogs(&self.pool, page)
                        .await
                        .map_err(|e| Refusal::uncertain(e.code))?
                        .is_empty()
                {
                    return Ok(Reply::Done);
                }
            }
        };
        tokio::time::timeout(timeout + EVIDENCE_TIMEOUT, settle)
            .await
            .map_err(|_| Refusal::uncertain("CONDITION_TIMEOUT"))?
    }

    /// # Errors
    /// Reject invalid URLs or report a navigation failure.
    pub async fn navigate(&self, navigation: page::Navigation, timeout: Duration) -> Outcome<()> {
        let page = self.page()?;
        self.request(
            page.connection_id,
            Request::PageNavigate { page, navigation },
            timeout,
        )
        .await
        .map(drop)
    }

    /// # Errors
    /// Report a refused or unsatisfied page condition.
    pub async fn wait_page(
        &self,
        condition: Condition<B::Platform>,
        timeout: Duration,
    ) -> Outcome<()> {
        let page = self.page()?;
        self.request(
            page.connection_id,
            Request::PageWait {
                page,
                frame: None,
                locator: None,
                condition,
            },
            timeout,
        )
        .await
        .map(drop)
    }

    async fn frame(
        &self,
        page: Page,
        name: Option<&str>,
        deadline: Instant,
    ) -> Outcome<Option<Reference>> {
        let Some(name) = name else { return Ok(None) };
        let locator = Element::frame_locator(name);
        self.request(
            page.connection_id,
            Request::PageWait {
                page,
                frame: None,
                locator: Some(locator.clone()),
                condition: page::Condition::Attached {},
            },
            remaining(deadline)?,
        )
        .await
        .map_err(|mut e| {
            if !e.uncertain {
                match e.code.as_str() {
                    "CONDITION_TIMEOUT" | "ELEMENT_NOT_FOUND" => e.code = "NO_FRAME".into(),
                    "AMBIGUOUS_LOCATOR" => e.code = "AMBIGUOUS_FRAME".into(),
                    _ => {}
                }
            }
            e
        })?;
        match self
            .request(
                page.connection_id,
                Request::FrameEnter {
                    page,
                    frame: None,
                    locator,
                },
                remaining(deadline)?,
            )
            .await?
        {
            Reply::Frame(frame) => scoped(page.connection_id, frame).map(Some),
            _ => Err(Refusal::new("FRAME_ENTER_FAILED")),
        }
    }

    async fn about(
        &self,
        element: &Element,
        deadline: Instant,
        build: impl Fn(Page, Option<Reference>) -> Request<B::Platform>,
    ) -> Outcome<Response<B>> {
        let page = self.page()?;
        retry_replaced(deadline, || async {
            let frame = self.frame(page, element.frame.as_deref(), deadline).await?;
            self.request(page.connection_id, build(page, frame), remaining(deadline)?)
                .await
        })
        .await
    }

    /// # Errors
    /// Report a refused or unsatisfied element condition.
    pub async fn wait(
        &self,
        element: &Element,
        condition: Condition<B::Platform>,
        deadline: Instant,
    ) -> Outcome<()> {
        self.about(element, deadline, |page, frame| Request::PageWait {
            page,
            frame,
            locator: Some(element.locator()),
            condition: condition.clone(),
        })
        .await
        .map(drop)
    }

    /// # Errors
    /// Report a failed assertion after resolving the element's current frame.
    pub async fn expect(
        &self,
        element: &Element,
        state: canonic_driver_kit_core::command::State,
        deadline: Instant,
    ) -> Outcome<()> {
        use canonic_driver_kit_core::command::State;
        let absent = matches!(state, State::Gone);
        let condition = match state {
            State::Visible => page::Condition::Visible {},
            State::Gone => page::Condition::Count { value: 0 },
            State::Enabled => page::Condition::Enabled {},
            State::Disabled => page::Condition::Disabled {},
            State::On => page::Condition::Checked {},
            State::Off => page::Condition::Unchecked {},
            State::Value(value) => page::Condition::Value { value },
        };
        match self.wait(element, condition, deadline).await {
            Err(e) if absent && e.code == "NO_FRAME" && !e.uncertain => {
                let Some(name) = &element.frame else {
                    return Err(e);
                };
                let page = self.page()?;
                let evidence = self
                    .request(
                        page.connection_id,
                        Request::PageRead {
                            page,
                            frame: None,
                            locator: Some(Element::frame_locator(name)),
                            read: page::Read::Count,
                            max_bytes: PAGE_BYTES,
                        },
                        EVIDENCE_TIMEOUT,
                    )
                    .await?;
                match evidence {
                    Reply::Reading(Reading {
                        count: Some(0),
                        truncated: false,
                        ..
                    }) => Ok(()),
                    _ => Err(e),
                }
            }
            result => result,
        }
    }

    /// # Errors
    /// Report ambiguity, resolution failure or refused input.
    pub async fn act(
        &self,
        element: &Element,
        action: Action<B::Platform>,
        deadline: Instant,
    ) -> Outcome<()> {
        self.wait(element, page::Condition::Visible {}, deadline)
            .await?;
        self.about(element, deadline, |page, frame| Request::PageAction {
            page,
            frame,
            locator: element.locator(),
            action: action.clone(),
            force: false,
            postcondition: None,
        })
        .await
        .map(drop)
    }

    /// # Errors
    /// Reject input without a fresh observation or a confirmed outcome.
    pub async fn press(&self, key: &str, deadline: Instant) -> Outcome<()> {
        let page = self.page()?;
        retry_replaced(deadline, || async {
            let read = self
                .page_read(page, page::Read::Geometry, remaining(deadline)?)
                .await?;
            let observation = scoped(
                page.connection_id,
                read.observation
                    .ok_or_else(|| Refusal::new("INPUT_OBSERVATION_REQUIRED"))?,
            )?;
            self.request(
                page.connection_id,
                Request::PageInput {
                    page,
                    observation: Some(observation),
                    actions: vec![input::Action::KeyPress {
                        key: key.into(),
                        delay_ms: 0,
                    }],
                },
                remaining(deadline)?,
            )
            .await
            .map(drop)
        })
        .await
    }

    async fn page_read(&self, page: Page, read: page::Read, timeout: Duration) -> Outcome<Reading> {
        let request = Request::PageRead {
            page,
            frame: None,
            locator: None,
            read,
            max_bytes: PAGE_BYTES,
        };
        match self.request(page.connection_id, request, timeout).await? {
            Reply::Reading(value) => Ok(value),
            _ => Err(Refusal::new("READ_FAILED")),
        }
    }

    async fn read_until(
        &self,
        element: &Element,
        locator: Locator,
        read: page::Read,
        deadline: Instant,
    ) -> Outcome<Reading> {
        match self
            .about(element, deadline, |page, frame| Request::PageRead {
                page,
                frame,
                locator: Some(locator.clone()),
                read: read.clone(),
                max_bytes: PAGE_BYTES,
            })
            .await?
        {
            Reply::Reading(value) => Ok(value),
            _ => Err(Refusal::new("READ_FAILED")),
        }
    }

    pub async fn read(
        &self,
        element: &Element,
        locator: Locator,
        read: page::Read,
    ) -> Option<Reading> {
        self.read_until(element, locator, read, Instant::now() + EVIDENCE_TIMEOUT)
            .await
            .ok()
    }

    /// Read an input's value, falling back to rendered text for other elements.
    /// # Errors
    /// Refuse to save truncated values or inaccessible elements.
    pub async fn value(&self, element: &Element, deadline: Instant) -> Outcome<String> {
        self.wait(element, page::Condition::Visible {}, deadline)
            .await?;
        let reading = match self
            .read(element, element.locator(), page::Read::State)
            .await
        {
            Some(result) if result.text.is_some() => result,
            _ => {
                self.read_until(
                    element,
                    element.locator(),
                    page::Read::Text,
                    Instant::now() + EVIDENCE_TIMEOUT,
                )
                .await?
            }
        };
        if reading.truncated {
            return Err(Refusal::new("VALUE_TRUNCATED"));
        }
        reading.text.ok_or_else(|| Refusal::new("READ_FAILED"))
    }

    pub async fn count(&self, element: &Element, locator: Locator) -> Option<u64> {
        self.read(element, locator, page::Read::Count).await?.count
    }
    pub async fn text(&self) -> Option<(String, bool)> {
        let value = self
            .page_read(self.page().ok()?, page::Read::Aria, EVIDENCE_TIMEOUT)
            .await
            .ok()?;
        Some((value.text?, value.truncated))
    }
    pub async fn url(&self) -> Option<String> {
        self.page_read(self.page().ok()?, page::Read::Geometry, EVIDENCE_TIMEOUT)
            .await
            .ok()?
            .url
    }

    /// # Errors
    /// Report a refused or unreadable capture.
    pub async fn screenshot(&self, timeout: Duration) -> Outcome<Vec<u8>> {
        let page = self.page()?;
        match self
            .request(
                page.connection_id,
                Request::PageScreenshot {
                    page,
                    capture: page::Screenshot::default(),
                },
                timeout,
            )
            .await?
        {
            Reply::Screenshot(bytes) => Ok(bytes),
            _ => Err(Refusal::new("CAPTURE_UNREADABLE")),
        }
    }

    /// Find a single previously unnamed page in this connection.
    /// # Errors
    /// Reject ambiguous, foreign or missing pages.
    pub async fn popup(&self, deadline: Instant) -> Outcome<Page> {
        let id = self.page()?.connection_id;
        loop {
            if left(deadline).is_zero() {
                return Err(Refusal::new("NO_POPUP"));
            }
            let Reply::Pages(pages) = self
                .request(id, Request::PageList {}, EVIDENCE_TIMEOUT)
                .await?
            else {
                return Err(Refusal::new("PAGE_LIST_FAILED"));
            };
            let mut fresh = pages
                .into_iter()
                .filter(|p| !self.pages.values().any(|known| known == p));
            if let Some(page) = fresh.next() {
                if fresh.next().is_some() {
                    return Err(Refusal::new("AMBIGUOUS_POPUP"));
                }
                return scoped(id, page);
            }
            pause(deadline, "NO_POPUP").await?;
        }
    }

    /// Wait for a dialog without accepting one the caller did not expect.
    /// # Errors
    /// Report missing dialogs or an unavailable browser.
    pub async fn dialog(&self, deadline: Instant) -> Outcome<Dialog> {
        let page = self.page()?;
        loop {
            let dialogs =
                tokio::time::timeout(left(deadline), self.owners.dialogs(&self.pool, page))
                    .await
                    .map_err(|_| Refusal::new("NO_DIALOG"))??;
            if let Some(dialog) = dialogs.into_iter().next() {
                scoped(page.connection_id, dialog.reference)?;
                return Ok(dialog);
            }
            pause(deadline, "NO_DIALOG").await?;
        }
    }

    /// # Errors
    /// Report a stale dialog or an unconfirmed response.
    pub async fn answer(
        &self,
        dialog: Dialog,
        accept: bool,
        prompt: Option<String>,
        timeout: Duration,
    ) -> Outcome<()> {
        let id = self.page()?.connection_id;
        let callback = scoped(id, dialog.reference)?;
        self.request(
            id,
            Request::CallbackResolve {
                callback,
                response: B::dialog_response(accept, prompt),
            },
            timeout,
        )
        .await
        .map(drop)
    }

    /// # Errors
    /// Report an invalid or refused host-cleared upload.
    pub async fn register(
        &self,
        fixture: <B::Platform as Platform>::TransferRegistration,
        timeout: Duration,
    ) -> Outcome<Reference> {
        let id = self.page()?.connection_id;
        match self
            .request(id, Request::FixtureRegister { fixture }, timeout)
            .await?
        {
            Reply::Fixture(reference) => scoped(id, reference),
            _ => Err(Refusal::new("FIXTURE_UNAVAILABLE")),
        }
    }

    /// Attach files to a file input, including a hidden one.
    /// # Errors
    /// Reject foreign fixtures or an unresolved file input.
    pub async fn upload(
        &self,
        element: &Element,
        fixtures: Vec<Reference>,
        deadline: Instant,
    ) -> Outcome<()> {
        let id = self.page()?.connection_id;
        for fixture in &fixtures {
            scoped(id, *fixture)?;
        }
        self.about(element, deadline, |page, frame| Request::PageWait {
            page,
            frame,
            locator: Some(element.locator_any()),
            condition: page::Condition::Attached {},
        })
        .await?;
        self.about(element, deadline, |page, frame| Request::PageUpload {
            page,
            frame,
            locator: element.locator_any(),
            fixtures: fixtures.clone(),
        })
        .await
        .map(drop)
    }

    async fn downloads(&self, id: Uuid) -> Outcome<Vec<Download<B::Artifact>>> {
        let Reply::Downloads(items) = self
            .request(id, Request::DownloadList {}, EVIDENCE_TIMEOUT)
            .await?
        else {
            return Err(Refusal::new("DOWNLOAD_LIST_FAILED"));
        };
        for item in &items {
            scoped(id, item.reference)?;
        }
        Ok(items)
    }

    /// Establish a baseline before clicking. A failed listing cannot prove
    /// that a completed download came from the new click.
    /// # Errors
    /// Report listing, click or transfer failures and ambiguous downloads.
    pub async fn download(&self, element: &Element, deadline: Instant) -> Outcome<B::Artifact> {
        let id = self.page()?.connection_id;
        remaining(deadline)?;
        let before: Vec<_> = self
            .downloads(id)
            .await?
            .into_iter()
            .map(|item| item.reference)
            .collect();
        self.act(
            element,
            page::Action::Click {},
            deadline.min(Instant::now() + ACTION_TIMEOUT),
        )
        .await?;
        self.await_download(
            id,
            &before,
            deadline.min(Instant::now() + Duration::from_secs(30)),
        )
        .await
        .map_err(|mut error| {
            // The click already happened. No failure here makes it safe to repeat.
            error.uncertain = true;
            error
        })
    }

    async fn await_download(
        &self,
        id: Uuid,
        before: &[Reference],
        deadline: Instant,
    ) -> Outcome<B::Artifact> {
        loop {
            let items = match self.downloads(id).await {
                Ok(items) => items,
                Err(error) => {
                    if matches!(
                        error.code.as_str(),
                        "FOREIGN_REFERENCE"
                            | "NO_BROWSER"
                            | "NOT_CONNECTED"
                            | "CAPABILITY_UNAVAILABLE"
                    ) || pause(deadline, "DOWNLOAD_TIMEOUT").await.is_err()
                    {
                        return Err(error);
                    }
                    continue;
                }
            };
            let mut fresh = items
                .into_iter()
                .filter(|item| !before.contains(&item.reference));
            let item = fresh.next();
            if fresh.next().is_some() {
                return Err(Refusal::new("AMBIGUOUS_DOWNLOAD"));
            }
            match item.map(|d| d.state) {
                Some(DownloadState::Complete(artifact)) => return Ok(artifact),
                Some(DownloadState::Failed(code)) => return Err(Refusal::new(code)),
                Some(DownloadState::Pending) => pause(deadline, "DOWNLOAD_TIMEOUT").await?,
                None => pause(deadline, "NO_DOWNLOAD").await?,
            }
        }
    }
}

fn scoped(id: Uuid, reference: Reference) -> Outcome<Reference> {
    if reference.connection_id != id || reference.id.is_nil() || reference.generation.is_nil() {
        return Err(Refusal::new("FOREIGN_REFERENCE"));
    }
    Ok(reference)
}

async fn pause(deadline: Instant, code: &str) -> Outcome<()> {
    let delay = RETRY_PAUSE * 4;
    if left(deadline) <= delay {
        return Err(Refusal::new(code));
    }
    tokio::time::sleep(delay).await;
    Ok(())
}

/// Normalize key names before the host checks its layout.
#[must_use]
pub fn key_name(key: &str) -> String {
    let mut modifiers = Vec::new();
    let mut rest = key;
    while let Some((prefix, after)) = rest.split_once(['-', '+']) {
        let modifier = match prefix.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "Control",
            "alt" => "Alt",
            "shift" => "Shift",
            "meta" | "cmd" => "Meta",
            "controlormeta" => "ControlOrMeta",
            _ => break,
        };
        if after.is_empty() {
            break;
        }
        modifiers.push(modifier);
        rest = after;
    }
    let name = match rest.to_ascii_lowercase().as_str() {
        "esc" | "escape" => "Escape",
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "space" => "Space",
        "enter" => "Enter",
        "tab" => "Tab",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        _ => rest,
    };
    modifiers.push(name);
    modifiers.join("+")
}

async fn retry_replaced<F, T>(deadline: Instant, attempt: impl Fn() -> F) -> Result<T, Refusal>
where
    F: Future<Output = Result<T, Refusal>>,
{
    loop {
        match attempt().await {
            Err(refusal) if refusal.replaced() && Instant::now() < deadline => {
                tokio::time::sleep(RETRY_PAUSE).await;
            }
            result => return result,
        }
    }
}

fn remaining(deadline: Instant) -> Outcome<Duration> {
    let time = left(deadline);
    if time.is_zero() {
        return Err(Refusal::new("CONDITION_TIMEOUT"));
    }
    Ok(time)
}

fn left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}
