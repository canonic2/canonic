# Desktop sessions

Use one `desktop::Session` for each application instance. The host approves
the target path, identity, strategy, helper executable and lease directory.
Keep these separate from workflow input. Calls block, so use a dedicated
worker and set the native timeout above the expected startup and exit times.

A session works through accessibility actions. To use the pointer and keyboard
or to record video, see [Control a desktop](desktop-control.md).

```rust
use canonic_driver_kit::{element::Selector, desktop::{
    Action, Assurance, Mode, Plan, Session, Strategy, native::{Native, Platform}
}, error::{Error, Result}};
use std::{path::PathBuf, process::Command, time::Duration};

fn run(lease: PathBuf, button: Selector) -> Result<()> {
    let owner = Command::new("/Applications/Acme Manager.app/Contents/Helpers/desktop-owner");
    let backend = Native::new(Platform::Mac, owner, lease, Duration::from_secs(20));
    let plan = Plan {
        application: "com.example.acme".into(),
        path: "/Applications/Acme.app".into(),
        strategy: Strategy::AgentHandoff {
            agent: "/Applications/Acme Manager.app/Contents/Helpers/Acme Agent.app".into(),
        },
        mode: Mode::Invisible,
        assurance: Assurance::Monitored,
    };
    let button = button.element().map_err(Error::invalid)?;
    let mut session = Session::open(backend, plan)?;
    session.act(&button, &Action::Press {})?;
    session.close()
}
```

Use a stable, absolute lock file in a private host-owned directory. All managers
of one target must share it. Leave the file and its `.owner` companion in
place between sessions. The manager holds the first lock. The helper holds
the second through shutdown, including cleanup after a manager disconnect.
Use different leases for independent instances only when the application
supports them.

## Choose the presentation policy

All modes require the target to stay out of the foreground. `Background`
allows visible windows, `Hidden` also prohibits visible windows, `Dockless`
prohibits a Dock item, and `Invisible` prohibits both. Adapters never move the
physical cursor, simulate global keystrokes or write the clipboard. The target
itself can still react to input or launch unrelated processes.

`Monitored` permits observation and detection. A visible frame between samples
can be missed. A detected violation ends input for the session. The macOS
watcher also asks an owned application to hide if a window surfaces. It
never hides a borrowed application. `Enforced` requires a host with an
independent isolation guarantee. The local helpers refuse that policy.

| Owner | Strategy | Scope |
| --- | --- | --- |
| macOS | `NonActivating` | Background |
| macOS and Windows | `LaunchHidden` | Background or hidden, without Dock suppression |
| macOS | `AgentHandoff` | Fixed-target agent, all monitored modes |
| macOS, Windows and Linux | `Attach { pid }` | Exact running application, background or hidden. macOS can also check Dock presence |
| Linux | `VirtualDisplay` | Private Xvfb and D-Bus session, monitored relative to the operator display |
| Host-provided | `VirtualDisplay`, `SeparateSession`, `VirtualMachine` | A provisioned environment with its own admission and lifecycle |

## Configure a helper

Source is available through `desktop::native`. Use only a trusted copy of
the selected helper. Supply a `Command` with the executable and fixed
arguments below. No shell expansion is required.

- **macOS 15+** uses the compiled `MACOS_OWNER` on an interactive login
  with Accessibility access. Window capture additionally needs Screen
  Recording permission. Select a canonical app bundle path and bundle ID.
  For handoff, supply a separate, host-signed `MACOS_AGENT` bundle. Set
  `LSUIElement` to true, `DriverKitTargetPath` to the canonical target bundle
  path and `DriverKitTargetID` to its bundle ID. For a compatible Java
  application, setting `DriverKitJavaBackground` to true opts into
  `-Dapple.awt.BackgroundOnly=true`. Validate that option on the target
  runtime. The agent takes no target arguments. Its executable is replaced
  by the target at the same PID. The owner waits for the target identity.
  Existing copies or a pinned Dock entry can prevent admission.
- **Windows** uses `pwsh -NoProfile -NonInteractive -File windows.ps1`
  with the `WINDOWS` source, PowerShell 7.5+ and UI Automation in the
  authorized interactive session. Use an absolute executable path. Only
  applications honoring the hidden startup request can remain hidden.
- **Linux** uses `/usr/bin/python3 linux.py` with the `LINUX` source,
  PyGObject, AT-SPI 2 and pidfd support. Add `--virtual` for a fresh X11
  app with Xvfb, xauth and dbus-run-session. The target must run directly
  and expose its own AT-SPI tree. This separates displays, not filesystem
  access or an application's existing profile. Use a dedicated account or
  profile for apps that forward launches to an existing instance.
- **Isolated environments** use a host implementation of `Backend`, or
  `Platform::IsolatedHost` with a trusted owner that handles the same
  newline-delimited JSON protocol. The host provisions the session or VM.
  The owner receives `{"op":"admit","plan":…}` before open. It must verify the
  requested isolation and return the exact plan under `ok` or refuse under
  `error`. An acknowledgment from an untrusted process proves nothing.
  The subsequent `open` includes `plan`, `timeout_ms` and `lease`. Before
  dispatch, take an exclusive nonblocking lock on the supplied companion
  file and hold it until exit. Report contention as `TARGET_BUSY`.

## Observe and act

Opening establishes identity. Wait for application readiness separately.
`observe` returns a preorder tree with parent indexes. `changed` waits for
a different snapshot up to a polling deadline. Use a fresh
[selector](actions.md) for `read` or `act` and an exact window title for
`capture`. Match literal labels,
normalized roles, identifiers and ancestors, including controls in hidden
windows. Hidden controls can be addressable even when no pixels are available.

`Press`, `Select` and `SetValue` use accessibility operations.
`Increment`, `Decrement` and `ShowMenu` require a supporting provider.
The macOS helper can capture one uniquely titled window as PNG. No
helper falls back to capturing the screen. Authorize each capture and
handle pixels as sensitive, even when the tree omits protected values.

Treat `INCONCLUSIVE` as insufficient evidence. A successful action means
the provider accepted it. Observe the effect separately. On
`INPUT_UNCERTAIN`, reconcile state before issuing more input. On a
presentation breach, close the session and reassess the launch policy.
To hand control back to the operator, close a borrowed session. Open a new
attachment only after confirming the same application and current policy.

Explicit `close` reports cleanup errors. Dropping a session attempts
cleanup. Pipe EOF asks the helper to stop an owned process, while attached
processes survive. The host must reconcile an unresponsive or crashed helper,
independent child processes and self-restarts. Never rely on PID alone for
recovery. No helper modifies the application's signature, grants system
permissions or handles authentication on the operator's behalf.
