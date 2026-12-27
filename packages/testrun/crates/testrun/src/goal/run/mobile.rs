//! Phone steps: a goal connects the device it names, starts its app, and finds
//! elements in the app's accessibility tree. Input goes through the Testrun
//! manager, which never repeats input whose outcome is unknown. A goal holds
//! the device until it ends, so two goals never drive one device at once, and
//! it disconnects only a connection it made.

use super::browser::{Screenshot, seconds};
use super::{Runner, Step0, expand};
use crate::goal::element::Element;
use canonic_driver_kit::device::{checked, describe, enabled, find, nodes};
pub(super) type Devices = canonic_driver_kit::device::Devices<crate::drivers::Device>;
use crate::goal::page::{Direction, State, mobile_key};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Default bound of one `expect`, and of finding what a step acts on.
const EXPECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Swipes `scroll to` makes before it gives up.
const MAX_SCROLLS: usize = 12;
/// Matches an ambiguous name lists.
const LISTED_MATCHES: usize = 5;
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
        let timeout = self.driver_timeout(EXPECT_TIMEOUT);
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
        let timeout = self.driver_timeout(within.unwrap_or(EXPECT_TIMEOUT));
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
        self.keep_screenshot(line, name, png, None)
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
        let timeout = self.driver_timeout(EXPECT_TIMEOUT);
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
    use canonic_driver_kit::device::{Screen, restart_action};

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
        let element = crate::goal::element::parse(&words(text), Kind::Own).unwrap();
        find(&screen(), &element.mobile().unwrap())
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
}
