# Manage local applications

Use `application::Application` to share a service across threads. For separate
clients, keep the application in a [per-user manager](getting-started.md).
Hold a manager resource through startup and shutdown. Release it after
`stop` confirms cleanup. Dropping the last application owner requests shutdown
asynchronously.

## Start on first use

Pass an absolute executable path and a readiness check. This example expects
the program to write a banner, keep running and use its working directory for
data. The host supplies the executable and a private data root.

```rust,no_run
use canonic_supervisor_kit::application::{Application, Policy, Probe, Profile, Program, Restart};
use std::{path::PathBuf, time::{Duration, Instant}};

fn serve(executable: PathBuf, root: PathBuf) -> canonic_supervisor_kit::application::Result<()> {
    let program = Program::new(executable, Probe::Output(b"ready for requests".to_vec()));
    let app = Application::new(program, Policy {
        profile: Some(Profile::Persistent(root)),
        restart: Restart { retries: 3, ..Restart::default() },
        ..Policy::default()
    })?;
    let session = app.ensure_running(Instant::now() + Duration::from_secs(30))?;
    println!("ready, generation {}", session.generation);
    app.stop(Instant::now() + Duration::from_secs(10))
}
```

`Program` uses literal arguments, a cleared environment and closed stdin.
Supply the environment the program needs. On Windows the launcher supplies
`SystemRoot` for socket support unless you set it. Persistent roots contain a leased
`data` subdirectory used as both the working directory and `SUPERVISOR_PROFILE`.
Use a distinct root per application. `Profile::Temporary` creates a fresh
private directory under its argument and removes that directory after exit.
Only use a temporary profile with applications that keep every helper inside
the owned process group or job.

Concurrent callers share startup. `start` returns after scheduling it.
`ensure_until` accepts a cancellation predicate. Cancelling a wait or reaching
its deadline leaves the shared operation running. `stop` cancels startup or
backoff for everyone and waits through cleanup. A stop timeout leaves cleanup
running. Wait again before reusing the profile.

## Decide what ready means

- `Running` checks that the owned process remains alive.
- `Output` watches combined stdout and stderr for a byte sequence across
  reads. Capture is off by default. Set `output_bytes` to retain a diagnostic
  tail of up to 1 MiB. Treat this output as sensitive.
- `Tcp` checks that a socket accepts connections. `Http` sends a GET and requires
  a 2xx status line. These probes cannot establish who owns the endpoint.
- `Local` checks a private local socket and a same-user peer. Use a custom
  `Controller` when a specific service, protocol or account must be verified.

Set `Program::health` to an ongoing check. Output is only a startup signal.
A failed check withdraws the session. Recovery restores the same session or,
after the failure threshold, triggers cleanup and the configured restart
policy. Automatic restarts are off by default. The initial retry delay doubles
to the maximum. A healthy run lasting `reset_after` restores the retry budget.
Read `events()` for the last 64 transitions and `current()` for a snapshot.
A snapshot can outlive its process. Take a new one for each independent
operation and reconcile uncertain effects at the protocol level.

## Control a graphical application

Choose `Presentation::Hidden` or `Headless` with the program's own launch
flags. `IsolatedDisplay` directs an X11 client to a local X display you have
already provisioned. Interactive and background modes leave window behavior
to the program. Process isolation alone cannot prevent a dialog taking focus.

Implement `Controller` for application-specific setup, dialog handling or
shutdown. In `launch`, initialize the private profile as needed and return a
foreground command with `Launch::owned(command)`. In `observe`, use the application's control interface,
return `WaitingForUser` for prompts that need a person, and return `Ready`
with verified connection details once usable. The startup deadline still
applies. Honor the callback deadline and cancellation predicate. Only act on
the intended instance. Never put credentials into arguments or diagnostic
output. Use `request_stop` to send a graceful shutdown request.

Unix commands run in a new process group. Shutdown uses TERM unless the
controller already requested exit, then KILL for residual group members before
reaping the leader. Descendants that start another group or session can escape
this boundary. Do not use daemonizing commands or an independent child reaper.
Windows uses a kill-on-close job assigned at creation. Supply a controller
shutdown request for a grace period on Windows.

## Connect, queue and coordinate

- For socket activation, bind a private endpoint with `Lease::bind` and call
  `Application::accept` when the listener is readable. It validates the peer,
  starts the application on demand and returns the stream with its session.
  The host handles the request. A vacant listener starts nothing.
- To reconnect after a host upgrade, use the `Manager` controller with the
  same root, protocol and required capabilities. Omit its launcher for
  connect-only behavior. The adapter checks identity and never kills the
  independent manager. Other controllers can return `Launch::Attached` after
  verifying a service. An attached service owns its own data.
- `Queue::new` serializes work on a shared application and bounds the number
  of distinct outstanding keys. Concurrent identical keys share a result.
  Include the authorization scope and every input in the key. Use distinct
  keys for independent mutations. A ticket timeout abandons only that wait.
  Operations must respect their deadline and are never automatically replayed.
- Register prerequisites first with `Group::add`. Give the group exclusive
  lifecycle control. `start` gates each dependent on readiness and attempts
  reverse rollback on failure. Rollback can take up to ten seconds beyond
  the startup deadline. Call `reconcile` after health changes to stop blocked
  dependents, then `start` to restore the group. `stop` works in reverse order
  and preserves prerequisites while a dependent's shutdown is unresolved.
  Retry a timeout to resume. If a temporary profile could not be removed,
  inspect it before reuse and stop earlier members through their own handles.
