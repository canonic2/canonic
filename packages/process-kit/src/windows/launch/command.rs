//! Standard-library commands started inside a private kill-on-close job. This
//! is the only code that needs a nightly toolchain: std's process attributes,
//! which assign the job at creation, are unstable.

use super::job;
use std::{
    io,
    os::windows::{
        io::{AsRawHandle, OwnedHandle},
        process::{CommandExt, ProcThreadAttributeList},
    },
    process::{Child, Command},
};
use windows_sys::Win32::System::{
    JobObjects::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, Threading::PROC_THREAD_ATTRIBUTE_JOB_LIST,
};

/// Kill-on-close ownership of a command and its descendants.
pub struct OwnedJob {
    _job: OwnedHandle,
}

/// Start a standard command in a private job assigned at creation. Standard
/// executable lookup, environment and stream configuration still apply.
/// # Errors
/// Returns native job, attribute or command creation errors.
pub fn spawn_owned_command(command: &mut Command) -> io::Result<(Child, OwnedJob)> {
    let job = job(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
    let handles = [job.as_raw_handle()];
    let attributes = ProcThreadAttributeList::build()
        .attribute(PROC_THREAD_ATTRIBUTE_JOB_LIST as usize, &handles)
        .finish()?;
    let child = command.spawn_with_attributes(&attributes)?;
    Ok((child, OwnedJob { _job: job }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        process::Stdio,
        time::{Duration, Instant},
    };

    #[test]
    fn dropping_the_job_ends_a_command_that_still_waits_for_input() {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "windows::launch::tests::launch_child",
                "--ignored",
                "--nocapture",
            ])
            .env("ACME_LAUNCH_HOLD", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (mut child, job) = spawn_owned_command(&mut command).unwrap();
        // Once the child waits, the open input leaves the closed job as the
        // only reason to exit.
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(output.any(|line| line.unwrap().contains("acme waits for input")));
        drop(job);
        let deadline = Instant::now() + Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "the command outlived its job");
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(input);
    }
}
