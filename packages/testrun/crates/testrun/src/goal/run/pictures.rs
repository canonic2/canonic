//! Evidence for both Markdown and workflow program steps.
use super::{Kind, Runner, Step0};
use crate::program::{Driver, capture};

impl Runner<'_> {
    pub(super) async fn program_picture(&mut self, line: usize, name: &str, kind: Kind) -> Step0 {
        if !self.goal.mask.is_empty() || !self.project.config.redact.is_empty() {
            return Err(self.failure(
                line,
                "Cannot save program screenshots for a goal with secrets or custom redactions",
            ));
        }
        let frame = match kind {
            Kind::Terminal => {
                let session = self.session(line, Kind::Terminal)?;
                let Driver::Terminal(terminal) = &session.driver else {
                    unreachable!()
                };
                terminal.frame()
            }
            Kind::Command => {
                let (_, outcome) = self
                    .last_run
                    .as_ref()
                    .ok_or_else(|| self.failure(line, "Run a command before capturing output"))?;
                capture::synthetic(
                    &outcome.stdout,
                    &outcome.stderr,
                    &outcome.pipe_overflow,
                    self.project.config.terminal,
                )
            }
            Kind::Mcp => unreachable!("protocol sessions have no screen"),
        }
        .map_err(|e| self.failure(line, e.message))?;
        let plain = frame.plain_text();
        if crate::snapshot::Redaction::host_home().apply_paths(&plain) != plain {
            return Err(self.failure(
                line,
                "Cannot save a program screenshot containing a host home directory",
            ));
        }
        let picture = frame
            .picture()
            .await
            .map_err(|e| self.failure(line, e.message))?;
        let bytes = self
            .evidence
            .screenshots
            .iter()
            .filter_map(|shot| shot.frame.as_ref())
            .map(Vec::len)
            .sum::<usize>();
        if bytes + picture.frame.len() > 32 * 1024 * 1024 {
            return Err(self.failure(line, "Terminal frames exceed 32 MiB for this goal"));
        }
        self.keep_screenshot(line, name, picture.png, Some(picture.frame))
    }
}
