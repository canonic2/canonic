//! What running processes use, hold open and are doing.
use super::{run_accepting, run_to_file};
use canonic_driver_kit_core::error::{Error, Result};
use serde::Serialize;
use std::{num::NonZeroU32, time::Duration};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Usage {
    pub pid: u32,
    pub parent: u32,
    /// The user identifier the process runs as.
    pub user: u32,
    /// A recent average where 100 is one busy core.
    pub cpu_percent: f64,
    /// Memory in RAM, including memory shared with other processes. For the
    /// number Activity Monitor shows, see [`super::memory::footprint`].
    pub resident_bytes: u64,
    /// As `ps` reports it: `R` runs, `S` and `I` wait, `T` is stopped and `Z`
    /// has exited.
    pub state: String,
    /// The program's path, or its name when macOS gives no path.
    pub program: String,
}

/// Read the usage of some processes, or of every process when `pids` is empty.
/// A process that has ended is left out.
///
/// # Errors
/// `CAPABILITY_UNAVAILABLE` outside macOS, `INVALID_OUTPUT` and the failures
/// of `ps`.
pub async fn usage(pids: &[NonZeroU32], timeout: Duration) -> Result<Vec<Usage>> {
    const FIELDS: &str = "pid=,ppid=,uid=,%cpu=,rss=,state=,comm=";
    let selected = pids
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let mut args = vec!["-ww", "-o", FIELDS];
    // `ps` exits with status 1 when none of the selected processes exist.
    let accepted: &[i32] = if pids.is_empty() {
        args.push("-ax");
        &[]
    } else {
        args.extend(["-p", &selected]);
        &[1]
    };
    let (_, text) = run_accepting("/bin/ps", &args, accepted, timeout).await?;
    text.lines()
        .map(|line| {
            parse(line)
                .ok_or_else(|| Error::new("INVALID_OUTPUT", "ps returned an unexpected line"))
        })
        .collect()
}

fn parse(line: &str) -> Option<Usage> {
    let mut rest = line;
    let mut field = || {
        let (field, after) = rest.trim_start().split_once(char::is_whitespace)?;
        rest = after;
        Some(field)
    };
    Some(Usage {
        pid: field()?.parse().ok()?,
        parent: field()?.parse().ok()?,
        user: field()?.parse().ok()?,
        // Some languages write the decimal point as a comma.
        cpu_percent: field()?.replace(',', ".").parse().ok()?,
        resident_bytes: field()?.parse::<u64>().ok()? * 1024,
        state: field()?.to_owned(),
        program: rest.trim().to_owned(),
    })
}

/// One file, socket, pipe or device a process has open.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct OpenFile {
    /// A number, or a role such as `cwd` for the working folder and `txt` for
    /// program files.
    pub descriptor: String,
    /// As `lsof` reports it, such as `REG`, `DIR`, `PIPE`, `unix` or `IPv4`.
    pub kind: String,
    /// The path, or the addresses of a network connection.
    pub name: String,
}

/// List what a process has open, without looking up host or port names.
///
/// # Errors
/// `PLATFORM_FAILED` when the process doesn't exist or belongs to another user.
/// A network volume that doesn't answer can use the whole `timeout`.
pub async fn open_files(pid: NonZeroU32, timeout: Duration) -> Result<Vec<OpenFile>> {
    let pid = pid.to_string();
    let args = ["-w", "-n", "-P", "-F", "ftn", "-p", &pid];
    // `lsof` exits with status 1 when it couldn't read everything, and prints
    // nothing when it found nothing.
    let (_, text) = run_accepting("/usr/sbin/lsof", &args, &[1], timeout).await?;
    let files = files(&text);
    if files.is_empty() {
        return Err(Error::new(
            "PLATFORM_FAILED",
            "the process does not exist or belongs to another user",
        ));
    }
    Ok(files)
}

/// Each line of `lsof -F` is a field letter and its value; `f` starts a file.
fn files(text: &str) -> Vec<OpenFile> {
    let mut files: Vec<OpenFile> = Vec::new();
    for line in text.lines() {
        if let Some(descriptor) = line.strip_prefix('f') {
            files.push(OpenFile {
                descriptor: descriptor.to_owned(),
                ..OpenFile::default()
            });
        } else if let Some(file) = files.last_mut() {
            if let Some(kind) = line.strip_prefix('t') {
                kind.clone_into(&mut file.kind);
            } else if let Some(name) = line.strip_prefix('n') {
                name.clone_into(&mut file.name);
            }
        }
    }
    files
}

/// Record the stacks of every thread at each `interval`, and return the call
/// tree as text. It shows where a process is busy or stuck. The process pauses
/// briefly for each sample. macOS rounds `duration` up to whole seconds and
/// `interval` up to whole milliseconds. `options` are extra arguments for
/// `sample`, such as `-fullPaths`.
///
/// # Errors
/// `PLATFORM_FAILED` when macOS refuses to inspect the process or it doesn't
/// exist. `timeout` must leave time to find symbols after `duration`.
pub async fn sample(
    pid: NonZeroU32,
    duration: Duration,
    interval: Duration,
    options: &[&str],
    timeout: Duration,
) -> Result<String> {
    let pid = pid.to_string();
    let seconds = duration.as_millis().div_ceil(1000).max(1).to_string();
    let milliseconds = interval.as_micros().div_ceil(1000).max(1).to_string();
    let mut args = vec![&*pid, &*seconds, &*milliseconds, "-mayDie"];
    args.extend(options);
    args.push("-file");
    run_to_file("/usr/bin/sample", &args, timeout).await
}

#[cfg(test)]
mod tests {
    use super::{files, parse};

    #[test]
    fn usage_keeps_spaces_in_the_program_and_reads_either_decimal_sign() {
        let usage = parse("  71     1   501  12,5   2728 Ss+  /Applications/Acme Mail").unwrap();
        assert_eq!((usage.pid, usage.parent, usage.user), (71, 1, 501));
        assert!((usage.cpu_percent - 12.5).abs() < f64::EPSILON);
        assert_eq!(usage.resident_bytes, 2728 * 1024);
        assert_eq!(usage.state, "Ss+");
        assert_eq!(usage.program, "/Applications/Acme Mail");
        assert!(parse("ps: illegal option").is_none());
    }

    #[test]
    fn open_files_are_grouped_by_descriptor() {
        let text = "p71\nfcwd\ntDIR\nn/Users/acme\nf3\ntIPv4\nn127.0.0.1:80->127.0.0.1:81\nf4\n";
        let files = files(text);
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].name, "/Users/acme");
        assert_eq!(
            (&*files[1].descriptor, &*files[1].kind, &*files[1].name),
            ("3", "IPv4", "127.0.0.1:80->127.0.0.1:81")
        );
        assert!(files[2].kind.is_empty() && files[2].name.is_empty());
    }
}
