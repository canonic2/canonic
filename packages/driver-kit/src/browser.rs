//! Launch owned headless sessions, keep page names scoped to a run, and
//! settle actions against the right document before returning to the caller.

use crate::element::Element;
use crate::locator::Locator;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// A trusted runtime. Implementations resolve only resources owned by the
/// given pool and connection. Artifact paths must be local and host-verified.
/// The driver never connects to an existing personal profile.
pub trait Backend: Clone + Send + Sync + 'static {
    type Engine: Send;
    fn connect(
        &self,
        pool: &str,
        directory: &std::path::Path,
        connection: Uuid,
        engine: Self::Engine,
    ) -> impl Future<Output = crate::error::Result<()>> + Send;
    fn call(
        &self,
        pool: &str,
        operation: &str,
        args: Value,
        connection: Uuid,
    ) -> impl Future<Output = crate::error::Result<Value>> + Send;
    fn active(&self, pool: &str) -> bool;
    fn close_connection(
        &self,
        pool: &str,
        connection: Uuid,
    ) -> impl Future<Output = crate::error::Result<()>> + Send;
    fn close(&self, pool: &str) -> impl Future<Output = crate::error::Result<()>> + Send;
}

/// Bound of one click, fill or key press.
const ACTION_TIMEOUT: Duration = Duration::from_secs(10);
/// Bound of one read that explains a failure.
const EVIDENCE_TIMEOUT: Duration = Duration::from_secs(5);
/// Bound of closing every browser; one disconnect takes up to 31 s.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(35);
/// Page text a failure keeps.
const PAGE_BYTES: u64 = 8192;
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

#[derive(Clone)]
pub struct Page {
    pub connection: Uuid,
    pub reference: Value,
}

/// A browser request that did not succeed.
#[derive(Debug, thiserror::Error)]
#[error("browser action refused ({code})")]
pub struct Refusal {
    pub code: String,
    /// Whether the page may have received the input.
    pub uncertain: bool,
}

impl Refusal {
    fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            uncertain: false,
        }
    }

    /// Reads a settled operation that did not succeed.
    fn settled(operation: &Value) -> Self {
        let result = &operation["result"];
        let code = [&result["cause"], &operation["code"], &operation["outcome"]]
            .into_iter()
            .find_map(Value::as_str);
        Self {
            code: code.unwrap_or("UNKNOWN").to_owned(),
            // A cause such as a stale page can follow input that was sent.
            uncertain: !matches!(operation["outcome"].as_str(), Some("failed" | "refused"))
                || operation["code"] == "INPUT_PARTIAL"
                || result["dispatchCompleted"] == true,
        }
    }

    /// Adds to `message` that input may have been sent.
    #[must_use]
    pub fn qualify(&self, mut message: String) -> String {
        if self.uncertain {
            message.push_str("; the page may have received part of the input");
        }
        message
    }

    /// Whether the page replaced its document before anything happened, so
    /// the request can be made again.
    #[must_use]
    pub fn replaced(&self) -> bool {
        !self.uncertain
            && matches!(
                self.code.as_str(),
                "DOCUMENT_CHANGED"
                    | "STALE_REFERENCE"
                    | "STALE_INPUT_OBSERVATION"
                    | "INPUT_OBSERVATION_STALE"
            )
    }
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
            || !page.reference.is_object()
            || self.pages.contains_key(name)
            || !self.owns(page.connection)
            || self
                .pages
                .values()
                .any(|p| p.connection == page.connection && p.reference == page.reference)
        {
            return Err("the page name is in use or its browser is not open".into());
        }
        self.insert(name, page);
        Ok(())
    }

    fn owns(&self, connection: Uuid) -> bool {
        self.pages
            .values()
            .any(|page| page.connection == connection)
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
            || timeout > crate::MAX_TIMEOUT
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
        if self
            .pages
            .values()
            .any(|other| other.connection == page.connection)
        {
            return self
                .send(&page, json!({"operation":"page_close"}), ACTION_TIMEOUT)
                .await
                .map(|_| ())
                .map_err(|refusal| refusal.code);
        }
        self.owners
            .close_connection(&self.pool, page.connection)
            .await
            .map_err(|error| error.message)
    }

    /// # Errors
    /// Returns `NO_PAGE` when no open page is selected.
    pub fn page(&self) -> Result<Page, Refusal> {
        self.current
            .as_ref()
            .and_then(|name| self.pages.get(name))
            .cloned()
            .ok_or_else(|| Refusal::new("NO_PAGE"))
    }

    /// Wait for the first page of the newly opened browser.
    async fn start(&self, connection: Uuid, timeout: Duration) -> Result<Page, String> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or("invalid browser timeout")?;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let wait = left.as_millis().clamp(1, 30_000);
            let status = self
                .call(connection, "browser_status", json!({"waitMs":wait}))
                .await
                .map_err(|error| error.message)?;
            let browser = &status["browser"];
            if browser["phase"] == "ready" && browser["selectedPage"].is_object() {
                return Ok(Page {
                    connection,
                    reference: browser["selectedPage"].clone(),
                });
            }
            let code = [
                &status["failure"],
                &browser["failure"]["code"],
                &browser["failure"],
            ]
            .into_iter()
            .find_map(Value::as_str);
            if let Some(code) = code {
                return Err(code.to_owned());
            }
            if status["waitExpired"] != true {
                return Err(format!(
                    "it stopped while starting ({})",
                    browser["phase"].as_str().unwrap_or("unknown")
                ));
            }
            if left.is_zero() {
                return Err("it was still starting when the run's time ran out".to_owned());
            }
        }
    }

    async fn call(
        &self,
        connection: Uuid,
        operation: &str,
        args: Value,
    ) -> crate::error::Result<Value> {
        self.owners
            .call(&self.pool, operation, args, connection)
            .await
    }

    /// Makes one request to `page` and waits for its result.
    ///
    /// # Errors
    /// Returns a refusal for invalid page requests or a failed browser operation.
    /// Check `uncertain` before deciding whether another attempt is safe.
    pub async fn send(
        &self,
        page: &Page,
        mut request: Value,
        timeout: Duration,
    ) -> Result<Value, Refusal> {
        if !request.is_object() {
            return Err(Refusal::new("INVALID_ARGUMENT"));
        }
        request["page"] = page.reference.clone();
        self.request(page.connection, request, timeout).await
    }

    /// Makes one request to a browser and waits for its result.
    ///
    /// # Errors
    /// Rejects invalid requests, timeouts and foreign connections. A transport
    /// or receipt failure can leave the operation's outcome uncertain.
    pub async fn request(
        &self,
        connection: Uuid,
        request: Value,
        timeout: Duration,
    ) -> Result<Value, Refusal> {
        if !request.is_object() || timeout.is_zero() || timeout > crate::MAX_TIMEOUT {
            return Err(Refusal::new("INVALID_ARGUMENT"));
        }
        if !self.owns(connection) {
            return Err(Refusal::new("NO_BROWSER"));
        }
        let refused = |error: crate::error::Error| Refusal {
            uncertain: matches!(
                error.code.as_str(),
                "TRANSPORT_IO"
                    | "SESSION_UNCERTAIN"
                    | "BATCH_OUTCOME_UNKNOWN"
                    | "CLIENT_STOPPED"
                    | "CONNECTION_CLOSED"
            ),
            code: error.code,
        };
        let sent = self
            .call(
                connection,
                "browser_send",
                json!({"request":request,"timeoutMs":timeout.as_millis().max(1)}),
            )
            .await
            .map_err(refused)?;
        let id = sent["operation"]["id"].clone();
        if id.is_null() {
            return Err(Refusal {
                code: "NO_RECEIPT".into(),
                uncertain: true,
            });
        }
        // A dialog that input opens holds the input's reply until it is
        // answered, so input that opened one has been delivered.
        let input = matches!(
            request["operation"].as_str(),
            Some("page_action" | "page_input")
        );
        let wait_ms = if input { 250 } else { 1000 };
        // The browser settles its own timeouts; this only bounds a lost reply.
        let deadline = Instant::now()
            .checked_add(timeout)
            .and_then(|t| t.checked_add(EVIDENCE_TIMEOUT))
            .ok_or_else(|| Refusal::new("INVALID_TIMEOUT"))?;
        loop {
            let status = self
                .call(
                    connection,
                    "browser_status",
                    json!({"operationId":id,"waitMs":wait_ms}),
                )
                .await
                .map_err(|error| Refusal {
                    code: error.code,
                    uncertain: true,
                })?;
            let operation = &status["operation"];
            if operation["settled"] == true {
                if operation["outcome"] == "succeeded" {
                    return Ok(operation["result"].clone());
                }
                return Err(Refusal::settled(operation));
            }
            if input
                && !self
                    .dialogs(connection, &request["page"])
                    .await
                    .map_err(|error| Refusal {
                        uncertain: true,
                        ..error
                    })?
                    .is_empty()
            {
                return Ok(Value::Null);
            }
            if Instant::now() >= deadline {
                return Err(Refusal {
                    code: "CONDITION_TIMEOUT".to_owned(),
                    uncertain: true,
                });
            }
        }
    }

    /// The frame an element is in, once the page shows it.
    async fn frame(
        &self,
        page: &Page,
        name: Option<&str>,
        deadline: Instant,
    ) -> Result<Value, Refusal> {
        let Some(name) = name else {
            return Ok(Value::Null);
        };
        let locator = Element::frame_locator(name);
        let found = async {
            self.send(
                page,
                json!({"operation":"page_wait","locator":locator,"condition":{"kind":"attached"}}),
                left(deadline),
            )
            .await?;
            self.send(
                page,
                json!({"operation":"frame_enter","locator":locator}),
                left(deadline),
            )
            .await
        };
        match found.await {
            Ok(entered) => Ok(entered["frame"].clone()),
            Err(refusal) => Err(match refusal.code.as_str() {
                "CONDITION_TIMEOUT" | "ELEMENT_NOT_FOUND" => Refusal::new("NO_FRAME"),
                "AMBIGUOUS_LOCATOR" => Refusal::new("AMBIGUOUS_FRAME"),
                _ => refusal,
            }),
        }
    }

    /// Makes a request about `element`, again if its document is replaced
    /// before anything happened.
    ///
    /// # Errors
    /// Fails if the target cannot be resolved or the browser refuses the
    /// request. A lost reply can leave the outcome uncertain.
    pub async fn about(
        &self,
        element: &Element,
        request: &Value,
        deadline: Instant,
    ) -> Result<Value, Refusal> {
        let page = self.page()?;
        retry_replaced(deadline, || async {
            let frame = self
                .frame(&page, element.frame.as_deref(), deadline)
                .await?;
            self.send(&page, framed(request, &frame), left(deadline))
                .await
        })
        .await
    }

    /// Waits until exactly one visible match meets `condition`.
    ///
    /// # Errors
    /// Returns a refusal if the condition cannot be confirmed by the deadline
    /// or the browser cannot observe the page.
    pub async fn wait(
        &self,
        element: &Element,
        condition: Value,
        deadline: Instant,
    ) -> Result<(), Refusal> {
        let request =
            json!({"operation":"page_wait","locator":element.locator(),"condition":condition});
        self.about(element, &request, deadline).await.map(|_| ())
    }

    /// Acts on the one visible match.
    ///
    /// # Errors
    /// Fails if the element cannot be resolved or the action fails. An
    /// uncertain outcome means the input may already have reached the page.
    pub async fn act(
        &self,
        element: &Element,
        action: Value,
        deadline: Instant,
    ) -> Result<(), Refusal> {
        // An ambiguous action would leave the page's input uncertain, so the
        // match is settled first.
        self.wait(element, json!({"kind":"visible"}), deadline)
            .await?;
        let request =
            json!({"operation":"page_action","locator":element.locator(),"action":action});
        self.about(element, &request, deadline).await.map(|_| ())
    }

    /// Presses a key wherever the page's focus is.
    ///
    /// # Errors
    /// Returns a refusal if no page is selected or the key press cannot be
    /// confirmed by the deadline.
    pub async fn press(&self, key: &str, deadline: Instant) -> Result<(), Refusal> {
        let page = self.page()?;
        retry_replaced(deadline, || async {
            let seen = self
                .send(
                    &page,
                    json!({"operation":"page_read","read":"geometry"}),
                    left(deadline),
                )
                .await?;
            let request = json!({
                "operation":"page_input","observation":seen["inputObservation"],
                "actions":[{"kind":"key_press","key":key}],
            });
            self.send(&page, request, left(deadline)).await
        })
        .await
        .map(|_| ())
    }

    /// Reads `read` of one match; `None` when the page cannot answer.
    pub async fn read(&self, element: &Element, locator: Locator, read: &str) -> Option<Value> {
        let request = json!({
            "operation":"page_read","locator":locator,"read":read,"maxBytes":PAGE_BYTES,
        });
        let deadline = Instant::now() + EVIDENCE_TIMEOUT;
        let result = self.about(element, &request, deadline).await.ok()?;
        Some(result["result"].clone())
    }

    pub async fn count(&self, element: &Element, locator: Locator) -> Option<u64> {
        self.read(element, locator, "count").await?["value"].as_u64()
    }

    /// The page as assistive technology reads it, and whether it was cut.
    pub async fn text(&self) -> Option<(String, bool)> {
        let page = self.page().ok()?;
        let request = json!({"operation":"page_read","read":"aria","maxBytes":PAGE_BYTES});
        let result = self.send(&page, request, EVIDENCE_TIMEOUT).await.ok()?;
        let result = &result["result"];
        Some((
            result["value"].as_str()?.to_owned(),
            result["truncated"] == true,
        ))
    }

    /// # Errors
    /// Fails if the active page cannot be captured or its attachment is unreadable.
    pub async fn screenshot(&self, timeout: Duration) -> Result<Vec<u8>, Refusal> {
        let page = self.page()?;
        let request = json!({"operation":"page_screenshot","capture":{}});
        let result = self.send(&page, request, timeout).await?;
        result["attachment"]["path"]
            .as_str()
            .and_then(|path| std::fs::read(path).ok())
            .ok_or_else(|| Refusal::new("CAPTURE_UNREADABLE"))
    }

    pub async fn url(&self) -> Option<String> {
        let page = self.page().ok()?;
        let request = json!({"operation":"page_read","read":"geometry"});
        let result = self.send(&page, request, EVIDENCE_TIMEOUT).await.ok()?;
        result["result"]["url"].as_str().map(str::to_owned)
    }

    /// The dialogs `page` is waiting on: each one's reference and its type,
    /// message and default prompt.
    ///
    /// # Errors
    /// Fails for a foreign connection or if the browser status request fails.
    pub async fn dialogs(
        &self,
        connection: Uuid,
        page: &Value,
    ) -> Result<Vec<(Value, Value)>, Refusal> {
        if !self.owns(connection) {
            return Err(Refusal::new("NO_BROWSER"));
        }
        let status = self
            .call(connection, "browser_status", json!({"includeDetails":true}))
            .await
            .map_err(|error| Refusal::new(error.code))?;
        let browser = &status["browser"];
        let on_page = |parent: &Value| parent["id"] == page["id"];
        // Chrome lists callbacks; the other engines list dialogs as resources.
        let listed = ["callbacks", "resources"].into_iter().flat_map(|field| {
            browser[field]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| item["kind"] == "dialog")
                .filter(|item| on_page(&item["page"]) || on_page(&item["parent"]))
        });
        Ok(listed
            .map(|item| (item["reference"].clone(), item["details"].clone()))
            .collect())
    }

    /// Every download the browser holds.
    pub async fn downloads(&self, connection: Uuid) -> Vec<Value> {
        let listed = self
            .request(
                connection,
                json!({"operation":"download_list"}),
                EVIDENCE_TIMEOUT,
            )
            .await
            .unwrap_or_default();
        listed["items"].as_array().cloned().unwrap_or_default()
    }
}

async fn retry_replaced<F>(
    deadline: Instant,
    attempt: impl Fn() -> F + Send,
) -> Result<Value, Refusal>
where
    F: Future<Output = Result<Value, Refusal>> + Send,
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

fn left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn framed(request: &Value, frame: &Value) -> Value {
    let mut request = request.clone();
    if !frame.is_null() {
        request["frame"] = frame.clone();
    }
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stale page is safe to try again only when nothing was sent to it.
    #[test]
    fn input_that_was_sent_is_never_repeated() {
        let before = json!({"outcome":"failed","code":"INPUT_OBSERVATION_STALE","result":null});
        assert!(Refusal::settled(&before).replaced());
        for sent in [
            json!({"outcome":"failed","code":"INPUT_PARTIAL","result":{"cause":"INPUT_OBSERVATION_STALE"}}),
            json!({"outcome":"unknown","code":"OUTCOME_UNKNOWN","result":{"cause":"DOCUMENT_CHANGED"}}),
            json!({"outcome":"failed","code":"STALE_REFERENCE","result":{"dispatchCompleted":true}}),
        ] {
            let refusal = Refusal::settled(&sent);
            assert!(!refusal.replaced(), "{sent}");
            assert!(refusal.qualify(String::new()).contains("may have received"));
        }
    }
}
