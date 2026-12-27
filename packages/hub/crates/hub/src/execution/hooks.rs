//! Command actions share argv resolution, checkout binding and the write guard.

use crate::features::configuration::{
    Recipe,
    hooks::{Event, Hook},
};
use crate::workspaces::model::{Binding, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Command {
    pub(crate) id: String,
    #[serde(rename = "command")]
    pub(crate) argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cwd: Option<String>,
    timeout_ms: u32,
}

impl Command {
    pub(crate) fn select(recipe: &Recipe, event: Event, target: Option<&str>) -> Vec<Self> {
        if !recipe.hooks.allow_commands {
            return Vec::new();
        }
        recipe
            .hooks
            .events()
            .into_iter()
            .find(|(key, _)| *key == event)
            .into_iter()
            .flat_map(|(_, hooks)| hooks)
            .filter_map(|hook| Self::from_hook(recipe, event, hook, target))
            .collect()
    }

    pub(crate) fn from_hook(
        recipe: &Recipe,
        event: Event,
        hook: &Hook,
        target: Option<&str>,
    ) -> Option<Self> {
        match hook {
            Hook::Command {
                id,
                target: declared,
                command,
                timeout_ms,
            } if declared.as_deref() == target => {
                let (argv, cwd) = command.resolve(recipe)?;
                Some(Self {
                    id: id.clone(),
                    argv: argv.to_vec(),
                    cwd: cwd.map(str::to_owned),
                    timeout_ms: timeout_ms.unwrap_or(event.default_timeout_ms()),
                })
            }
            _ => None,
        }
    }
}

pub(crate) type Commands = BTreeMap<Event, Vec<Command>>;

#[cfg(unix)]
pub(crate) fn target_commands(recipe: &Recipe, target: &str, approved: bool) -> Commands {
    if !approved {
        return Commands::new();
    }
    recipe
        .hooks
        .target_events()
        .filter_map(|(event, hooks)| {
            let commands = hooks
                .iter()
                .filter_map(|hook| Command::from_hook(recipe, event, hook, Some(target)))
                .collect::<Vec<_>>();
            (!commands.is_empty()).then_some((event, commands))
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub(crate) enum Outcome {
    Running {
        id: String,
    },
    Completed {
        id: String,
    },
    Failed {
        id: String,
        code: String,
        message: String,
    },
}

pub(crate) type Outcomes = BTreeMap<Event, Vec<Outcome>>;

#[cfg(unix)]
pub(crate) fn interrupt(outcomes: &mut Outcomes) {
    for outcome in outcomes.values_mut().flatten() {
        if let Outcome::Running { id } = outcome {
            *outcome = Outcome::Failed {
                id: id.clone(),
                code: "hook_interrupted".into(),
                message: "the original owner stopped before recording an outcome".into(),
            };
        }
    }
}

pub(crate) fn workspace_sandbox(
    recipe: &Recipe,
    workspace: &crate::workspaces::model::Workspace,
    data: &Path,
) -> Result<Option<super::process::model::Sandbox>> {
    recipe
        .sandbox
        .as_ref()
        .map(|declared| {
            use super::process::sandbox::{Roots, resolve};
            let checkout = &workspace.checkout;
            let git_entries =
                super::coordination::sandbox_git_entries(workspace.gate_receipt.as_ref(), true)?;
            let home = std::env::var("HOME").ok();
            let tmp = std::env::temp_dir();
            resolve(
                declared,
                &Roots {
                    checkout: &checkout.path,
                    data,
                    tmp: &tmp,
                    git_entries: &git_entries,
                    home: home.as_deref(),
                },
                &|value| {
                    let value = value
                        .replace("${hub.checkout}", &checkout.path.to_string_lossy())
                        .replace("${hub.data}", &data.join("data").to_string_lossy())
                        .replace("${hub.config}", &data.join("config").to_string_lossy())
                        .replace("${hub.cache}", &data.join("cache").to_string_lossy());
                    if value.contains("${hub.") {
                        return Err(crate::workspaces::model::Error::new(
                            "hook_sandbox",
                            "the workspace hook cannot resolve a sandbox path token",
                        ));
                    }
                    Ok(value)
                },
            )
        })
        .transpose()
}

pub(crate) struct Context<'a> {
    pub(crate) checkout: &'a Binding,
    pub(crate) event: Event,
    pub(crate) target: Option<&'a str>,
    pub(crate) data: &'a Path,
    pub(crate) sandbox: Option<&'a super::process::model::Sandbox>,
    pub(crate) ports: Option<&'a BTreeMap<String, super::process::model::PortLease>>,
    pub(crate) report: Option<&'a super::process::model::Report>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[expect(
    clippy::too_many_lines,
    reason = "Hook launch owns cancellation, process identity and output draining through settlement"
)]
pub(crate) fn run(
    action: &Command,
    context: &Context<'_>,
    check: &impl Fn() -> Result<()>,
) -> Result<()> {
    use crate::workspaces::model::Error;
    use std::{
        io::{Read, Write},
        process::{Command as Process, Stdio},
        time::Duration,
    };

    check()?;
    let mut environment: BTreeMap<_, _> = ["PATH", "HOME", "TMPDIR"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)))
        .collect();
    environment.insert(
        "HUB_CHECKOUT".into(),
        context.checkout.path.to_string_lossy().into_owned(),
    );
    if context.event != Event::AfterCheckout {
        environment.insert(
            "HUB_DATA_DIR".into(),
            context.data.join("data").to_string_lossy().into_owned(),
        );
    }
    environment.insert("HUB_HOOK_EVENT".into(), context.event.name().into());
    if let Some(target) = context.target {
        environment.insert("HUB_HOOK_TARGET".into(), target.into());
    }
    if let Some(ports) = context.ports {
        environment.extend(
            ports
                .iter()
                .map(|(name, lease)| (name.clone(), lease.port.to_string())),
        );
    }
    if let Some(report) = context.report {
        if let Some(exit) = report.exit_code {
            environment.insert("HUB_HOOK_EXIT_CODE".into(), exit.to_string());
        }
        if let Some(signal) = report.signal {
            environment.insert("HUB_HOOK_SIGNAL".into(), signal.to_string());
        }
    }
    let cwd = action
        .cwd
        .as_ref()
        .map(|cwd| {
            let cwd = crate::workspaces::storage::binding(&context.checkout.path.join(cwd))?;
            if !cwd.path.starts_with(&context.checkout.path) {
                return Err(Error::new(
                    "hook_cwd",
                    "hook working directory escapes the checkout",
                ));
            }
            Ok(cwd)
        })
        .transpose()?;
    let mut command = super::process::plan::command(
        &action.argv,
        cwd.as_ref().unwrap_or(context.checkout),
        &environment,
        &|arg| Ok(arg.to_owned()),
    )?;
    command.sandbox = context.sandbox.cloned();
    let request = crate::workspaces::storage::encode(&Invocation {
        command,
        timeout_ms: action.timeout_ms,
    })?;
    let mut child = Process::new(std::env::current_exe()?)
        .args(["--json", "hook-child"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| Error::new("hook_spawn", error.to_string()))?;
    let mut owner = child.stdin.take().expect("hook owner pipe");
    let mut response = child.stdout.take().expect("hook response pipe");
    let sent = check().and_then(|()| {
        owner.write_all(&request)?;
        owner.write_all(b"\n")?;
        Ok(())
    });
    if let Err(error) = sent {
        drop(owner);
        child.wait()?;
        return Err(error);
    }
    let status = loop {
        if let Err(error) = check() {
            // EOF revokes the worker's authority and it reaps the command
            // before acknowledging exit. Manager loss closes this same pipe.
            drop(owner);
            child.wait()?;
            return Err(error);
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    if status.success() {
        return Ok(());
    }
    let mut bytes = Vec::new();
    (&mut response).take(8192).read_to_end(&mut bytes)?;
    let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    Err(Error::new(
        result["error"]["code"].as_str().unwrap_or("hook_worker"),
        result["error"]["context"]["message"]
            .as_str()
            .unwrap_or("hook worker exited without an outcome"),
    ))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Invocation {
    command: super::process::model::Command,
    timeout_ms: u32,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Invocation {
    fn validate_timeout(&self) -> Result<()> {
        // The event has always traveled in the frozen environment. Keep the
        // owner frame readable by an installed worker that knows the old limit.
        let limit = self
            .command
            .environment
            .get("HUB_HOOK_EVENT")
            .and_then(|event| serde_json::from_value(event.as_str().into()).ok())
            .map_or(60_000, Event::max_timeout_ms);
        if !(1..=limit).contains(&self.timeout_ms) {
            return Err(crate::workspaces::model::Error::new(
                "hook_protocol",
                "hook timeout is outside its limits",
            ));
        }
        Ok(())
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod protocol_tests {
    use super::*;
    use crate::workspaces::storage;
    use serde_json::json;

    #[test]
    fn hook_worker_keeps_the_legacy_frame_and_checks_event_timeout_bounds() {
        let temp = assert_fs::TempDir::new().unwrap();
        let command = json!({
            "executable":{"path":"/bin/sh","device":0,"inode":0},
            "arguments":[],
            "cwd":storage::binding(temp.path()).unwrap(),
            "environment":{}
        });
        let legacy = json!({"command":command,"timeout_ms":60_000});
        let invocation: Invocation = serde_json::from_value(legacy.clone()).unwrap();
        invocation.validate_timeout().unwrap();
        assert_eq!(serde_json::to_value(&invocation).unwrap(), legacy);

        for (event, limit) in [
            (None, 60_000),
            (Some("unknown"), 60_000),
            (Some("after_ready"), 60_000),
            (Some("after_completion"), 60_000),
            (Some("after_checkout"), 900_000),
            (Some("before_launch"), 900_000),
            (Some("after_stop"), 900_000),
            (Some("before_remove"), 900_000),
        ] {
            let mut frame = legacy.clone();
            if let Some(event) = event {
                frame["command"]["environment"]["HUB_HOOK_EVENT"] = json!(event);
            }
            frame["timeout_ms"] = json!(limit);
            let mut invocation: Invocation = serde_json::from_value(frame).unwrap();
            invocation.validate_timeout().unwrap();
            invocation.timeout_ms += 1;
            assert_eq!(
                invocation.validate_timeout().unwrap_err().code,
                "hook_protocol"
            );
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn worker() -> Result<()> {
    use crate::workspaces::model::Error;
    use std::{
        io::{BufRead, Read},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    let mut message = Vec::new();
    std::io::stdin()
        .lock()
        .take(1024 * 1024)
        .read_until(b'\n', &mut message)?;
    if message.last() != Some(&b'\n') {
        return Err(Error::new(
            "hook_protocol",
            "hook worker requires a bounded owner request",
        ));
    }
    let invocation: Invocation = crate::workspaces::storage::decode(&message)?;
    invocation.validate_timeout()?;
    let cancelled = Arc::new(AtomicBool::new(false));
    let lost = Arc::clone(&cancelled);
    std::thread::spawn(move || {
        let _ = std::io::stdin().lock().read(&mut [0; 1]);
        lost.store(true, Ordering::Release);
    });
    run_owned(&invocation, &|| {
        if cancelled.load(Ordering::Acquire) {
            return Err(Error::new("hook_cancelled", "hook owner disconnected"));
        }
        Ok(())
    })
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run_owned(invocation: &Invocation, check: &impl Fn() -> Result<()>) -> Result<()> {
    use crate::workspaces::model::Error;
    use nix::{
        sys::signal::{Signal, killpg},
        unistd::Pid,
    };
    use rustix::process::{WaitId, WaitIdOptions, waitid};
    use std::{
        os::unix::process::CommandExt,
        process::Stdio,
        time::{Duration, Instant},
    };

    check()?;
    let mut child = super::process::command(&invocation.command)?
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| Error::new("hook_spawn", error.to_string()))?;
    let raw_pid = i32::try_from(child.id()).expect("Unix child PID fits pid_t");
    let pid = rustix::process::Pid::from_raw(raw_pid).expect("positive child PID");
    let deadline = Instant::now() + Duration::from_millis(u64::from(invocation.timeout_ms));
    let result = loop {
        if let Err(error) = check() {
            break Err(error);
        }
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            Ok(Some(_)) => break Ok(()),
            Ok(None) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => break Err(Error::new("hook_wait", error.to_string())),
        }
        if Instant::now() >= deadline {
            break Err(Error::new(
                "hook_timeout",
                "hook command exceeded its timeout",
            ));
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    // The unreaped child still anchors this PID. Kill residual members of its
    // group before reaping it, even when the command itself has already exited.
    #[cfg(target_os = "macos")]
    let empty_group = result.is_ok()
        && super::process::native::group(child.id()).is_ok_and(|members| members.is_empty());
    #[cfg(target_os = "linux")]
    let empty_group = false;
    if !empty_group
        && let Err(error) = killpg(Pid::from_raw(raw_pid), Signal::SIGKILL)
        && error != nix::errno::Errno::ESRCH
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::new(
            "hook_cleanup",
            format!("could not stop the command process group: {error}"),
        ));
    }
    let status = child.wait()?;
    result?;
    if !status.success() {
        return Err(Error::new(
            "hook_exit",
            format!("hook command ended with {status}"),
        ));
    }
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn worker() -> Result<()> {
    Err(crate::workspaces::model::Error::new(
        "hook_platform",
        "command hooks require macOS or Linux",
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn run(
    _action: &Command,
    context: &Context<'_>,
    _check: &impl Fn() -> Result<()>,
) -> Result<()> {
    let _ = (
        context.checkout,
        context.event,
        context.target,
        context.data,
        context.sandbox,
        context.ports,
        context.report,
    );
    Err(crate::workspaces::model::Error::new(
        "hook_platform",
        "command hooks require macOS or Linux",
    ))
}
