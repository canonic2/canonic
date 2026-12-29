//! Command-based controller for applications with ordinary readiness checks.
use super::{Context, Controller, Failure, Launch, Observation, Probe, Result};
use std::{ffi::OsString, path::PathBuf, process::Command};

/// Graphical presentation is selected explicitly for each application.
/// Hidden and headless require the program's own supported command-line flags.
#[derive(Default, Debug, Clone)]
pub enum Presentation {
    Interactive,
    #[default]
    Background,
    Headless(Vec<OsString>),
    Hidden(Vec<OsString>),
    /// Route an X11 client to a separately provisioned local display.
    IsolatedDisplay(u16),
}

impl Presentation {
    /// Configure a command without changing the host's environment.
    /// # Errors
    /// Missing application flags or an unsupported isolated display.
    pub fn apply(&self, command: &mut Command) -> Result<()> {
        match self {
            Self::Interactive | Self::Background => {}
            Self::Headless(flags) | Self::Hidden(flags) => {
                if flags.is_empty() {
                    return Err(Failure::Invalid);
                }
                command.args(flags);
            }
            Self::IsolatedDisplay(display) => {
                if !cfg!(unix) {
                    return Err(Failure::Invalid);
                }
                command
                    .env_remove("WAYLAND_DISPLAY")
                    .env("DISPLAY", format!(":{display}"));
            }
        }
        Ok(())
    }
}

/// Use a custom Controller for protocol verification or application-specific setup.
#[derive(Clone, Debug)]
pub struct Program {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    /// Explicit environment. Windows adds `SystemRoot` for socket support
    /// unless already supplied.
    pub environment: Vec<(OsString, OsString)>,
    pub presentation: Presentation,
    pub readiness: Probe,
    pub health: Option<Probe>,
}

impl Program {
    #[must_use]
    pub fn new(executable: impl Into<PathBuf>, readiness: Probe) -> Self {
        Self {
            executable: executable.into(),
            args: Vec::new(),
            environment: Vec::new(),
            presentation: Presentation::default(),
            readiness,
            health: None,
        }
    }
}

impl Controller for Program {
    type Connection = Probe;

    fn marker(&self) -> Option<&[u8]> {
        if let Probe::Output(pattern) = &self.readiness {
            Some(pattern)
        } else {
            None
        }
    }

    fn launch(&self, context: &Context<'_>) -> Result<Launch> {
        if !self.executable.is_absolute() || matches!(self.health, Some(Probe::Output(_))) {
            return Err(Failure::Invalid);
        }
        self.readiness.validate()?;
        if let Some(probe) = &self.health {
            probe.validate()?;
        }
        let mut command = Command::new(&self.executable);
        command
            .env_clear()
            .envs(self.environment.iter().cloned())
            .args(&self.args);
        #[cfg(windows)]
        crate::launch::supply_system_root(&mut command);
        if let Some(path) = context.profile {
            command.current_dir(path).env("SUPERVISOR_PROFILE", path);
        }
        self.presentation.apply(&mut command)?;
        Ok(Launch::owned(command))
    }

    fn observe(&self, context: &Context<'_>) -> Result<Observation<Probe>> {
        if self.readiness.check(context)? {
            Ok(Observation::Ready(self.readiness.clone()))
        } else {
            Ok(Observation::Pending)
        }
    }

    fn healthy(&self, context: &Context<'_>, _: &Probe) -> Result<bool> {
        self.health
            .as_ref()
            .map_or(Ok(true), |probe| probe.check(context))
    }
}
