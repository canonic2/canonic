//! Logs, crash reports, process inspection, debugging and traces on macOS,
//! through the tools macOS and Xcode provide.
//!
//! Driver Kit doesn't restrict the process these functions inspect; macOS does.
//! Results can hold private data: log text, memory contents, file names and the
//! environment of a traced program. An error's `diagnostic` can hold up to 4 KiB
//! of the same. Call these functions on a Tokio runtime with I/O and time
//! enabled. Every `timeout` covers the whole call, and a result over 64 MiB
//! fails with `OUTPUT_LIMIT`.
pub mod debugger;
pub mod logs;
pub mod memory;
pub mod process;
pub mod reports;
pub mod trace;

use canonic_driver_kit_core::error::{Error, Result};
use canonic_driver_kit_host::process as tool;
use std::{path::Path, time::Duration};

/// The most text one tool may return.
const MAX_OUTPUT: usize = 64 * 1024 * 1024;

/// Run a tool and return its standard output.
async fn run(program: &str, args: &[&str], timeout: Duration) -> Result<String> {
    let (_, text) = run_accepting(program, args, &[], timeout).await?;
    Ok(text)
}

/// Run a tool that says more with its exit status than whether it worked.
async fn run_accepting(
    program: &str,
    args: &[&str],
    accepted: &[i32],
    timeout: Duration,
) -> Result<(i32, String)> {
    supported()?;
    let (status, output) =
        tool::run_accepting(program, args, accepted, timeout, MAX_OUTPUT).await?;
    let text = String::from_utf8_lossy(&output.bytes).into_owned();
    Ok((status, text))
}

/// Run a tool that writes its result to the file named by its last argument.
async fn run_to_file(program: &str, args: &[&str], timeout: Duration) -> Result<String> {
    supported()?;
    let failed = |_| Error::new("HOST_IO", "cannot use a private temporary file");
    let folder = tempfile::tempdir().map_err(failed)?;
    let file = folder.path().join("result");
    let mut args = args.to_vec();
    args.push(absolute(&file)?);
    run(program, &args, timeout).await?;
    let bytes = std::fs::read(&file).map_err(failed)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn supported() -> Result<()> {
    if cfg!(target_os = "macos") {
        Ok(())
    } else {
        Err(crate::unavailable())
    }
}

fn absolute(path: &Path) -> Result<&str> {
    path.to_str()
        .filter(|text| path.is_absolute() && !text.contains('\0'))
        .ok_or_else(|| Error::invalid("expected an absolute path"))
}
