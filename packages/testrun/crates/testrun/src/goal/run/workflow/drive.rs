//! Bind structured driver requests to suite sessions and evidence.
use super::super::{Failure, Kind, Launch, Runner, Showing, WaitFor};
use crate::goal::page::PageStep;
use canonic_workflow_kit::runner::drivers::{Surface, Terminal, page, sample, supports};
use canonic_workflow_kit::{Driver, DriverArguments};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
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
    if driver == Driver::Desktop {
        return Err("Desktop requires a host-approved desktop session".into());
    }
    if !supports(driver, operation) {
        return Err(format!("Unsupported {driver:?} operation `{operation}`"));
    }
    let Some(args) = arguments.sample(sample) else {
        return Ok(());
    };
    match driver {
        Driver::Terminal => terminal_command(operation, args).map(drop),
        Driver::Browser => decode(Surface::Browser, operation, args).map(drop),
        Driver::Desktop => Err("Desktop is unavailable".into()),
        Driver::Device => decode(Surface::Device, operation, args).map(drop),
    }
}

fn decode(surface: Surface, operation: &str, args: Value) -> Result<PageStep, String> {
    page::decode(surface, operation, args, |engine| {
        super::engine(engine).ok()
    })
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
            Driver::Desktop => return Err(self.failure(line, "Desktop is unavailable")),
            Driver::Device => Surface::Device,
        };
        self.showing = Showing::Page;
        let command = decode(surface, operation, args).map_err(|e| self.failure(line, e))?;
        if !matches!(command, PageStep::Open { .. } | PageStep::On(_)) {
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
            other => other.input().ok_or_else(invalid)?,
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
    fn terminal_screenshot_uses_the_goal_naming_policy() {
        assert!(terminal_command("screenshot", json!({"name":"picked"})).is_ok());
        assert!(terminal_command("screenshot", json!({"name":"../outside"})).is_err());
    }
}
