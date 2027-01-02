//! Browser steps: a goal starts its own headless browsers, each with a new
//! profile in the run root, and closes them when it ends. They never touch a
//! browser the Testrun manager or a person has open.

mod sign_in;

use super::{Failure, Runner, Step0};
use crate::browser::contract::Engine;
use crate::browser::page::{Action, Condition, Load, Navigation, Read as PageRead};
use crate::browser::transfer::{Clearance, Provenance, Registration};
pub(super) type Browsers = super::browser_session::Browsers<crate::drivers::Browser>;
use crate::goal::page::{FAILURE_SCREENSHOT, Opened, PageStep, State, browser_key};
use base64::Engine as _;
use canonic_driver_kit::element::Element;
use serde_json::json;
use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Bound of one click, fill or key press.
const ACTION_TIMEOUT: Duration = Duration::from_secs(10);
/// Bound of one read that explains a failure.
const EVIDENCE_TIMEOUT: Duration = Duration::from_secs(5);
/// Matches an ambiguous name lists.
const LISTED_MATCHES: u64 = 5;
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

impl Runner<'_> {
    fn browser_timeout(&self) -> Duration {
        self.driver_timeout().min(Duration::from_millis(
            crate::browser::contract::MAX_TIMEOUT_MS,
        ))
    }

    pub(super) async fn page_step(
        &mut self,
        line: usize,
        step: &PageStep,
    ) -> Result<serde_json::Value, Box<Failure>> {
        let device = self.devices.on_device();
        match step {
            PageStep::Close => self.close_page(line).await,
            PageStep::Press(keys) => self.press_on(line, keys).await,
            PageStep::Click(element) => self.click_on(line, element).await,
            PageStep::Read(element) => {
                let value = if device {
                    self.device_value(line, element).await?
                } else {
                    self.page_value(line, element).await?
                };
                return Ok(serde_json::Value::String(value));
            }
            PageStep::Url => {
                return self
                    .browsers
                    .url()
                    .await
                    .map(serde_json::Value::String)
                    .ok_or_else(|| self.failure(line, "Cannot read the page URL"));
            }
            PageStep::Goto(url) if device => self.open_link(line, url).await,
            PageStep::Fill { element, value } if device => {
                self.type_into(line, element, value).await
            }
            PageStep::Expect { element, state } if device => {
                self.device_expect(line, element, state).await
            }
            PageStep::Screenshot(name) if device => self.device_screenshot(line, name).await,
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
            PageStep::SignIn {
                login,
                engine,
                name,
            } => self.sign_in(line, login, *engine, name).await,
            PageStep::On(name) => self.select(line, name),
            PageStep::Goto(url) => {
                self.navigate(
                    line,
                    Navigation::Goto {
                        url: url.clone(),
                        wait_until: Load::Load,
                    },
                )
                .await
            }
            PageStep::Reload => {
                self.navigate(
                    line,
                    Navigation::Reload {
                        wait_until: Load::Load,
                    },
                )
                .await
            }
            PageStep::Fill { element, value } => {
                let value = value.clone();
                self.act_on(line, element, Action::Fill { value }).await
            }
            PageStep::Expect { element, state } => self.expect(line, element, state).await,
            PageStep::ExpectUrl { url } => self.expect_url(line, url).await,
            PageStep::Screenshot(name) => self.screenshot(line, name).await,
            PageStep::Popup { name } => self.popup(line, name).await,
            PageStep::Dialog {
                message,
                accept,
                prompt,
            } => {
                self.dialog(line, message.as_deref(), *accept, prompt.as_deref())
                    .await
            }
            PageStep::Upload { element, paths } => self.upload(line, element, paths).await,
            PageStep::Download { element, path } => self.download(line, element, path).await,
            PageStep::Relaunch => self.relaunch(line).await,
            PageStep::Swipe(direction) => self.swipe(line, *direction).await,
            PageStep::ScrollTo { direction, element } => {
                self.scroll_to(line, *direction, element).await
            }
        }?;
        Ok(serde_json::Value::Null)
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

    /// Makes room for a new browser called `name`, and returns the folder for
    /// its profile. Until it starts, no page or app belongs to the step.
    async fn claim_page(&mut self, line: usize, name: &str) -> Result<PathBuf, Box<Failure>> {
        self.free_name(line, name).await?;
        self.browsers.select_program();
        self.devices.deselect();
        Ok(self.context().root_path.clone())
    }

    async fn open(&mut self, line: usize, engine: Engine, url: &str, name: &str) -> Step0 {
        self.evidence.programs.push(json!({
            "line":line,"kind":"browser","engine":engine,"url":self.shown(url),
        }));
        let directory = self.claim_page(line, name).await?;
        self.browsers
            .open(name, engine, &directory, self.driver_timeout())
            .await
            .map_err(|message| {
                self.failure(line, format!("Cannot start {}: {message}", engine.name()))
            })?;
        self.navigate(
            line,
            Navigation::Goto {
                url: url.to_owned(),
                wait_until: Load::Load,
            },
        )
        .await
    }

    fn select(&mut self, line: usize, name: &str) -> Step0 {
        if self.browsers.select(name) {
            self.devices.deselect();
        } else if self.devices.select(name) {
            self.browsers.select_program();
        } else {
            return Err(self.failure(line, format!("`{name}` is not open")));
        }
        Ok(())
    }

    /// Closes the page or app steps act on.
    async fn close_page(&mut self, line: usize) -> Step0 {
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

    async fn navigate(&mut self, line: usize, navigation: Navigation) -> Step0 {
        let timeout = self.browser_timeout();
        let url = match &navigation {
            Navigation::Goto { url, .. } => url.clone(),
            _ => "the page".to_owned(),
        };
        self.browsers
            .navigate(navigation, timeout)
            .await
            .map_err(|refusal| {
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

    async fn act_on(&mut self, line: usize, element: &Element, action: Action) -> Step0 {
        let timeout = self.browser_timeout();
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
    async fn click_on(&mut self, line: usize, element: &Element) -> Step0 {
        if self.devices.on_device() {
            return self.tap(line, element).await;
        }
        self.act_on(line, element, Action::Click {}).await
    }

    /// Presses keys on the current page or device.
    async fn press_on(&mut self, line: usize, keys: &[String]) -> Step0 {
        if self.devices.on_device() {
            return self.press_keys(line, keys).await;
        }
        for key in keys {
            let spelled = browser_key(key).map_err(|message| self.failure(line, message))?;
            let deadline = Instant::now() + self.browser_timeout();
            if let Err(refusal) = self.browsers.press(&spelled, deadline).await {
                let message = refused(&refusal.code)
                    .unwrap_or_else(|| format!("Cannot press `{key}` ({})", refusal.code));
                return Err(self.failure(line, refusal.qualify(message)));
            }
        }
        Ok(())
    }

    async fn expect(&mut self, line: usize, element: &Element, state: &State) -> Step0 {
        let condition = state.clone();
        let timeout = self.browser_timeout();
        let deadline = Instant::now() + timeout;
        let Err(refusal) = self.browsers.expect(element, condition, deadline).await else {
            return Ok(());
        };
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
            .read(element, element.locator(), PageRead::State)
            .await
            .unwrap_or_default();
        match state.text.as_deref() {
            Some(value) if state.truncated => {
                format!("has the value `{}…`", self.goal.mask.apply_cut(value))
            }
            Some(value) => format!("has the value `{value}`"),
            None => "does not have that value".to_owned(),
        }
    }

    async fn expect_url(&mut self, line: usize, url: &str) -> Step0 {
        let parsed = url::Url::parse(url)
            .map_err(|_| self.failure(line, format!("`{url}` is not a full URL")))?;
        let wanted = String::from(parsed);
        let condition = Condition::Url {
            value: wanted.clone(),
        };
        let timeout = self.browser_timeout();
        let met = self.browsers.wait_page(condition, timeout).await;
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
        let timeout = self.browser_timeout();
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

    /// A field's value, or else an element's text, for `read`.
    async fn page_value(&mut self, line: usize, element: &Element) -> Result<String, Box<Failure>> {
        let timeout = self.browser_timeout();
        match self.browsers.value(element, Instant::now() + timeout).await {
            Ok(value) => Ok(value),
            Err(refusal) => {
                let message = match refusal.code.as_str() {
                    "VALUE_TRUNCATED" => format!("{element} holds too much text to save"),
                    "READ_FAILED" => format!("Cannot read {element}"),
                    code => self.explain(element, code, timeout).await,
                };
                Err(self.failure(line, message))
            }
        }
    }

    /// Follows the page the current page opened.
    async fn popup(&mut self, line: usize, name: &str) -> Step0 {
        let timeout = self.browser_timeout();
        let opened=self.browsers.popup(Instant::now()+timeout).await.map_err(|refusal|{
            let message=match refusal.code.as_str() {
                "NO_POPUP"=>format!("The page opened no new page within {}",seconds(timeout)),
                "AMBIGUOUS_POPUP"=>"The page opened multiple new pages. Follow each with `popup` right after the step that opens it".to_owned(),
                code=>refused(code).unwrap_or_else(||format!("Cannot list the browser's pages ({code})")),
            };
            self.failure(line,message)
        })?;
        self.free_name(line, name).await?;
        self.browsers
            .attach(name, opened)
            .map_err(|error| self.failure(line, error))
    }

    /// Answers the current page's JavaScript dialog.
    async fn dialog(
        &mut self,
        line: usize,
        message: Option<&str>,
        accept: bool,
        prompt: Option<&str>,
    ) -> Step0 {
        let fits = |text: &str| {
            message.is_none_or(|part| text.to_lowercase().contains(&part.to_lowercase()))
        };
        let timeout = self.browser_timeout();
        let deadline = Instant::now() + timeout;
        let dialog = self.browsers.dialog(deadline).await.map_err(|refusal| {
            let message = match refusal.code.as_str() {
                "NO_DIALOG" => format!("The page showed no dialog within {}", seconds(timeout)),
                code => refused(code)
                    .unwrap_or_else(|| format!("Cannot read the page's dialogs ({code})")),
            };
            self.failure(line, message)
        })?;
        let shown = &dialog.message;
        if !fits(shown) {
            // Left open, so the page waits for its answer as it would for a person.
            return Err(self.failure(
                line,
                format!("The page's dialog says `{}`", self.shown(shown)),
            ));
        }
        let prompt = prompt.map(str::to_owned);
        let answered = self
            .browsers
            .answer(dialog, accept, prompt, self.browser_timeout())
            .await;
        answered.map_err(|refusal| {
            let message = refused(&refusal.code)
                .unwrap_or_else(|| format!("Cannot answer the dialog ({})", refusal.code));
            self.failure(line, refusal.qualify(message))
        })
    }

    /// Attaches files from the working directory to a file input.
    async fn upload(&mut self, line: usize, element: &Element, paths: &[String]) -> Step0 {
        let mut fixtures = Vec::new();
        for relative in paths {
            let path = std::path::Path::new(relative);
            let file = super::workflow::files::open(&self.context().work(), relative, false)
                .map_err(|error| {
                    self.failure(line, format!("Cannot open `{relative}`: {error}"))
                })?;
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
            let registration = Registration {
                mime_type: mime_type(&name).to_owned(),
                name,
                data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                provenance: Provenance::SeedAsset,
                cleared: Clearance {
                    by: "testrun goal".to_owned(),
                    method: format!("file {relative} in the goal's working directory"),
                },
            };
            let registered = self
                .browsers
                .register(registration, self.browser_timeout())
                .await
                .map_err(|refusal| {
                    self.failure(
                        line,
                        refused(&refusal.code).unwrap_or_else(|| {
                            format!("Cannot attach `{relative}` ({})", refusal.code)
                        }),
                    )
                })?;
            fixtures.push(registered);
        }
        let timeout = self.browser_timeout();
        let deadline = Instant::now() + timeout;
        let uploaded = self.browsers.upload(element, fixtures, deadline).await;
        let Err(refusal) = uploaded else {
            return Ok(());
        };
        let message = self.explain(element, &refusal.code, timeout).await;
        Err(self.failure(line, refusal.qualify(message)))
    }

    /// Clicks an element and keeps the file it downloads.
    async fn download(&mut self, line: usize, element: &Element, relative: &str) -> Step0 {
        let timeout = self.browser_timeout();
        let budget = timeout;
        let source = match self
            .browsers
            .download(element, Instant::now() + budget)
            .await
        {
            Ok(path) => path,
            Err(refusal) => {
                let message = match refusal.code.as_str() {
                    "NO_DOWNLOAD" => format!(
                        "Clicking {element} started no download within {}",
                        seconds(timeout)
                    ),
                    "DOWNLOAD_TIMEOUT" => format!(
                        "The download from {element} did not finish within {}",
                        seconds(timeout)
                    ),
                    "AMBIGUOUS_DOWNLOAD" => format!(
                        "Clicking {element} started several downloads. Choose a control that downloads a single file."
                    ),
                    code if refusal.uncertain || code.contains("DOWNLOAD") => {
                        format!("The download from {element} failed ({code})")
                    }
                    code => {
                        self.explain(element, code, timeout.min(ACTION_TIMEOUT))
                            .await
                    }
                };
                return Err(self.failure(line, refusal.qualify(message)));
            }
        };
        let fail = |error| self.failure(line, format!("Cannot save `{relative}`: {error}"));
        let mut input = std::fs::File::open(source).map_err(fail)?;
        let mut output =
            super::workflow::files::open(&self.context().work(), relative, true).map_err(fail)?;
        std::io::copy(&mut input, &mut output)
            .map(drop)
            .map_err(fail)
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
            let Some(read) = self.browsers.read(element, one, PageRead::Aria).await else {
                continue;
            };
            let text = read.text.as_deref().unwrap_or_default();
            // Masked before it is cut, which could expose part of a secret.
            let text = if read.truncated {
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
        message.push('\n');
        message.push_str(crate::goal::page::NARROW);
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
            "Use `browser: open` or select an existing page with `browser: on` and `with.name`"
                .to_owned()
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
