//! One inline, stage-based meter. Never acquire terminal modes or read keys.
use canonic_tui_kit::{
    output::{Role, row_width},
    runtime::{profile, terminal_size},
    theme::{ColorMode, Presentation, Symbols},
};
use std::io::{self, IsTerminal, Write};

#[derive(Clone, Copy)]
pub enum Stage {
    Checking,
    Downloading,
    Verifying,
    Installing,
    Done,
}

pub(crate) struct Progress(Option<Presentation>);

impl Progress {
    pub(crate) fn new(json: bool) -> Self {
        let interactive = !json && io::stderr().is_terminal() && io::stdout().is_terminal();
        Self(interactive.then(profile::detect))
    }

    pub(crate) fn show(&self, product: &str, stage: Stage) {
        let Some(profile) = self.0 else { return };
        let width = terminal_size().map_or(80, |size| size.0);
        let text = line(
            profile,
            product,
            stage,
            usize::from(width.saturating_sub(1)),
        );
        let mut err = io::stderr().lock();
        if profile.colors == ColorMode::NoColor {
            let _ = writeln!(err, "{text}");
        } else {
            let _ = write!(err, "\r\x1b[2K{text}");
            let _ = err.flush();
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if self.0.is_some_and(|p| p.colors != ColorMode::NoColor) {
            let _ = writeln!(io::stderr().lock());
        }
    }
}

fn line(p: Presentation, product: &str, stage: Stage, width: usize) -> String {
    let (steps, label) = match stage {
        Stage::Checking => (0, "Checking"),
        Stage::Downloading => (1, "Downloading"),
        Stage::Verifying => (2, "Verifying"),
        Stage::Installing => (3, "Installing"),
        Stage::Done => (4, "Done"),
    };
    let title = Role::Heading.paint(p, product);
    // Reserve the longest label so the track doesn't jump between stages.
    let room = width.saturating_sub(row_width(&title) + "Downloading".len() + 4);
    if room < 4 {
        return if width > product.len() + label.len() {
            format!("{title} {label}")
        } else {
            label[..width.min(label.len())].to_owned()
        };
    }
    let (fill, track) = match p.symbols {
        Symbols::Ascii => ("#", "-"),
        Symbols::Unicode => ("━", "─"),
    };
    let size = room.min(28) / 4;
    let ink = if steps == 4 {
        Role::Success
    } else {
        Role::Accent
    };
    let done = ink.paint(p, &fill.repeat(steps * size));
    let rest = Role::Muted.paint(p, &track.repeat((4 - steps) * size));
    format!("{title}  {done}{rest}  {}", ink.paint(p, label))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_and_plain_meters_fit_and_have_no_control_sequences() {
        let p = Presentation {
            colors: ColorMode::NoColor,
            symbols: Symbols::Ascii,
            ..Presentation::default()
        };
        for width in 0..80 {
            let meter = line(p, "workbench", Stage::Verifying, width);
            assert!(meter.len() <= width && !meter.contains('\x1b'));
        }
        assert_eq!(
            line(p, "hub", Stage::Verifying, 48),
            "hub  ##############--------------  Verifying"
        );
    }
}
