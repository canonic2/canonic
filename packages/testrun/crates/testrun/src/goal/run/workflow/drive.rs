//! Adapt structured driver requests to the same sessions and evidence as Markdown.
use super::super::{Failure, Kind, Launch, Runner, Showing, WaitCondition};
use crate::goal::page::{self, Address, Message, Opened, PageStep};
use canonic_driver_kit::command::{Command, Selector, Surface};
use canonic_driver_kit::element::Element;
use canonic_workflow_kit::{Driver, DriverArguments};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

/// Validate known fields before any fixture or command runs. Values from
/// earlier steps still receive full validation at dispatch.
pub(in crate::goal) fn check_driver(
    driver: Driver,
    operation: &str,
    arguments: &DriverArguments,
) -> Result<(), String> {
    if !supports(driver, operation) {
        return Err(format!("Unsupported {driver:?} operation `{operation}`"));
    }
    let Some(args) = arguments.sample(sample) else {
        return Ok(());
    };
    match driver {
        Driver::Terminal => terminal_command(operation, args).map(drop),
        Driver::Browser => decode(Surface::Browser, operation, args, Duration::ZERO).map(drop),
        Driver::Device => decode(Surface::Device, operation, args, Duration::ZERO).map(drop),
    }
}

// These stand-ins make partial objects decodable. Never dispatch this data.
fn sample(key: &str, item: bool) -> Value {
    if item {
        return if key == "within" {
            json!({"role":"row"})
        } else {
            json!("x")
        };
    }
    match key {
        "argv" | "keys" | "paths" => json!(["x"]),
        "cols" | "rows" => json!(24),
        "nth" => json!(1),
        "code" => json!(0),
        "target" => json!("simulator:sample"),
        "engine" => json!("chrome"),
        "element" => json!({"role":"button"}),
        "role" => json!("button"),
        "direction" => json!("down"),
        "state" => json!("visible"),
        "within" => json!([]),
        "frame" => Value::Null,
        "accept" | "output" => json!(true),
        _ => json!("x"),
    }
}

fn supports(driver: Driver, operation: &str) -> bool {
    match driver {
        Driver::Browser => Surface::Browser.supports(operation),
        Driver::Device => Surface::Device.supports(operation),
        Driver::Terminal => TERMINAL_OPERATIONS.contains(&operation),
    }
}

const TERMINAL_OPERATIONS: &[&str] = &[
    "open",
    "type",
    "paste",
    "press",
    "click",
    "resize",
    "expect",
    "wait_exit",
    "screenshot",
    "read",
    "close",
];

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Terminal {
    Open {
        argv: Vec<String>,
        cols: Option<u16>,
        rows: Option<u16>,
    },
    Type {
        text: String,
    },
    Paste {
        text: String,
    },
    Press {
        keys: Vec<String>,
    },
    Click {
        text: String,
        nth: Option<u32>,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    Expect {
        text: String,
    },
    WaitExit {
        code: i32,
    },
    Screenshot {
        name: String,
        #[serde(default)]
        output: bool,
    },
    Read {},
    Close {},
}

fn terminal_command(operation: &str, args: Value) -> Result<Terminal, String> {
    let invalid = || "Invalid terminal operation or arguments".to_owned();
    let command: Terminal =
        serde_json::from_value(json!({(operation):args})).map_err(|_| invalid())?;
    let valid = match &command {
        Terminal::Open { argv, cols, rows } => {
            matches!(
                (cols, rows),
                (None, None) | (Some(2..=1000), Some(2..=1000))
            ) && argv.first().is_some_and(|s| !s.is_empty())
                && !argv.iter().any(|arg| arg.contains('\0'))
        }
        Terminal::Resize { cols, rows } => (2..=1000).contains(cols) && (2..=1000).contains(rows),
        Terminal::Click { text, nth } => !text.is_empty() && *nth != Some(0),
        Terminal::Expect { text } => !text.is_empty(),
        Terminal::Press { keys } => !keys.is_empty(),
        Terminal::Screenshot { name, .. } => page::screenshot_name(name),
        _ => true,
    };
    valid.then_some(command).ok_or_else(invalid)
}

enum PageAction {
    Step(PageStep),
    Close,
    Press(Vec<String>),
    Click(Element),
    Read(Element),
    Url,
}

fn launch(
    target: String,
    app: String,
    install: Option<String>,
    name: Option<String>,
) -> Result<PageStep, String> {
    if !page::DEVICE_PREFIXES.iter().any(|p| target.starts_with(p)) || app.is_empty() {
        return Err("Give a mobile target ID and an app identifier".into());
    }
    page::open(
        Opened::Device {
            target,
            app,
            install,
        },
        name.as_deref(),
    )
}

fn decode(
    surface: Surface,
    operation: &str,
    args: Value,
    timeout: Duration,
) -> Result<PageAction, String> {
    let element = |s: Selector| {
        let element = s.element()?;
        if surface == Surface::Device {
            element.mobile()?;
        }
        Ok::<_, String>(element)
    };
    let step = match surface.decode(operation, args)? {
        Command::On { name } => {
            page::page_name(&name)?;
            PageStep::On(name)
        }
        Command::Close {} => return Ok(PageAction::Close),
        Command::Press { keys } if !keys.is_empty() => return Ok(PageAction::Press(keys)),
        Command::Click { element: s } => return Ok(PageAction::Click(element(s)?)),
        Command::Read { element: s } => return Ok(PageAction::Read(element(s)?)),
        Command::Url {} => return Ok(PageAction::Url),
        Command::Open { url, engine, name } if !url.trim().is_empty() => {
            let engine = super::engine(engine).map_err(|_| "Unknown browser engine")?;
            page::open(Opened::Browser { engine, url }, name.as_deref())?
        }
        Command::Launch {
            target,
            app,
            install,
            name,
        } => launch(target, app, install, name)?,
        Command::Fill { element: s, value } => PageStep::Fill {
            element: element(s)?,
            value,
        },
        Command::Expect { element: s, state } => PageStep::Expect {
            element: element(s)?,
            state,
            within: Some(timeout),
        },
        Command::ExpectUrl { url } => PageStep::ExpectUrl {
            url: Address::Exact(url),
            within: Some(timeout),
        },
        Command::Screenshot { name } if page::screenshot_name(&name) => PageStep::Screenshot(name),
        Command::Goto { url } => PageStep::Goto(url),
        Command::Reload {} => PageStep::Reload,
        Command::Relaunch {} => PageStep::Relaunch,
        Command::Swipe { direction } => PageStep::Swipe(direction),
        Command::ScrollTo {
            direction,
            element: s,
        } => PageStep::ScrollTo {
            direction,
            element: element(s)?,
        },
        Command::Popup { name } => {
            page::page_name(&name)?;
            PageStep::Popup {
                name,
                within: Some(timeout),
            }
        }
        Command::Dialog {
            accept,
            contains,
            prompt,
        } => PageStep::Dialog {
            accept,
            message: contains.map(Message::Contains),
            prompt,
            within: Some(timeout),
        },
        Command::Upload { element: s, paths }
            if !paths.is_empty()
                && paths
                    .iter()
                    .all(|path| crate::goal::syntax::safe_relative_path(path)) =>
        {
            PageStep::Upload {
                element: element(s)?,
                paths,
            }
        }
        Command::Download { element: s, path }
            if crate::goal::syntax::safe_relative_path(&path) =>
        {
            PageStep::Download {
                element: element(s)?,
                path,
            }
        }
        _ => return Err("Invalid URL, screenshot name, keys or transfer path".into()),
    };
    Ok(PageAction::Step(step))
}

impl Runner<'_> {
    pub(super) async fn drive(
        &mut self,
        driver: Driver,
        operation: &str,
        args: Value,
        timeout: Duration,
    ) -> Result<Value, Box<Failure>> {
        let line = self.line;
        let surface = match driver {
            Driver::Terminal => return self.terminal_action(operation, args, timeout).await,
            Driver::Browser => Surface::Browser,
            Driver::Device => Surface::Device,
        };
        self.showing = Showing::Page;
        let command =
            decode(surface, operation, args, timeout).map_err(|e| self.failure(line, e))?;
        if !matches!(
            command,
            PageAction::Step(PageStep::Open { .. } | PageStep::On(_))
        ) {
            self.active(surface)?;
        }
        match command {
            PageAction::Step(step) => {
                self.page_step(line, &step).await?;
                if matches!(step, PageStep::On(_)) {
                    self.active(surface)?;
                }
            }
            PageAction::Close => self.close_page(line).await?,
            PageAction::Press(keys) => self.press_on(line, &keys).await?,
            PageAction::Click(selector) => self.click_on(line, &selector).await?,
            PageAction::Read(selector) => {
                let value = match surface {
                    Surface::Device => self.device_value(line, &selector).await?,
                    Surface::Browser => self.page_value(line, &selector).await?,
                };
                return Ok(Value::String(value));
            }
            PageAction::Url => {
                return self
                    .browsers
                    .url()
                    .await
                    .map(Value::String)
                    .ok_or_else(|| self.failure(line, "Cannot read the page URL"));
            }
        }
        Ok(Value::Null)
    }

    fn active(&self, surface: Surface) -> Result<(), Box<Failure>> {
        if match surface {
            Surface::Browser => self.browsers.on_page(),
            Surface::Device => self.devices.on_device(),
        } {
            Ok(())
        } else {
            Err(self.failure(self.line, format!("Open or select a {surface:?} first")))
        }
    }

    async fn terminal_action(
        &mut self,
        operation: &str,
        args: Value,
        timeout: Duration,
    ) -> Result<Value, Box<Failure>> {
        let line = self.line;
        let command =
            terminal_command(operation, args).map_err(|message| self.failure(line, message))?;
        if let Terminal::Open { argv, cols, rows } = command {
            let size = cols.zip(rows);
            self.start(
                line,
                Kind::Terminal,
                Launch {
                    argv,
                    size,
                    ..Launch::default()
                },
            )
            .await?;
            return Ok(Value::Null);
        }
        if let Terminal::Screenshot { name, output } = command {
            let kind = if output {
                Kind::Command
            } else {
                Kind::Terminal
            };
            self.program_picture(line, &name, kind).await?;
            return Ok(Value::Null);
        }
        self.showing = Showing::Terminal;
        let invalid = || self.failure(line, "Invalid terminal operation or arguments");
        let program = self
            .program(Kind::Terminal)
            .cloned()
            .ok_or_else(|| self.failure(line, "Open a terminal first"))?;
        let session = &program.session;
        let action = match command {
            Terminal::Read {} => {
                return session.screen_text().map(Value::String).ok_or_else(invalid);
            }
            Terminal::Expect { text } => {
                self.wait_for(line, session, &WaitCondition::Text(text), Some(timeout))
                    .await?;
                return Ok(Value::Null);
            }
            Terminal::WaitExit { code } => {
                self.wait_for(
                    line,
                    session,
                    &WaitCondition::Exit(Some(code)),
                    Some(timeout),
                )
                .await?;
                return Ok(Value::Null);
            }
            Terminal::Close {} => {
                self.end_session(&program).await;
                return Ok(Value::Null);
            }
            Terminal::Type { text } | Terminal::Paste { text } => {
                json!({"action":operation,"text":text})
            }
            Terminal::Press { keys } => json!({"action":"press","keys":keys}),
            Terminal::Click { text, nth } => {
                json!({"action":"click","text":text,"nth":nth})
            }
            Terminal::Resize { cols, rows } => json!({"action":"resize","cols":cols,"rows":rows}),
            Terminal::Open { .. } | Terminal::Screenshot { .. } => {
                unreachable!("handled before dispatch")
            }
        };
        self.act(line, Kind::Terminal, action).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_and_markdown_fills_choose_the_same_element_and_action() {
        let markdown = page::parse("fill", &crate::goal::syntax::words("Email Ada"))
            .unwrap()
            .unwrap();
        for surface in [Surface::Device, Surface::Browser] {
            let action = decode(
                surface,
                "fill",
                json!({"element":{"role":"field","name":"Email"},"value":"Ada"}),
                Duration::from_secs(1),
            )
            .unwrap();
            let PageAction::Step(step) = action else {
                panic!()
            };
            assert_eq!(step, markdown);
        }
    }

    #[test]
    fn terminal_preflight_matches_the_wire_operations() {
        for &op in TERMINAL_OPERATIONS {
            let args = match op {
                "open" => json!({"argv":["acme"]}),
                "type" | "paste" | "click" | "expect" => json!({"text":"tea"}),
                "press" => json!({"keys":["Enter"]}),
                "resize" => json!({"cols":80,"rows":24}),
                "wait_exit" => json!({"code":0}),
                "screenshot" => json!({"name":"picked"}),
                _ => json!({}),
            };
            assert!(terminal_command(op, args).is_ok(), "{op}");
        }
        assert!(!supports(Driver::Terminal, "reload"));
    }
}
