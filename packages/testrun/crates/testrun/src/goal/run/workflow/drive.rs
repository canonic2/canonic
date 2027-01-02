//! Bind structured driver requests to suite sessions and evidence.
use super::super::{Failure, Kind, Launch, Runner, Showing, WaitFor};
use crate::goal::page::{self, Opened, PageStep};
use canonic_driver_kit::element::Selector;
use canonic_workflow_kit::runner::drivers::{Command, Surface, Terminal, sample, supports};
use canonic_workflow_kit::{Driver, DriverArguments};
use serde_json::{Value, json};
use std::time::Duration;

fn terminal_command(operation: &str, args: Value) -> Result<Terminal, String> {
    canonic_workflow_kit::runner::drivers::terminal_command(operation, args, page::screenshot_name)
}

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
        Driver::Browser => decode(Surface::Browser, operation, args).map(drop),
        Driver::Device => decode(Surface::Device, operation, args).map(drop),
    }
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

fn decode(surface: Surface, operation: &str, args: Value) -> Result<PageStep, String> {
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
        Command::Close {} => PageStep::Close,
        Command::Press { keys } if !keys.is_empty() => PageStep::Press(keys),
        Command::Click { element: s } => PageStep::Click(element(s)?),
        Command::Read { element: s } => PageStep::Read(element(s)?),
        Command::Url {} => PageStep::Url,
        Command::Open { url, engine, name } if !url.trim().is_empty() => {
            let engine = super::engine(engine).map_err(|_| "Unknown browser engine")?;
            page::open(Opened::Browser { engine, url }, name.as_deref())?
        }
        Command::SignIn {
            login,
            engine,
            name,
        } => PageStep::SignIn {
            login,
            engine: super::engine(engine).map_err(|_| "Unknown browser engine")?,
            name: page::browser_name(name.as_deref())?.to_owned(),
        },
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
        },
        Command::ExpectUrl { url } => PageStep::ExpectUrl { url },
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
            PageStep::Popup { name }
        }
        Command::Dialog {
            accept,
            contains,
            prompt,
        } => PageStep::Dialog {
            accept,
            message: contains,
            prompt,
        },
        Command::Upload { element: s, paths }
            if !paths.is_empty()
                && paths
                    .iter()
                    .all(|path| crate::goal::safe_relative_path(path)) =>
        {
            PageStep::Upload {
                element: element(s)?,
                paths,
            }
        }
        Command::Download { element: s, path } if crate::goal::safe_relative_path(&path) => {
            PageStep::Download {
                element: element(s)?,
                path,
            }
        }
        _ => return Err("Invalid URL, screenshot name, keys or transfer path".into()),
    };
    Ok(step)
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
        let command = decode(surface, operation, args).map_err(|e| self.failure(line, e))?;
        if !matches!(
            command,
            PageStep::Open { .. } | PageStep::SignIn { .. } | PageStep::On(_)
        ) {
            self.active(surface)?;
        }
        let result = self.page_step(line, &command).await?;
        if matches!(command, PageStep::On(_)) {
            self.active(surface)?;
        }
        Ok(result)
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
                self.wait_for(line, session, WaitFor::Text(text), timeout)
                    .await?;
                return Ok(Value::Null);
            }
            Terminal::WaitExit { code } => {
                self.wait_for(line, session, WaitFor::Exit(Some(code)), timeout)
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
    fn browser_and_device_accept_structured_fills() {
        for surface in [Surface::Device, Surface::Browser] {
            let action = decode(
                surface,
                "fill",
                json!({"element":{"role":"field","name":"Email"},"value":"Ada"}),
            )
            .unwrap();
            let PageStep::Fill { element, value } = action else {
                panic!()
            };
            assert_eq!(value, "Ada");
            assert!(element.to_string().contains("Email"));
        }
    }

    #[test]
    fn a_sign_in_opens_the_default_page_unless_it_names_another() {
        let sign_in = |args| decode(Surface::Browser, "sign_in", args);
        let Ok(PageStep::SignIn { login, name, .. }) = sign_in(json!({"login":"bank"})) else {
            panic!()
        };
        assert_eq!((login.as_str(), name.as_str()), ("bank", "browser"));
        for refused in [
            json!({"login":"bank","engine":"unknown"}),
            json!({"login":"bank","name":"my page"}),
        ] {
            assert!(sign_in(refused).is_err());
        }
    }

    #[test]
    fn terminal_screenshot_uses_the_goal_naming_policy() {
        assert!(terminal_command("screenshot", json!({"name":"picked"})).is_ok());
        assert!(terminal_command("screenshot", json!({"name":"../outside"})).is_err());
    }
}
