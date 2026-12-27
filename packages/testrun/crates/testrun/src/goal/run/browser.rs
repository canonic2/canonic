//! Browser steps: a goal starts its own headless browsers, each with a new
//! profile in the run root, and closes them when it ends. They never touch a
//! browser the Testrun manager or a person has open.

use super::{Failure, Runner, Step0, expand};
use crate::browser::contract::Engine;
use canonic_driver_kit::browser::Page;
pub(super) type Browsers = canonic_driver_kit::browser::Browsers<crate::drivers::Browser>;
use crate::goal::element::Element;
use crate::goal::page::{
    Address, FAILURE_SCREENSHOT, Message, Opened, PageStep, Saved, State, browser_key,
};
use base64::Engine as _;
use serde_json::{Value, json};
use std::io::Read;
use std::time::{Duration, Instant};

/// Default bound of one `expect`.
const EXPECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Bound of one click, fill or key press.
const ACTION_TIMEOUT: Duration = Duration::from_secs(10);
/// Bound of one page load.
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// Bound of one read that explains a failure.
const EVIDENCE_TIMEOUT: Duration = Duration::from_secs(5);
/// Matches an ambiguous name lists.
const LISTED_MATCHES: u64 = 5;
/// Pause before repeating a step whose document was replaced.
const RETRY_PAUSE: Duration = Duration::from_millis(50);

/// A screenshot kept as evidence.
#[derive(Clone)]
pub(crate) struct Screenshot {
    pub(crate) name: String,
    pub(crate) png: Vec<u8>,
    pub(crate) frame: Option<Vec<u8>>,
}

impl std::fmt::Debug for Screenshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Screenshot({}, {} bytes)",
            self.name,
            self.png.len()
        )
    }
}

/// The media type a browser gives an uploaded file, by its extension.
fn mime_type(name: &str) -> &'static str {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase());
    match extension.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("json") => "application/json",
        Some("csv") => "text/csv",
        Some("txt" | "md") => "text/plain",
        Some("html" | "htm") => "text/html",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

fn left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

impl Runner<'_> {
    fn browser_timeout(&self, default: Duration) -> Duration {
        self.driver_timeout(default).min(Duration::from_millis(
            crate::browser::contract::MAX_TIMEOUT_MS,
        ))
    }

    pub(super) async fn page_step(&mut self, line: usize, step: &PageStep) -> Step0 {
        if self.devices.on_device() && !matches!(step, PageStep::Open { .. } | PageStep::On(_)) {
            return self.device_step(line, step).await;
        }
        match step {
            PageStep::Open {
                opened: Opened::Browser { engine, url },
                name,
            } => self.open(line, *engine, url, name).await,
            PageStep::Open {
                opened:
                    Opened::Device {
                        target,
                        app,
                        install,
                    },
                name,
            } => {
                self.open_app(line, target, app, install.as_deref(), name)
                    .await
            }
            PageStep::On(name) => self.select(line, name),
            PageStep::Goto(url) => {
                let url = expand(url, &self.vars().await);
                self.navigate(line, json!({"kind":"goto","url":url})).await
            }
            PageStep::Reload => self.navigate(line, json!({"kind":"reload"})).await,
            PageStep::Fill { element, value } => {
                let value = expand(value, &self.vars().await);
                self.act_on(line, element, json!({"kind":"fill","value":value}))
                    .await
            }
            PageStep::Expect {
                element,
                state,
                within,
            } => self.expect(line, element, state, *within).await,
            PageStep::ExpectUrl { url, within } => self.expect_url(line, url, *within).await,
            PageStep::Screenshot(name) => self.screenshot(line, name).await,
            PageStep::Save { what, name } => {
                let value = match what {
                    Saved::Url => self.browsers.url().await.ok_or_else(|| {
                        self.failure(line, refused("NO_PAGE").unwrap_or_default())
                    })?,
                    Saved::Element(element) => self.page_value(line, element).await?,
                };
                self.save(name, value);
                Ok(())
            }
            PageStep::Popup { name, within } => self.popup(line, name, *within).await,
            PageStep::Dialog {
                message,
                accept,
                prompt,
                within,
            } => {
                self.dialog(line, message.as_ref(), *accept, prompt.as_deref(), *within)
                    .await
            }
            PageStep::Upload { element, paths } => self.upload(line, element, paths).await,
            PageStep::Download { element, path } => self.download(line, element, path).await,
            PageStep::Relaunch | PageStep::Swipe(_) | PageStep::ScrollTo { .. } => {
                let message = if self.browsers.on_page() {
                    "This step works on a phone's screen; a page scrolls to an element when a step uses it"
                } else {
                    "This step needs an app; `open` one on a device first"
                };
                Err(self.failure(line, message))
            }
        }
    }

    /// A step on the app steps act on; `open` and `on` choose what that is.
    async fn device_step(&mut self, line: usize, step: &PageStep) -> Step0 {
        match step {
            PageStep::Open { .. } | PageStep::On(_) => {
                unreachable!("page_step chooses what `open` and `on` act on")
            }
            PageStep::Goto(url) => self.open_link(line, url).await,
            PageStep::Relaunch => self.relaunch(line).await,
            PageStep::Swipe(direction) => self.swipe(line, *direction).await,
            PageStep::ScrollTo { direction, element } => {
                self.scroll_to(line, *direction, element).await
            }
            PageStep::Fill { element, value } => self.type_into(line, element, value).await,
            PageStep::Expect {
                element,
                state,
                within,
            } => self.device_expect(line, element, state, *within).await,
            PageStep::Screenshot(name) => self.device_screenshot(line, name).await,
            PageStep::Save {
                what: Saved::Element(element),
                name,
            } => {
                let value = self.device_value(line, element).await?;
                self.save(name, value);
                Ok(())
            }
            PageStep::Save {
                what: Saved::Url, ..
            }
            | PageStep::Reload
            | PageStep::ExpectUrl { .. }
            | PageStep::Popup { .. }
            | PageStep::Dialog { .. }
            | PageStep::Upload { .. }
            | PageStep::Download { .. } => Err(self.failure(
                line,
                "This step works on a page, not in an app; switch to a page with `on NAME`",
            )),
        }
    }

    /// Keeps `value` for later steps, which read it as `${NAME}`.
    fn save(&self, name: &str, value: String) {
        self.context()
            .env
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(name.to_owned(), value);
    }

    /// Closes the page or app called `name`, so a new one can take the name.
    pub(super) async fn free_name(&mut self, line: usize, name: &str) -> Step0 {
        self.devices
            .close_app(name)
            .await
            .map_err(|e| self.failure(line, format!("Cannot close the app `{name}`: {e}")))?;
        self.browsers.close_page(name).await.map_err(|message| {
            self.failure(line, format!("Cannot close the page `{name}`: {message}"))
        })
    }

    async fn open(&mut self, line: usize, engine: Engine, url: &str, name: &str) -> Step0 {
        let url = expand(url, &self.vars().await);
        self.evidence.programs.push(json!({
            "line":line,"kind":"browser","engine":engine,"url":self.shown(&url),
        }));
        self.free_name(line, name).await?;
        // Until this browser starts, no page or app belongs to the step.
        self.browsers.select_program();
        self.devices.deselect();
        let directory = self.context().root_path.clone();
        self.browsers
            .open(name, engine, &directory, self.remaining())
            .await
            .map_err(|message| {
                self.failure(line, format!("Cannot start {}: {message}", engine.name()))
            })?;
        self.navigate(line, json!({"kind":"goto","url":url})).await
    }

    fn select(&mut self, line: usize, name: &str) -> Step0 {
        let program = self
            .programs
            .iter()
            .map(|program| program.session.kind)
            .find(|kind| kind.name() == name);
        if let Some(kind) = program {
            // `exit` reads the selected program from here on.
            self.settle_exit()?;
            self.select_program(kind);
        } else if self.browsers.select(name) {
            self.devices.deselect();
        } else if self.devices.select(name) {
            self.browsers.select_program();
        } else {
            return Err(self.failure(line, format!("`{name}` is not open")));
        }
        Ok(())
    }

    /// Closes the page or app steps act on.
    pub(super) async fn close_page(&mut self, line: usize) -> Step0 {
        if let Some(name) = self.devices.current().map(str::to_owned) {
            return self
                .devices
                .close_app(&name)
                .await
                .map_err(|e| self.failure(line, format!("Cannot close the app `{name}`: {e}")));
        }
        let name = self.browsers.current().unwrap_or_default().to_owned();
        self.browsers
            .close_page(&name)
            .await
            .map_err(|message| self.failure(line, message))
    }

    async fn navigate(&mut self, line: usize, navigation: Value) -> Step0 {
        let timeout = self.browser_timeout(LOAD_TIMEOUT);
        let request = json!({"operation":"page_navigate","navigation":navigation});
        let loaded = match self.browsers.page() {
            Ok(page) => self.browsers.send(&page, request, timeout).await,
            Err(refusal) => Err(refusal),
        };
        loaded.map(|_| ()).map_err(|refusal| {
            let url = navigation["url"].as_str().unwrap_or("the page");
            self.failure(
                line,
                match refusal.code.as_str() {
                    "NAVIGATION_FAILED" => {
                        format!("Cannot load {url}; check that its server is running")
                    }
                    "NAVIGATION_DOWNLOAD" => format!("{url} is a download, not a page"),
                    "INVALID_NAVIGATION_URL" => {
                        format!(
                            "`{url}` is not an address a goal can open; use an http or https URL"
                        )
                    }
                    code => refused(code).unwrap_or_else(|| {
                        format!("Cannot load {url} within {} s ({code})", timeout.as_secs())
                    }),
                },
            )
        })
    }

    async fn act_on(&mut self, line: usize, element: &Element, action: Value) -> Step0 {
        let timeout = self.browser_timeout(ACTION_TIMEOUT);
        let acted = self
            .browsers
            .act(element, action, Instant::now() + timeout)
            .await;
        let Err(refusal) = acted else {
            return Ok(());
        };
        let message = self.explain(element, &refusal.code, timeout).await;
        Err(self.failure(line, refusal.qualify(message)))
    }

    /// Clicks an element of the current page, or taps one in the current app.
    pub(super) async fn click_on(&mut self, line: usize, element: &Element) -> Step0 {
        if self.devices.on_device() {
            return self.tap(line, element).await;
        }
        self.act_on(line, element, json!({"kind":"click"})).await
    }

    /// Presses keys on the current page or device.
    pub(super) async fn press_on(&mut self, line: usize, keys: &[String]) -> Step0 {
        if self.devices.on_device() {
            return self.press_keys(line, keys).await;
        }
        for key in keys {
            let spelled = browser_key(key).map_err(|message| self.failure(line, message))?;
            let deadline = Instant::now() + self.browser_timeout(ACTION_TIMEOUT);
            if let Err(refusal) = self.browsers.press(&spelled, deadline).await {
                let message = refused(&refusal.code)
                    .unwrap_or_else(|| format!("Cannot press `{key}` ({})", refusal.code));
                return Err(self.failure(line, refusal.qualify(message)));
            }
        }
        Ok(())
    }

    async fn expect(
        &mut self,
        line: usize,
        element: &Element,
        state: &State,
        within: Option<Duration>,
    ) -> Step0 {
        let condition = match state {
            State::Visible => json!({"kind":"visible"}),
            State::Gone => json!({"kind":"count","value":0}),
            State::Enabled => json!({"kind":"enabled"}),
            State::Disabled => json!({"kind":"disabled"}),
            State::On => json!({"kind":"checked"}),
            State::Off => json!({"kind":"unchecked"}),
            State::Value(value) => {
                json!({"kind":"value","value":expand(value, &self.vars().await)})
            }
        };
        let timeout = self.browser_timeout(within.unwrap_or(EXPECT_TIMEOUT));
        let deadline = Instant::now() + timeout;
        let Err(refusal) = self.browsers.wait(element, condition, deadline).await else {
            return Ok(());
        };
        // Nothing is left in a frame that is gone.
        if *state == State::Gone && refusal.code == "NO_FRAME" {
            return Ok(());
        }
        let wanted = match state {
            State::Visible => None,
            State::Gone => Some("is still on the page".to_owned()),
            State::Enabled => Some("is not enabled".to_owned()),
            State::Disabled => Some("is not disabled".to_owned()),
            State::On => Some("is not on".to_owned()),
            State::Off => Some("is not off".to_owned()),
            State::Value(_) => Some(self.value_message(element).await),
        };
        let message = match wanted {
            Some(wanted) if refusal.code == "CONDITION_TIMEOUT" => {
                let present = self.browsers.count(element, element.matches()).await;
                if present == Some(0) {
                    self.explain(element, &refusal.code, timeout).await
                } else {
                    format!("{element} {wanted} after {}", seconds(timeout))
                }
            }
            _ => self.explain(element, &refusal.code, timeout).await,
        };
        Err(self.failure(line, message))
    }

    async fn value_message(&self, element: &Element) -> String {
        let state = self
            .browsers
            .read(element, element.locator(), "state")
            .await
            .unwrap_or_default();
        match state["value"]["value"].as_str() {
            Some(value) if state["truncated"] == true => {
                format!("has the value `{}…`", self.goal.mask.apply_cut(value))
            }
            Some(value) => format!("has the value `{value}`"),
            None => "does not have that value".to_owned(),
        }
    }

    async fn expect_url(&mut self, line: usize, url: &Address, within: Option<Duration>) -> Step0 {
        let (condition, wanted) = match url {
            Address::Pattern(source) => (
                json!({
                    "kind":"url_match","matcher":{"kind":"regex","pattern":source},
                    "waitUntil":"commit",
                }),
                format!("/{source}/"),
            ),
            Address::Exact(url) => {
                let url = expand(url, &self.vars().await);
                // `http://acme.test` and `http://acme.test/` are one address.
                let parsed = url::Url::parse(&url).map_err(|_| {
                    self.failure(
                        line,
                        format!("`{url}` is not a full URL; write one, or a `/…/` pattern"),
                    )
                })?;
                let url = String::from(parsed);
                (json!({"kind":"url","value":url}), url)
            }
        };
        let timeout = self.browser_timeout(within.unwrap_or(EXPECT_TIMEOUT));
        let request = json!({"operation":"page_wait","condition":condition});
        let met = match self.browsers.page() {
            Ok(page) => self.browsers.send(&page, request, timeout).await,
            Err(refusal) => Err(refusal),
        };
        let Err(refusal) = met else {
            return Ok(());
        };
        let message = match refused(&refusal.code) {
            Some(message) => message,
            None if refusal.code != "CONDITION_TIMEOUT" => {
                format!("Cannot check the page's URL ({})", refusal.code)
            }
            None => {
                let actual = self
                    .browsers
                    .url()
                    .await
                    .unwrap_or_else(|| "unknown".into());
                format!(
                    "The page's URL did not become {wanted} within {}; it is {actual}",
                    seconds(timeout)
                )
            }
        };
        Err(self.failure(line, message))
    }

    async fn screenshot(&mut self, line: usize, name: &str) -> Step0 {
        let timeout = self.browser_timeout(LOAD_TIMEOUT);
        let png = self.browsers.screenshot(timeout).await.map_err(|refusal| {
            let message = refused(&refusal.code)
                .unwrap_or_else(|| format!("Cannot take the screenshot ({})", refusal.code));
            self.failure(line, message)
        })?;
        self.keep_screenshot(line, name, png, None)
    }

    /// Keeps a screenshot the goal named.
    pub(super) fn keep_screenshot(
        &mut self,
        line: usize,
        name: &str,
        png: Vec<u8>,
        frame: Option<Vec<u8>>,
    ) -> Step0 {
        // Names that differ only in case are one file on many disks.
        let taken = |shot: &Screenshot| shot.name.eq_ignore_ascii_case(name);
        if self.evidence.screenshots.iter().any(taken) {
            return Err(self.failure(line, format!("Screenshot `{name}` was taken already")));
        }
        self.evidence.screenshots.push(Screenshot {
            name: name.to_owned(),
            png,
            frame,
        });
        Ok(())
    }

    /// A field's value, or else an element's text, for `save`.
    pub(super) async fn page_value(
        &mut self,
        line: usize,
        element: &Element,
    ) -> Result<String, Box<Failure>> {
        let timeout = self.browser_timeout(EXPECT_TIMEOUT);
        let shown = self
            .browsers
            .wait(element, json!({"kind":"visible"}), Instant::now() + timeout)
            .await;
        if let Err(refusal) = shown {
            let message = self.explain(element, &refusal.code, timeout).await;
            return Err(self.failure(line, message));
        }
        let state = self
            .browsers
            .read(element, element.locator(), "state")
            .await;
        let read = match state {
            Some(state) if state["value"]["value"].is_string() => state,
            _ => {
                let text = self.browsers.read(element, element.locator(), "text").await;
                match text {
                    Some(text) => {
                        json!({"value":{"value":text["value"]},"truncated":text["truncated"]})
                    }
                    None => {
                        return Err(self.failure(line, format!("Cannot read {element}")));
                    }
                }
            }
        };
        if read["truncated"] == true {
            return Err(self.failure(line, format!("{element} holds too much text to save")));
        }
        Ok(read["value"]["value"]
            .as_str()
            .unwrap_or_default()
            .to_owned())
    }

    /// The page steps act on, or the failure that names what is missing.
    fn current_page(&self, line: usize) -> Result<Page, Box<Failure>> {
        self.browsers
            .page()
            .map_err(|refusal| self.failure(line, refused(&refusal.code).unwrap_or_default()))
    }

    /// Follows the page the current page opened.
    async fn popup(&mut self, line: usize, name: &str, within: Option<Duration>) -> Step0 {
        let opener = self.current_page(line)?;
        let known: Vec<Value> = self
            .browsers
            .pages()
            .map(|page| page.reference["id"].clone())
            .collect();
        let timeout = self.browser_timeout(within.unwrap_or(EXPECT_TIMEOUT));
        let deadline = Instant::now() + timeout;
        let opened = loop {
            let listed = self
                .browsers
                .request(
                    opener.connection,
                    json!({"operation":"page_list"}),
                    left(deadline).max(EVIDENCE_TIMEOUT),
                )
                .await;
            let fresh: Vec<Value> = match listed {
                Ok(listed) => listed["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|item| item["reference"].clone())
                    .filter(|reference| !known.contains(&reference["id"]))
                    .collect(),
                Err(refusal) => {
                    let message = refused(&refusal.code).unwrap_or_else(|| {
                        format!("Cannot list the browser's pages ({})", refusal.code)
                    });
                    return Err(self.failure(line, message));
                }
            };
            match fresh.as_slice() {
                [one] => break one.clone(),
                [] if Instant::now() + RETRY_PAUSE * 4 < deadline => {
                    tokio::time::sleep(RETRY_PAUSE * 4).await;
                }
                [] => {
                    return Err(self.failure(
                        line,
                        format!("The page opened no new page within {}", seconds(timeout)),
                    ));
                }
                more => {
                    return Err(self.failure(
                        line,
                        format!(
                            "The page opened {} new pages; follow each with `popup` right after the step that opens it",
                            more.len()
                        ),
                    ));
                }
            }
        };
        self.free_name(line, name).await?;
        self.browsers
            .attach(
                name,
                Page {
                    connection: opener.connection,
                    reference: opened,
                },
            )
            .map_err(|error| self.failure(line, error))
    }

    /// Answers the current page's JavaScript dialog.
    async fn dialog(
        &mut self,
        line: usize,
        message: Option<&Message>,
        accept: bool,
        prompt: Option<&str>,
        within: Option<Duration>,
    ) -> Step0 {
        let page = self.current_page(line)?;
        let pattern = match message {
            Some(Message::Pattern(source)) => Some(
                regex::Regex::new(source).map_err(|error| self.failure(line, error.to_string()))?,
            ),
            _ => None,
        };
        let fits = |text: &str| match message {
            None => true,
            Some(Message::Contains(part)) => text.to_lowercase().contains(&part.to_lowercase()),
            Some(Message::Pattern(_)) => pattern.as_ref().is_some_and(|re| re.is_match(text)),
        };
        let timeout = self.browser_timeout(within.unwrap_or(EXPECT_TIMEOUT));
        let deadline = Instant::now() + timeout;
        let (reference, shown) = loop {
            let pending = self
                .browsers
                .dialogs(page.connection, &page.reference)
                .await;
            let pending = pending.map_err(|refusal| {
                let message = refused(&refusal.code).unwrap_or_else(|| {
                    format!("Cannot read the page's dialogs ({})", refusal.code)
                });
                self.failure(line, message)
            })?;
            if let Some((reference, details)) = pending.first() {
                let text = details["message"].as_str().unwrap_or_default().to_owned();
                break (reference.clone(), text);
            }
            if Instant::now() + RETRY_PAUSE * 4 >= deadline {
                return Err(self.failure(
                    line,
                    format!("The page showed no dialog within {}", seconds(timeout)),
                ));
            }
            tokio::time::sleep(RETRY_PAUSE * 4).await;
        };
        if !fits(&shown) {
            // Left open, so the page waits for its answer as it would for a person.
            return Err(self.failure(
                line,
                format!("The page's dialog says `{}`", self.shown(&shown)),
            ));
        }
        let mut response = json!({"kind":"dialog","accept":accept});
        if let Some(text) = prompt {
            response["promptText"] = json!(expand(text, &self.vars().await));
        }
        let answered = self
            .browsers
            .request(
                page.connection,
                json!({"operation":"callback_resolve","callback":reference,"response":response}),
                self.browser_timeout(ACTION_TIMEOUT),
            )
            .await;
        answered.map(|_| ()).map_err(|refusal| {
            let message = refused(&refusal.code)
                .unwrap_or_else(|| format!("Cannot answer the dialog ({})", refusal.code));
            self.failure(line, refusal.qualify(message))
        })
    }

    /// Attaches files from the working directory to a file input.
    async fn upload(&mut self, line: usize, element: &Element, paths: &[String]) -> Step0 {
        let page = self.current_page(line)?;
        let mut fixtures = Vec::new();
        for relative in paths {
            let path = self.run_path(line, relative)?;
            let file = if self.markdown {
                std::fs::File::open(&path)
            } else {
                super::workflow::files::open(&self.context().work(), relative, false)
            }
            .map_err(|error| self.failure(line, format!("Cannot open `{relative}`: {error}")))?;
            let mut bytes = Vec::new();
            file.take(crate::browser::transfer::FIXTURE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| {
                    self.failure(line, format!("Cannot read `{relative}`: {error}"))
                })?;
            if bytes.len() > crate::browser::transfer::FIXTURE_BYTES {
                return Err(self.failure(
                    line,
                    format!("`{relative}` is larger than a browser takes in one upload (4 MiB)"),
                ));
            }
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| relative.clone());
            let registration = json!({
                "operation":"fixture_register",
                "fixture":{
                    "name":name,"mimeType":mime_type(&name),
                    "dataBase64":base64::engine::general_purpose::STANDARD.encode(&bytes),
                    "provenance":"seed_asset",
                    "cleared":{"by":"testrun goal","method":format!("file {relative} in the goal's working directory")},
                },
            });
            let registered = self
                .browsers
                .request(
                    page.connection,
                    registration,
                    self.browser_timeout(ACTION_TIMEOUT),
                )
                .await
                .map_err(|refusal| {
                    self.failure(
                        line,
                        format!("Cannot attach `{relative}` ({})", refusal.code),
                    )
                })?;
            fixtures.push(registered["fixture"]["reference"].clone());
        }
        let timeout = self.browser_timeout(ACTION_TIMEOUT);
        let deadline = Instant::now() + timeout;
        let attached = json!({
            "operation":"page_wait","locator":element.locator_any(),"condition":{"kind":"attached"},
        });
        if let Err(refusal) = self.browsers.about(element, &attached, deadline).await {
            let message = self.explain(element, &refusal.code, timeout).await;
            return Err(self.failure(line, message));
        }
        let request =
            json!({"operation":"page_upload","locator":element.locator_any(),"fixtures":fixtures});
        let uploaded = self.browsers.about(element, &request, deadline).await;
        let Err(refusal) = uploaded else {
            return Ok(());
        };
        let message = self.explain(element, &refusal.code, timeout).await;
        Err(self.failure(line, refusal.qualify(message)))
    }

    /// Clicks an element and keeps the file it downloads.
    async fn download(&mut self, line: usize, element: &Element, relative: &str) -> Step0 {
        let destination = self.run_path(line, relative)?;
        let page = self.current_page(line)?;
        let before: Vec<Value> = self
            .browsers
            .downloads(page.connection)
            .await
            .iter()
            .map(|download| download["reference"]["id"].clone())
            .collect();
        self.act_on(line, element, json!({"kind":"click"})).await?;
        let timeout = self.browser_timeout(LOAD_TIMEOUT);
        let deadline = Instant::now() + timeout;
        let finished = loop {
            let fresh: Vec<Value> = self
                .browsers
                .downloads(page.connection)
                .await
                .into_iter()
                .filter(|download| !before.contains(&download["reference"]["id"]))
                .collect();
            let done = fresh.iter().find(|download| {
                matches!(
                    download["state"].as_str(),
                    Some("complete" | "partial_or_failed" | "cancelled" | "canceled")
                )
            });
            if let Some(done) = done {
                break done.clone();
            }
            if Instant::now() + RETRY_PAUSE * 4 >= deadline {
                let message = if fresh.is_empty() {
                    format!(
                        "Clicking {element} started no download within {}",
                        seconds(timeout)
                    )
                } else {
                    format!(
                        "The download from {element} did not finish within {}",
                        seconds(timeout)
                    )
                };
                return Err(self.failure(line, message));
            }
            tokio::time::sleep(RETRY_PAUSE * 4).await;
        };
        let source = finished["artifact"]["path"].as_str();
        let (Some(source), "complete") = (source, finished["state"].as_str().unwrap_or_default())
        else {
            let code = finished["code"].as_str().unwrap_or("DOWNLOAD_FAILED");
            return Err(self.failure(line, format!("The download from {element} failed ({code})")));
        };
        if !self.markdown {
            let fail = |error| self.failure(line, format!("Cannot save `{relative}`: {error}"));
            let mut input = std::fs::File::open(source).map_err(fail)?;
            let mut output = super::workflow::files::open(&self.context().work(), relative, true)
                .map_err(fail)?;
            return std::io::copy(&mut input, &mut output)
                .map(drop)
                .map_err(fail);
        }
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                self.failure(line, format!("Cannot write `{relative}`: {error}"))
            })?;
        }
        std::fs::copy(source, &destination)
            .map(|_| ())
            .map_err(|error| self.failure(line, format!("Cannot write `{relative}`: {error}")))
    }

    /// Why a step could not use `element`, after waiting `timeout`.
    async fn explain(&self, element: &Element, code: &str, timeout: Duration) -> String {
        if let Some(message) = refused(code) {
            return message;
        }
        let waited = seconds(timeout);
        let frame = element.frame.as_deref().unwrap_or_default();
        match code {
            "AMBIGUOUS_LOCATOR" => self.ambiguous(element).await,
            "AMBIGUOUS_FRAME" => format!("The page has more than one frame named '{frame}'"),
            "NO_FRAME" => format!("The page has no frame named '{frame}' after {waited}"),
            "CONDITION_TIMEOUT" | "ELEMENT_NOT_FOUND" | "ACTION_TIMEOUT" | "NOT_DISPATCHED" => {
                let visible = self.browsers.count(element, element.matches()).await;
                let present = self.browsers.count(element, element.any()).await;
                match (visible, present) {
                    (None, _) => {
                        format!("Cannot find {element} after {waited}; the page could not be read")
                    }
                    // Roles leave hidden elements out, so it can still exist.
                    (Some(0), Some(0)) => format!("The page shows no {element} after {waited}"),
                    (Some(0), _) => format!("{element} is on the page but hidden after {waited}"),
                    (Some(count), _) if element.nth().is_some_and(|nth| u64::from(nth) > count) => {
                        format!("The page shows only {count} of {element} after {waited}")
                    }
                    _ => format!(
                        "{element} could not be used within {waited}; it stayed disabled, moving or covered"
                    ),
                }
            }
            code => format!("Cannot use {element} ({code})"),
        }
    }

    async fn ambiguous(&self, element: &Element) -> String {
        let matches = element.matches();
        let count = self
            .browsers
            .count(element, matches.clone())
            .await
            .unwrap_or_default();
        let mut message = format!("{element} matches {count} elements");
        for index in 0..count.min(LISTED_MATCHES) {
            let one = Element::pick(matches.clone(), index as u32);
            let Some(read) = self.browsers.read(element, one, "aria").await else {
                continue;
            };
            let text = read["value"].as_str().unwrap_or_default();
            // Masked before it is cut, which could expose part of a secret.
            let text = if read["truncated"] == true {
                self.goal.mask.apply_cut(text)
            } else {
                self.goal.mask.apply(text)
            };
            let first = text.lines().next().unwrap_or_default();
            let first: String = first.trim_start_matches("- ").chars().take(120).collect();
            message.push_str(&format!("\n  {}. {first}", index + 1));
        }
        if count > LISTED_MATCHES {
            message.push_str(&format!("\n  … and {} more", count - LISTED_MATCHES));
        }
        message
            .push_str("\nSay what holds the one you mean, such as `in row 'NAME'`, or add `nth N`");
        message
    }

    /// Adds what the page or app showed to the failure of a step that used it.
    pub(super) async fn page_evidence(&mut self, failure: &mut Failure) {
        if self.devices.on_device() {
            return self.device_evidence(failure).await;
        }
        if let Some((text, cut)) = self.browsers.text().await {
            let text = if cut {
                self.goal.mask.apply_cut(&text)
            } else {
                text
            };
            failure.screen = Some(self.shown(&text));
        }
        // A picture cannot be masked, so a goal with secrets keeps only the
        // ones its author asked for.
        if self.goal.mask.is_empty()
            && let Ok(png) = self.browsers.screenshot(EVIDENCE_TIMEOUT).await
        {
            self.evidence.screenshots.push(Screenshot {
                name: FAILURE_SCREENSHOT.to_owned(),
                png,
                frame: None,
            });
        }
    }
}

/// What went wrong when the page itself could not be used.
fn refused(code: &str) -> Option<String> {
    Some(match code {
        "NO_PAGE" => {
            "This step needs a page; `open` one first, or switch to it with `on NAME`".to_owned()
        }
        "BACKEND_LOST" | "SESSION_NOT_READY" | "NOT_CONNECTED" => {
            format!("The browser stopped responding ({code})")
        }
        _ => return None,
    })
}

pub(super) fn seconds(duration: Duration) -> String {
    if duration.subsec_millis() == 0 {
        format!("{} s", duration.as_secs())
    } else {
        format!("{} ms", duration.as_millis())
    }
}
