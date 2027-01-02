//! Instruments recordings, through the `xctrace` that comes with Xcode.
//!
//! A trace holds the environment variables of the program it recorded, along
//! with everything its instruments collected.
use super::{absolute, run_accepting};
use canonic_driver_kit_core::error::{Error, Result};
use std::{num::NonZeroU32, path::Path, time::Duration};

/// What `xctrace` returns when its time limit ends a program it launched. The
/// trace is complete.
const ENDED_PROGRAM: i32 = 54;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Process(NonZeroU32),
    /// Every process on the device.
    All,
    /// Start a program and record it from the beginning. It ends with the
    /// recording.
    Launch {
        /// A path to a program or an app bundle, or the name of an app.
        program: String,
        arguments: Vec<String>,
        /// Other processes on this Mac can read these while it records.
        environment: Vec<(String, String)>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    /// A name from [`templates`], such as `Time Profiler`, or the absolute path
    /// of a `.tracetemplate` file.
    pub template: String,
    /// More instruments to add, by a name from [`instruments`].
    pub instruments: Vec<String>,
    pub target: Target,
    /// Another device's name or identifier. `None` records this Mac.
    pub device: Option<String>,
    pub duration: Duration,
    /// More arguments for `xctrace record`, such as `--window` and `5s`.
    pub options: Vec<String>,
}

impl Recording {
    /// Record for `duration`, then save a new trace to `file`, an absolute path
    /// ending in `.trace`. Saving can take longer than recording. Xcode's
    /// privacy warnings are skipped, because nobody can answer them here.
    ///
    /// # Errors
    /// `PLATFORM_FAILED` carries the `diagnostic` of `xctrace`. `TIMEOUT` stops
    /// it, and can leave an unusable file and a launched program running.
    pub async fn save(&self, file: &Path, timeout: Duration) -> Result<()> {
        let args = self.arguments(file)?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        xctrace(&args, timeout).await.map(drop)
    }

    fn arguments(&self, file: &Path) -> Result<Vec<String>> {
        let output = absolute(file)?;
        if file.extension().is_none_or(|name| name != "trace") {
            return Err(Error::invalid("expected a path ending in .trace"));
        }
        let mut args: Vec<String> = ["record", "--no-prompt", "--output", output]
            .map(Into::into)
            .into();
        args.extend(["--template".into(), self.template.clone()]);
        for instrument in &self.instruments {
            args.extend(["--instrument".into(), instrument.clone()]);
        }
        if let Some(device) = &self.device {
            args.extend(["--device".into(), device.clone()]);
        }
        let limit = self.duration.as_millis().max(1);
        args.extend(["--time-limit".into(), format!("{limit}ms")]);
        args.extend(self.options.iter().cloned());
        match &self.target {
            Target::Process(pid) => args.extend(["--attach".into(), pid.to_string()]),
            Target::All => args.push("--all-processes".into()),
            Target::Launch {
                program,
                arguments,
                environment,
            } => {
                for (name, value) in environment {
                    args.extend(["--env".into(), format!("{name}={value}")]);
                }
                args.extend(["--launch", "--", program].map(Into::into));
                args.extend(arguments.iter().cloned());
            }
        }
        Ok(args)
    }
}

async fn xctrace(args: &[&str], timeout: Duration) -> Result<String> {
    let args = [&["xctrace"][..], args].concat();
    let accepted = [ENDED_PROGRAM];
    let (_, text) = run_accepting("/usr/bin/xcrun", &args, &accepted, timeout).await?;
    Ok(text)
}

/// Names of the templates this Mac can record with.
///
/// # Errors
/// `PLATFORM_FAILED` when Xcode is missing.
pub async fn templates(timeout: Duration) -> Result<Vec<String>> {
    names("templates", timeout).await
}

/// Names of the instruments this Mac can add to a recording.
///
/// # Errors
/// `PLATFORM_FAILED` when Xcode is missing.
pub async fn instruments(timeout: Duration) -> Result<Vec<String>> {
    names("instruments", timeout).await
}

async fn names(kind: &str, timeout: Duration) -> Result<Vec<String>> {
    let text = xctrace(&["list", kind], timeout).await?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("=="))
        .map(Into::into)
        .collect())
}

/// Describe a trace as XML: its runs, target, environment and the tables
/// [`export`] can read.
///
/// # Errors
/// `PLATFORM_FAILED` when the trace can't be read.
pub async fn contents(trace: &Path, timeout: Duration) -> Result<String> {
    xctrace(&["export", "--input", absolute(trace)?, "--toc"], timeout).await
}

/// Write the parts of a trace that `xpath` selects to a file, as XML. To select
/// a table, use its schema from [`contents`], such as
/// `/trace-toc/run[@number="1"]/data/table[@schema="time-profile"]`.
///
/// # Errors
/// `PLATFORM_FAILED` when the trace or the expression can't be read. `TIMEOUT`
/// can leave an incomplete file.
pub async fn export(trace: &Path, xpath: &str, file: &Path, timeout: Duration) -> Result<()> {
    let mut args = vec!["export", "--input", absolute(trace)?];
    args.extend(["--xpath", xpath, "--output", absolute(file)?]);
    xctrace(&args, timeout).await.map(drop)
}

/// Save a copy of a trace with function names. `symbols` is a `.dSYM` bundle or
/// a folder to search. Without it, macOS looks for symbols itself.
///
/// # Errors
/// `PLATFORM_FAILED` when the trace can't be read. `TIMEOUT` can leave an
/// incomplete file.
pub async fn symbolicate(
    trace: &Path,
    symbols: Option<&Path>,
    file: &Path,
    timeout: Duration,
) -> Result<()> {
    let (trace, file) = (absolute(trace)?, absolute(file)?);
    let mut args = vec!["symbolicate", "--input", trace, "--output", file];
    if let Some(symbols) = symbols {
        args.extend(["--dsym", absolute(symbols)?]);
    }
    xctrace(&args, timeout).await.map(drop)
}

#[cfg(test)]
mod tests {
    use super::{Recording, Target};
    use std::time::Duration;

    #[test]
    fn a_launched_program_keeps_its_own_arguments_last() {
        let mut recording = Recording {
            template: "Time Profiler".into(),
            instruments: vec!["Hangs".into()],
            target: Target::Launch {
                program: "Acme".into(),
                arguments: vec!["--template".into()],
                environment: vec![("ACME".into(), "a=b".into())],
            },
            device: None,
            duration: Duration::from_millis(1500),
            options: vec!["--window".into(), "5s".into()],
        };
        let folder = std::env::temp_dir();
        let args = recording.arguments(&folder.join("a.trace")).unwrap();
        assert!(args.ends_with(&["--launch", "--", "Acme", "--template"].map(String::from)));
        for pair in [
            ["--time-limit", "1500ms"],
            ["--env", "ACME=a=b"],
            ["--instrument", "Hangs"],
            ["--window", "5s"],
        ] {
            assert!(args.windows(2).any(|found| found == pair), "{pair:?}");
        }

        recording.target = Target::All;
        for refused in [folder.join("a.xml"), "a.trace".into()] {
            let error = recording.arguments(&refused).unwrap_err();
            assert_eq!(error.code, "INVALID_ARGUMENT");
        }
    }
}
