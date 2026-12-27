//! Phone steps: a goal connects the device it names, starts its app, and finds
//! elements in the app's accessibility tree. Input goes through the Testrun
//! manager, which never repeats input whose outcome is unknown. A goal holds
//! the device until it ends, so two goals never drive one device at once, and
//! it disconnects only a connection it made.

use super::browser::{Screenshot, seconds};
use super::{Runner, Step0, expand};
use crate::goal::element::Element;
use canonic_driver_kit::device::{Action, Refusal, describe, describe_matches, nodes};
pub(super) type Devices = canonic_driver_kit::device::Devices<crate::drivers::Device>;
use crate::goal::page::{Direction, State, mobile_key};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Default bound of one `expect`, and of finding what a step acts on.
const EXPECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Swipes `scroll to` makes before it gives up.
const MAX_SCROLLS: usize = 12;
const NARROW: &str = "Say what holds the one you mean, such as `in row 'NAME'`, or add `nth N`";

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

    fn mobile_failure(
        &self,
        line: usize,
        action: impl std::fmt::Display,
        refusal: Refusal,
    ) -> Box<super::Failure> {
        self.failure(
            line,
            refusal.qualify(format!("Cannot {action}: {}", refusal.message)),
        )
    }

    fn element_failure(
        &self,
        line: usize,
        action: &str,
        element: &Element,
        timeout: Option<Duration>,
        refusal: Refusal,
    ) -> Box<super::Failure> {
        let message = match (refusal.code.as_str(), timeout) {
            ("ELEMENT_NOT_FOUND", Some(timeout)) => mismatch(element, &[], timeout),
            ("AMBIGUOUS_ELEMENT", _) => format!("{element} {}\n{NARROW}", refusal.message),
            _ => return self.mobile_failure(line, format!("{action} {element}"), refusal),
        };
        self.failure(line, refusal.qualify(message))
    }

    pub(super) async fn tap(&mut self, line: usize, element: &Element) -> Step0 {
        let mobile = element.mobile().map_err(|e| self.failure(line, e))?;
        let timeout = self.driver_timeout(EXPECT_TIMEOUT);
        let deadline = Instant::now() + timeout;
        self.devices
            .tap(&mobile, deadline)
            .await
            .map_err(|e| self.element_failure(line, "tap", element, Some(timeout), e))
    }

    pub(super) async fn type_into(&mut self, line: usize, element: &Element, value: &str) -> Step0 {
        let mobile = element.mobile().map_err(|e| self.failure(line, e))?;
        let value = expand(value, &self.vars().await);
        let timeout = self.driver_timeout(EXPECT_TIMEOUT);
        let deadline = Instant::now() + timeout;
        self.devices
            .fill(&mobile, value, deadline)
            .await
            .map_err(|e| self.element_failure(line, "fill", element, Some(timeout), e))
    }

    pub(super) async fn press_keys(&mut self, line: usize, keys: &[String]) -> Step0 {
        let actions = keys
            .iter()
            .map(|key| {
                let (key, modifiers) = mobile_key(key).map_err(|e| self.failure(line, e))?;
                Ok(Action::Key {
                    key,
                    modifiers: modifiers.into_iter().map(str::to_owned).collect(),
                })
            })
            .collect::<Result<Vec<_>, Box<super::Failure>>>()?;
        self.devices
            .sequence(actions)
            .await
            .map_err(|e| self.mobile_failure(line, format!("press `{}`", keys.join(" ")), e))
    }

    pub(super) async fn swipe(&mut self, line: usize, direction: Direction) -> Step0 {
        self.devices
            .swipe(direction)
            .await
            .map_err(|e| self.mobile_failure(line, "swipe", e))
    }

    pub(super) async fn scroll_to(
        &mut self,
        line: usize,
        direction: Direction,
        element: &Element,
    ) -> Step0 {
        let mobile = element.mobile().map_err(|e| self.failure(line, e))?;
        self.devices
            .scroll_to(
                &mobile,
                direction,
                MAX_SCROLLS,
                Instant::now() + self.remaining(),
            )
            .await
            .map_err(|e| self.element_failure(line, "scroll to", element, None, e))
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
            State::Value(value) => State::Value(expand(value, &self.vars().await)),
            other => other.clone(),
        };
        let timeout = self.driver_timeout(within.unwrap_or(EXPECT_TIMEOUT));
        let deadline = Instant::now() + timeout;
        let (matches, met) = self
            .devices
            .expect(&mobile, &wanted, deadline)
            .await
            .map_err(|e| self.mobile_failure(line, format!("verify {element}"), e))?;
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
        self.keep_screenshot(line, name, png, None)
    }

    pub(super) async fn open_link(&mut self, line: usize, url: &str) -> Step0 {
        let url = expand(url, &self.vars().await);
        let opened = self.devices.act(Action::OpenUrl(url.clone())).await;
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
        let timeout = self.driver_timeout(EXPECT_TIMEOUT);
        let mobile = element.mobile().map_err(|e| self.failure(line, e))?;
        self.devices
            .read(&mobile, Instant::now() + timeout)
            .await
            .map_err(|e| self.element_failure(line, "read", element, Some(timeout), e))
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
                frame: None,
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
    format!("{element} {}\n{NARROW}", describe_matches(matches))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goal::element::Kind;
    use crate::goal::syntax::words;
    use canonic_driver_kit::device::{Screen, checked, enabled, find};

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
            complete: true,
            truncated: false,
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
        let element = crate::goal::element::parse(&words(text), Kind::Own).unwrap();
        find(&screen(), &element.mobile().unwrap())
            .unwrap()
            .iter()
            .map(describe)
            .collect()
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
    fn truncated_text_outside_the_requested_row_does_not_block_a_match() {
        let mut view = screen();
        let element = crate::goal::element::parse(&words("button Remove in row 'Jo'"), Kind::Own)
            .unwrap()
            .mobile()
            .unwrap();
        let other = &mut view.root["children"][0]["children"][1];
        other["label"] = json!("Re");
        other["labelTruncated"] = json!(true);
        assert_eq!(find(&view, &element).unwrap().len(), 1);
        let inside = &mut view.root["children"][1]["children"][1];
        inside["label"] = json!("Re");
        inside["labelTruncated"] = json!(true);
        assert_eq!(find(&view, &element).unwrap_err().code, "INCONCLUSIVE");
    }

    #[test]
    fn a_phone_has_no_frames() {
        let element =
            crate::goal::element::parse(&words("button Save in frame Pay"), Kind::Own).unwrap();
        assert!(element.mobile().unwrap_err().contains("no frames"));
    }

    #[test]
    fn reads_switch_states() {
        assert!(checked(&json!({"states":{"checked":true}})));
        assert!(checked(&json!({"value":"1"})));
        assert!(!checked(&json!({"value":"0","states":{}})));
        assert!(!enabled(&json!({"states":{"enabled":false}})));
    }
}
