# Changelog

## 0.14.0

- Added the optional `rejoin` Cargo feature and `rejoin` module on macOS and Linux, letting a separate helper process keep an application's native handle so a restarted worker holding the root's lease can regain control of that application. Enable it with `cargo add canonic-supervisor-kit --features rejoin` and see the [rejoin guide](docs/rejoin.md) and protocol version 1 fixtures (`docs/rejoin-v1.json`).

## 0.13.0

- **Breaking:** Renamed Process Kit to Supervisor Kit. Change the dependency from `canonic-process-kit` to `canonic-supervisor-kit` and imports from `canonic_process_kit` to `canonic_supervisor_kit`. The existing manager wire protocol, endpoint names and profiles remain compatible.
- Added the `application` module, which supervises local applications: readiness and health probes, private profiles, recovery, socket activation, work sharing and dependency groups. Automatic restarts and output capture are off by default. See the [applications guide](docs/applications.md).

## 0.12.0

- **Breaking, Windows only:** `launch::spawn_owned_command` and `launch::OwnedJob` now need the `owned-command` Cargo feature, which is off by default. It holds the only code that uses an unstable standard-library API, so everything else in the library builds without unstable features. To keep using them, enable the feature and build with a nightly toolchain: `cargo add canonic-process-kit --features owned-command`.
- Fixed `Service::Systemd` activation on Linux, which always failed because `systemctl` could not find the user manager. Activation now reaches it through `/run/user/<uid>`. Implement `Launcher` yourself if your user manager uses another runtime directory.
- Fixed clients on Windows failing with an access error while an exiting manager's socket was still being deleted. Connect-or-start now keeps probing within its readiness budget while the old manager holds its lease, and returns the access error once two consecutive refused probes find no lease holder. Version replacement and `recovery::call` also retry a connection refused this way, before any request is sent.

## 0.11.1

- Fixed a one-shot request's connection staying open after its result was collected when the caller still held the `Abandon` handle from `Admitted::abandon_handle`. The manager now sees the connection close as soon as the request completes, and calling `abandon` afterwards does nothing.

## 0.11.0

- Added the Windows-only `pipe` module for clients whose runtime cannot open `AF_UNIX` sockets, including Node.js. `Pipe::open` serves an owner-only local named pipe beside the manager's socket, and `pipe::CAPABILITY` advertises it to clients. Connections use the existing framing, admission and handoff behavior, with a separate pipe connection limit and bounded shutdown. For these connections, `endpoint::peer_pid` reports the manager's process ID, and clients cannot close only their sending side.

## 0.10.4

- New `generations::Pool` serves independent calls on the newest application process while earlier processes drain. `prepare` reserves capacity for a successor, `admit` binds a call to its exact process, a `Hold` routes continuations to the original process while it drains, and `reap` retires idle draining processes only after the backend proves graceful cleanup and exit. The pool never force-stops work; `close` ends independent admission while origin-bound continuations still settle. The new draining generations guide covers the lifecycle and what the product still owns.
- Updated `getrandom`, `memchr`, `r-efi`, `serde` and `serde_json` in the lockfile.

## 0.10.3

- On macOS and Linux, `Spawn` now closes inherited file descriptors beyond the standard streams when starting a detached manager. This fixes a hang where a caller reading the client's output could wait until the manager exited. On Linux before 5.11 and on macOS with at least 1,024 open descriptors, the fallback scan stops at the lower of the open-file limit and 65,536.
- The quick start now walks through installing the crate, building a manager and sending it a request from a client.

## 0.10.2

- Updated the Windows bindings to `windows-sys` 0.101 and adapted the pending socket-deletion test to use the byte-valued delete flag.

## 0.10.1

- `Lease::acquire` creates a persistent `liveness.lock` anchor and holds a shared lock on it for the life of the lease. `Root::leased()` probes that anchor instead of `manager.lock`, so this release's inspection during startup cannot make a concurrent acquisition return `AlreadyRunning`. A root whose `manager.lock` predates this release is still probed through `manager.lock` until an owner from this release takes it over. Clients built on an earlier release still probe `manager.lock`, so while they run beside a manager from this release they can still make its zero-wait acquisition return `AlreadyRunning`. After winning exclusion, acquisition waits for any in-flight probe of `liveness.lock`, outside its `wait` budget.

## 0.10.0

- `client::control_before` shares one absolute deadline across the connection and both reply frames while keeping each frame's I/O limit. `connect_versioned` and manager inspection use it.
- `client::control_before_verified` and `client::submit_verified` run a caller check on the connected stream before any request bytes are sent, for example to bind the kernel peer to a process the product already observed.
- `client::open_cancellable` closes the connection when the caller cancels while the manager prepares a handoff.
- `frame::Channel::send_observed` reports through `SendFailure::started` whether a failed write already sent part of the frame, so callers can tell a clean refusal from a channel that needs reconciling.
- `Handler::lifecycle_controls` lets a resource owner withhold the built-in retirement, drain and force-stop controls and authorize them through its own writer proof. Identity and status stay available.
- `launch::Spawn::start_detached_from` on Unix returns the detached child, so the caller keeps its handle for peer proof and reaping.
- On Windows, `endpoint::check_user_installation` and `endpoint::open_user_installation_file` validate user-owned installation paths and files, allowing inherited SYSTEM and Administrators access.
- Unix builds use `nix` 0.32.

## 0.9.0

- First crates.io release of the per-user process lifecycle, private local IPC
  and detached startup library for macOS, Linux and Windows.
