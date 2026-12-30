# API reference

| Module | Use |
| --- | --- |
| `core` | `Admission`, RAII `Permit` and `Hold`, `Snapshot`, `State`, `Event`, `ExitPolicy` |
| `endpoint` | `Root`, `Home`, `Lease`, borrowing `Endpoint`, peer checks and non-launching connect |
| `net` | Platform `Stream` and `Listener` re-exports for local socket I/O |
| `frame` | Four-byte big-endian length prefix, bytes, JSON read/write convenience and absolute-deadline stream I/O |
| `protocol` | `Identity`, `Control`, `Request`, `Reply`, `Code`, independent `CONTROL_VERSION = 1` |
| `version` | Bounded semantic `Version` parsing and release precedence |
| `launch` | `Launcher`, current-executable `Spawn`, registered `Service` activation |
| `client` | Explicit connect-or-start, one-shot call or abandonable submission, connection open, control, upgrade |
| `recovery` | Bounded `call`, replay `Options`, product reconciliation `Decision` |
| `owner` | `Connection` holds resource responsibility while detecting owner-channel EOF |
| `connection` | `Handoff`, product-owned `Connection`, transferable lifetime/capacity `Guard` |
| `pipe` | Windows only: `Pipe`, an owner-only named pipe for clients that cannot open `AF_UNIX` sockets |
| `rejoin` | With the `rejoin` feature on macOS and Linux: worker `Registration` and `Session`, helper `Helper` and `Custody`, typed `Outcome`. See [the guide](rejoin.md) |
| `server` | Synchronous `serve`, `Handler`, dispatch `Context`, bounded `Options` |
| `worker` | Stable-frontend `Supervisor`, process adapter `Worker`, `Dispatch`, replacement `Request`/`Selection`, phase/outcome and commit uncertainty |

All public fallible functions document their errors in rustdoc. `Error` is a
typed `thiserror` enum. The package exposes no CLI and writes no logs or product
records. The product opens its log and gives the resulting file to `Spawn`.

## Local streams and endpoints

Use `net::Stream` and `net::Listener` when naming the socket types returned by
the library. The `net` module is available on Unix and Windows builds; these
are re-exports of the platform types, with their native methods:

| Platform | `net::Stream` | `net::Listener` |
| --- | --- | --- |
| Unix | `std::os::unix::net::UnixStream` | `std::os::unix::net::UnixListener` |
| Windows | `uds_windows::UnixStream` | `uds_windows::UnixListener` |

The manager runtime is supported on macOS, Linux and Windows 10 version 1803 or
later, which provides `AF_UNIX` sockets. On Windows, a root must be on a local
drive letter; network shares and mapped network drives are refused.

`Root::identity()` returns serializable native directory evidence for durable
product scope binding. Compare it under exclusion to reject copied or recreated
roots, including replacements at the same path; it grants no authority.

`Root::create()` creates only the final directory beneath its resolved, existing
parent and returns its checked native identity. An existing root causes an error
and is preserved. Creation and identity validation are separate steps: if the
second step fails, the new directory may remain. The method performs no rollback.
Use `Root::prepare()` instead when missing parent directories should also be
created and an existing private root may be reused.

`Lease::acquire(&root, wait)` takes the root's single-instance lease. The root
keeps two persistent private anchor files. The owner holds an exclusive lock
on `manager.lock` and a shared lock on `liveness.lock` for the life of the lease.

`Root::leased()` reports whether an owner holds the lease, without creating a
directory or file. A probe briefly takes an exclusive lock on `liveness.lock`
and never locks `manager.lock` on a root this release created or has owned,
so it cannot make a concurrent `Lease::acquire` return `AlreadyRunning`, even
one with zero wait and on a fresh root. The result is advisory. Concurrent
probes can mistake each other for an owner, and an owner can go undetected
while it takes or releases the two locks.

An acquirer that wins exclusion waits for an in-flight probe to release
`liveness.lock`. That wait is outside `wait` and has no deadline: a probing
process suspended while it holds `liveness.lock` keeps the acquirer waiting,
and other acquirers receive `AlreadyRunning`, until the probe resumes or exits.

A root whose `manager.lock` was created by an earlier release of this library
is probed through `manager.lock` until an owner from this release creates
`liveness.lock`, so the older owner reads as leased even after an acquisition
from this release fails against it. Until then, such a probe can hold
`manager.lock` and make a zero-wait acquisition return `AlreadyRunning`. A
probe that chose `manager.lock` before `liveness.lock` existed can still do so
until it finishes, and a client built on an earlier release can do so at any
time, so the guarantee holds only once every probing client uses this release.
After a downgrade, a root with
`liveness.lock` reads as unleased while an older owner holds `manager.lock`.
Any successor still receives `AlreadyRunning` while the older owner holds that
lock.

If `manager.lock` is renamed or replaced while its owner runs, that owner keeps
its shared lock on `liveness.lock`, so `Root::leased()` reports the root as
leased until the owner exits, and connect-or-start waits rather than launching
a successor. The library does not repair replaced anchors; recover with an
explicit `Lease::acquire`.

`Lease::verify()` rechecks the private directory and the identities of both
anchors. Use it before product-owned writes outside the endpoint loop. Later
filesystem operations still run separately from that check.

For a custom driver, `Lease::bind(control)` returns an `Endpoint` borrowing the
lease. `Endpoint::listener() -> &net::Listener` borrows its bound listener.
`Endpoint::path() -> &Path` returns the socket pathname without filesystem I/O:
`manager.sock` for the ordinary lane or `control.sock` for the control lane,
under the selected root. Reading that path does not establish liveness or
transfer cleanup authority; retain the endpoint and lease guards.

`Endpoint::verify()` rechecks its lease and the original socket identity at the
published path. A missing or replaced socket refuses. It performs no connection
or liveness probe and does not make later operations atomic with the check.

The following additional `endpoint` helpers are Windows-only:

| API | Preconditions, effects and ownership |
| --- | --- |
| `check_private_directory(path)` | Validate an existing local private directory without creating it. Missing paths and invalid ownership, permissions or reparse shapes refuse. |
| `private_directory_identity(path)` | Resolve and validate that directory, returning `(local_path, volume, object)` for native identity comparison. It creates nothing and grants no exclusion. |
| `check_private_child_file(&file)` | Validate an opened, regular, single-link local file beneath a directory the caller already checked. Owner-only ACL entries may be inherited. It does not validate the parent or the file's sharing mode. |
| `lock_private_file(path)` | Resolve the parent, create its missing directory chain and create or open the private lock file. Retain the returned `File` for exclusion; contention returns `AlreadyRunning`. Dropping it releases the lock but leaves the file and directories. Failures may also leave created paths. No socket-path length limit applies. |

### Named pipes for other runtimes on Windows

Some runtimes cannot open `AF_UNIX` sockets on Windows. In Node.js,
`net.connect({ path })` opens a named pipe there. To serve such clients, open a
pipe beside the manager's sockets:

```rust,ignore
let mut identity = Identity::new(version, PROTOCOL, capabilities)?;
#[cfg(windows)]
identity.capabilities.push(pipe::CAPABILITY.into());
#[cfg(windows)]
let pipe = pipe::Pipe::open(&root, &identity.manager_id, 88)?;
server::serve(lease, identity, gate, handler, &policy, options)?;
#[cfg(windows)]
drop(pipe);
```

Open it before `serve` and drop it afterwards. Only the current user on the same
computer can open it. The last argument bounds open connections; use at least
`capacity` plus `connection_capacity` (24 and 64 by default), so that clients
receive the server's own `capacity` refusal instead of a closed pipe.

A client reads the manager's identity first, for example through a command of
your product. When it advertises `connection-pipe-v1`, `pipe::address(manager_id)`
is the path to connect to. From there the client speaks the same frames as on
the ordinary socket, including the connection handoff. Nobody can take the
name before the manager does, because the manager ID is random and the pipe
refuses a name that already exists. Read the identity again
before each connection: the address belongs to one manager incarnation.

The pipe copies bytes to the manager's ordinary socket. Admission, limits and
handlers work as usual, with two differences: `endpoint::peer_pid` returns the
manager's own process ID for these clients, and a client cannot close only its
sending side.

### Product-owned sockets

Products with additional private guard or candidate channels can use
`endpoint::connect_local(path, timeout)`. It validates the absolute private
socket path and same-user peer, connects within the supplied budget and starts
no process. It does not acquire a manager lease or interpret readiness.
Wrap that stream in `frame::Deadline::new(&stream, until)` for an exchange whose
partial reads and writes share one absolute deadline. Darwin's buffered final
reply remains readable after peer closure; deadline fallback never permits
unbounded blocking I/O.
Both APIs leave read/write socket timeouts set. After dropping the `Deadline`
wrapper, call `stream.set_read_timeout(None)?` and
`stream.set_write_timeout(None)?` before reusing the stream for blocking owner
or EOF observation. Do not run concurrent I/O through clones while using the
deadline wrapper: socket timeouts are shared state.

## Worker replacement

`worker::Supervisor` retains a domain lease, one active worker and at most one
standby candidate. Its `enter` reservations retain the original worker through
response delivery; `replace` pauses dispatch and waits for permits/holds before
fencing. Adapters supply bounded launch, compatibility, writer fencing,
activation and exact-process cleanup. No host protocol bytes are interpreted.
`Status::active` identifies the retained dispatch slot, not proof of a running
process. In `Reconcile` after retirement or activation failure, it can still
identify the reaped predecessor. Inspect phase and attempt outcome together.
See [the integration guide](worker-replacement.md) for callbacks, limits,
monotonic attempt sequences, commit uncertainty and host disconnect handling.

## Admission and lifetime

Create `Admission`, acquire initial `Hold`s, initialize product state and bind
endpoints before `ready()`. The synchronous driver performs binding and readiness.
Reserve `enter(false)` before preflight, queueing or effects; preserve the permit
through final reply publication. Once decoded, `Permit::observe()` converts a
read-only request to an observer. Observers finish during retirement but do not
renew the idle deadline. An observer cannot create a new hold after closure.

`retire_if_empty()` closes admission and rechecks counts under one short lock.
Busy work reopens admission and emits `DrainRefused`; observers need not be zero
to commit retirement. `retire_if_only_hold(&hold)` atomically permits a product
to retire with exactly its own final hold and no other work; that hold stays
counted until the product drops it. Preparation, a foreign hold and any other
obligation refuse without releasing resources. `drain()` permanently closes new admission for local
reconciliation. External controls use `try_drain()`, which can preempt reversible
preparation but atomically refuses irreversible fencing. The product's
drain callback starts its cleanup; held obligations keep the process alive until
it settles. After closure `Admission::hold()` refuses; a resource that starts
further work, such as a cleanup worker, pins it with `Hold::split()`, which
succeeds while the original hold is alive. `tick(now, policy)` returns true only when all holds and responses
settle. `now` is monotonic elapsed `Duration`, supplied by the runtime.

Read-only controls remain available during drain while work or product holds
remain. Once both settle, new controls are refused with `Draining`; already
admitted replies finish before exit. Continuing control arrivals cannot renew
that final response set or prevent lease release.

`IdleGrace(duration)`, `WhenEmpty` and `Explicit` are example policies. Implement
`ExitPolicy` for other behavior. Its callback runs without the admission lock;
the core rechecks the observed idle epoch before closing. Product state must be
represented by holds, rather than a separately sampled emptiness boolean.

Custom policies implement `exit(idle)` and `next_check(idle)`. The latter returns
the remaining time until another idle evaluation or `None` to wait for activity.
Zero requests immediate evaluation. The driver sleeps until that deadline,
socket activity or an admission notification; `Explicit` has no periodic idle
timer. Live work and holds suppress idle timers. Use `Admission::wake()` after
changing a policy input outside admission; this preserves the idle epoch.

Alternative drivers reserve controls with `Admission::control()` and call
`Permit::classify_control(role)` after validation, before acknowledgement or
effects. Classification atomically applies the role and idle-accounting rules.
They register their standard Rust `Waker` with
`Admission::set_waker` before observing state, call `tick` and
`Admission::next_check`, then await notification or the returned timer. Clear
queued notifications before observation, never after computing the wait.
Changes to permits, holds and shutdown wake outside the admission lock. Detach
the waker with `set_waker(None)` when the driver stops. No async dependency is
required.

The latest 64 payload-free transitions are retained. `events()` consumes them;
overflow drops oldest diagnostics, never obligations. Products decide logging
and persistence. `Snapshot` contains no credentials or request contents.

## Version handoff

For product-coordinated live takeover, see [Build a live manager handover](live-handover.md):
`Admission::quiesce`, `Quiescence::fence`/`commit` and `transfer::Sender`/`Receiver`
are separate opt-in primitives. The version-aware connection below requests natural
retirement.

Commands allowed to start or replace a manager can use
`client::connect_versioned(&root, &launcher, env!("CARGO_PKG_VERSION"), &options)`.
Detection runs when that function connects. Ordinary `connect` remains an
inspection/startup primitive and does not request version retirement.

The running manager's `Identity::build` and the supplied client version must be
complete semantic versions. Comparison uses numeric release and prerelease
precedence: `1.10.0` is newer than `1.9.0`, and `1.0.0` is newer than
`1.0.0-rc.1`. `+build` metadata does not establish upgrade order. Invalid or
unorderable labels return `InvalidVersion` without retirement. Equal or older
clients reuse the running manager and never request a downgrade.

An empty older manager closes admission, completes its replies, removes its
endpoints and releases its lease. The launcher can then start a successor.
If a busy manager advertises `retire-if-older-v1`, it records
`retirement_pending: true`, keeps serving, and retires atomically once work and
holds settle. This bypasses its normal empty grace, never a live hold. Products
must still check the returned identity's protocol and required capabilities.
Stored resources that retain holds continue to pin the old manager until the
product safely releases them; an explicit drain uses normal product cleanup.

The server independently checks the proposed version and exact incarnation
before scheduling retirement. Its version capability is advertised only for a
semantic build label and counts toward the capability limit. A pre-feature
manager uses the existing `retire_if_empty` fallback; a busy one retains its
normal exit policy. A stale launcher that starts another older manager causes
`Incompatible`, rather than another replacement cycle. The same readiness
deadline covers the entire handoff. Custom launcher duration remains product-owned.
Only identity probes and idempotent, incarnation-checked retirement controls are
retried during a handoff. Product requests are never sent or replayed by it.
If a replacement still reports an older release, update the launch registration
or launcher to execute the installed current binary before retrying.

## Controls and extensions

Control decoding is independent of the ordinary protocol and build. Both
endpoints accept control envelopes. The dedicated control endpoint refuses
ordinary envelopes. Built-ins are `identity`, `status`, `retire_if_empty`,
`retire_if_older` and `drain`. Retirement and drain require the exact
`manager_id` observed in identity.

`Handler::identity_details` can attach a bounded, secret-free observation to
the identity reply. Return it promptly without admitting work or taking a
hold. `client::connect_observed` keeps the details and lifecycle from the
successful readiness response so the caller can make its next decision in
one exchange. A peer without details yields JSON null.

`Handler::extensions()` advertises accepted control actions; `control()` handles
them. Declare each required capability in `Identity::capabilities` and in the
request's `requires` list. Unknown actions, wrong versions, missing capabilities
and stale target incarnations are refused before admission. Extensions receive
their role from `Handler::control_role(&Control)`; its default is
`core::ControlRole::Work`. Choose `Inspection` for read-only actions: they do
not renew idle grace, cannot veto retirement, and `permit.hold()` returns
`Error::ReadOnly`. Choose `Cleanup` for operations that settle existing resources
during drain. Cleanup retains a work reservation through the reply and can
transfer slow cleanup into a hold. Ordinary work is refused during drain.
Cleanup is refused once existing work and holds settle, even if an earlier
observer is still awaiting classification. Products must validate exact cleanup
authority and prevent unrelated new work. All callbacks must return promptly;
product workers perform slow cleanup so controls remain responsive.
`blockers()` returns a bounded secret-free summary. Use paginated extension
actions for large inventories; freshness and exact authority checks belong to
the product. Identity and status metadata must never contain secrets.

`client::upgrade` asks an observed manager to retire atomically. `Retired` permits
waiting for endpoint closure and starting a successor; `Busy` includes identity,
compatibility and product blockers. It never kills or implicitly drains busy work.
If replacement races that probe, it returns `Error::StaleManager`. Inspect again
and reconsider the upgrade before targeting the current incarnation; the helper
does not automatically retire the replacement. Low-level `client::control`
preserves the raw `Code::StaleManager` refusal reply.
Use `client::control_before` to share one absolute deadline across the
connection and both reply frames while retaining each frame's I/O limit.
For an automatic release comparison and complete replacement wait, use
`connect_versioned` rather than this immediate manual retirement primitive.

## Long-lived connections

Use `client::open(&root, &request, &options)` for a duplex stream or a persistent
client-presence channel. It never starts a manager. The handshake requires
`connection-handoff-v1` and returns `(Reply, net::Stream)` after consuming exactly
the admission and result frames. The stream is blocking with transport timeouts
cleared; set application deadlines or transfer it to your runtime. A product
error or oversized reply returns `Error::HandoffRefused` containing the reply.
Transport loss remains `OutcomeUnknown`; reconnecting does not authorize replay.

Implement `Handler::open` to return `connection::Handoff::new(reply, receiver)`.
The receiver gets a `connection::Connection` only after the final reply write
succeeds. It must enqueue or transfer that connection promptly; running the
session inline occupies the handshake worker. The library creates no session
threads. Prepared resources should use captured RAII guards so failed replies
clean them up without invoking the receiver. Never write product stream bytes
through `Context::stream` during the handshake.

Borrow `Connection::stream()` for I/O. Use `into_parts()` to obtain a
`net::Stream` and `connection::Guard` for an async adapter. Retain that guard
through all socket copies and resource cleanup, including after EOF. Dropping
it releases the lifetime hold and connection slot. The product owns subsequent
framing, cancellation and EOF semantics.

`server::Options::connection_capacity` defaults to 64 and counts prepared plus
transferred connections through cleanup. Zero disables handoff and its
capability. Exhaustion returns `Capacity` before `Handler::open`. Transferred
connections free ordinary lane capacity; status reports occupied connection
slots, including preparations, as `connections.transferred`. Their holds keep
retirement busy.
The product's drain callback must close or clean up these sessions. Coordinate
the receiver with drain state: a handoff admitted before drain may finish
after that callback, and its receiver must then clean up immediately.

## Request and owner recovery

`client::connect` with a launcher waits through a draining manager within the
readiness budget and starts a successor after lease release. Without a launcher,
inspection reports `Draining` immediately. A timeout does not kill live work.
With a launcher, dropped identity replies and per-frame identity timeouts retry
within the overall readiness budget. Activation waits for the old lease holder
to release exclusion, even when its endpoints have already closed.
Each readiness wait invokes the launcher at most once. A child that has not
locked its lease yet is still starting; the client waits instead of spawning
duplicates. If readiness expires, a caller can initiate a new connection attempt.
When the process a `Spawn` launcher started exits unsuccessfully and no other
process holds the lease, the wait returns `Exited` with its exit status at
once instead of waiting out readiness; read the product's log for the cause.
A child that fails after losing the lease to a live holder keeps the wait
going, so a losing helper may exit with its own failing code. A custom
`Launcher` gets the same reporting by overriding `launch` to return
`Launched::reaped(handle)` for the child it started.

`recovery::call(root, launcher, request, transport, recovery_options, reconcile)`
connects, verifies protocol/capabilities and sends a request. Set positive
`recovery::Options::attempts` and `timeout` to bound sends and elapsed I/O time.
Definite non-admission failures can reconnect. An ambiguous send reconnects and
calls `reconcile` with the unchanged request and ready manager identity before
any replay. Return `Decision::Recovered(reply)` for a final durable result,
`Replay` only when durable deduplication or proven non-execution makes it safe,
or `Unknown` to preserve `OutcomeUnknown`. The last send can still be reconciled
without permitting an extra send. Reconciliation and launch callbacks own their
execution deadlines. The library never infers mutation replay safety from a
dead process, a missing acknowledgement or an empty journal lookup alone.
A definite refusal of a later replay cannot resolve an earlier uncertain send;
recovery preserves `OutcomeUnknown` with the original request ID. Refusals before
any ambiguity retain their normal reply or error.

`owner::Connection::new(stream, hold)` attaches a resource
hold to a dedicated silent same-user connection. The product must arrange for
the owning process to retain the other endpoint, bound these channels and drive
`wait(timeout)` on its runtime. Do not share the read side with request framing. A timeout
returns false; EOF, including after owner death, returns true. Unexpected data
or a socket failure returns an error. The hold remains live after EOF: clean up
the resource before dropping the connection, and retain it if cleanup is
uncertain. EOF requires every copy of the peer endpoint to close. On Windows a
terminated owner's endpoint can report a reset instead of EOF; `wait` returns
true for both.

On Windows, `net::wait_peer_closed(&stream, timeout)` provides that silent-peer
check without retaining a resource hold or latching the result. The caller must
own the only reader after the handshake. It consumes no bytes and changes no
socket settings. EOF or reset returns true; unexpected data returns `Envelope`;
other socket failures remain errors. For both this helper and
`owner::Connection::wait`, false means closure was not observed and may return
before the timeout after a spurious readiness wake. It does not prove that the
full timeout elapsed or that the peer remains alive after the observation.

## Explicit force-stop

`server::Options::allow_force_stop` defaults to false. Enable it only when the
product can safely recover from a manager crash before successor readiness.
When enabled, identity advertises `force-stop-v1`. Send control-v1 action
`force_stop` with the observed exact `manager_id`, null arguments and required
capability `force-stop-v1`. Disabled support and stale targets refuse without
termination.

After admission the server attempts the bounded final result `{"stopping":true}`
then exits the **entire process** with code 75. It skips destructors, worker
joins, hold settlement and product cleanup even if the result is lost. The
kernel releases the lease; a successor acquires it before replacing stale
owned sockets and performing product crash recovery. It does not stop external
workers. Drain, deadlines, version replacement and request recovery never
force-stop automatically. If controls cannot respond, this library does not
signal a PID or bypass the live lease.

## Bounds

| Setting | Default | Meaning |
| --- | --- | --- |
| `server::Options::workers` | 8 | Ordinary workers |
| `capacity` | 24 | Active plus queued ordinary connections |
| `control_workers` | 1 | Reserved control workers |
| `control_capacity` | 9 | Active plus queued control connections |
| `connection_capacity` | 64 | Prepared plus product-owned connections through cleanup; zero disables handoff |
| `frame_limit` | 1 MiB | Reply payload size and default request payload size, excluding the four-byte prefix |
| `io_timeout` | 3 seconds | Total frame-read deadline from worker pickup; bounded response writes |
| `client::Options::readiness` | 15 seconds | Overall probe budget, shared by connection, writes, admission and identity replies |
| `io` | 3 seconds | Per-frame read/write deadline, including prefix and body; readiness probes use the earlier overall deadline |

Server capacities must be at least their positive worker counts and at most
65,536. Frame limits are 1,024 through `u32::MAX`. Timeouts must be nonzero.
Use `server::serve_with_request_limit` when requests need a different byte
budget from replies.
All limits refuse explicitly. There is no truncation. Products enforce their own
handler and operation deadlines and separately bound retained owner channels.
Refusals on the accept thread use an absolute write budget of at most 20 ms,
capped by a shorter `io_timeout`, so backpressure cannot consume a worker's full
reply budget on that thread. Worker replies retain their configured I/O budget.
On Windows, after a refusal write, input draining lasts at most 20 ms and is
also capped by the remaining write budget, so a client that stays open does not
occupy the worker for another frame-read budget.
Unix closes after the refusal write without waiting for the client to close.
Waiting in a bounded worker queue does not spend the server's frame-read budget.
Clients still bound their own acknowledgement wait with `io`; that wait includes
queueing. Set client budgets for the calls and queue waits the product supports.

## Launch and errors

### Owned Windows application trees

`launch::spawn_owned_command` starts a standard `Command` in a private
kill-on-close job assigned at process creation. It returns the root `Child`
and an `OwnedJob` guard. Retain the guard for as long as the command and its
descendants may run. This API uses the standard library's command lookup,
environment and standard streams. It needs the `owned-command` Cargo feature
and a nightly toolchain, because the standard library's process attributes are
unstable:

```sh
cargo add canonic-supervisor-kit --features owned-command
```

The two launches below need neither. Use them on stable Rust when you can supply
an absolute executable and a complete environment.

`launch::spawn_owned_pipe_tree` and `launch::spawn_owned_stdio_tree` are
Windows-only launches returning `launch::OwnedTree`. Supply a `Command` with an
absolute executable, literal arguments, the intended working directory and a
complete explicit environment. The command's stdio configuration is ignored.
The launch does not inherit unspecified environment variables or establish
application readiness.

`spawn_owned_pipe_tree(command, read, write, pipe_argument)` duplicates the two
borrowed application handles into an isolated inheritance parent and starts the
child with NUL standard streams. The callback receives the actual inherited
handle values and returns one argument in the child's protocol. The caller's
original handles remain open: close its copies of child-side pipe ends after
launch, or those copies can prevent EOF. Retain the opposite ends for caller I/O.

`spawn_owned_stdio_tree(command, [stdin, stdout, stderr])` uses the three supplied
borrowed handles as the child's standard streams. The caller likewise owns and
closes its original copies according to its pipe protocol. Launch errors clean
up the library's helper and duplicates; they do not close caller-owned handles.

Both launches assign a private, non-breakaway, kill-on-close job at process
creation. Retain `OwnedTree` through the application's lifetime. Dropping it
closes the job and terminates remaining members. `id`, `exited` and `try_wait`
describe the retained root process; `active_processes` and `empty` describe the
whole job, whose descendants may outlive that root. `terminate` requests
termination of this job only; observe completion separately. These launches
differ from `contain_worker`, which contains the current worker, and from
`Spawn`, which starts a detached manager.

### Detached managers and registered activation

`Spawn` clears the environment, installs only explicit pairs, sets null stdin,
uses the product's log and directory, and creates a new session/process group.
On Windows it also passes the client's `SystemRoot` unless the pairs set it,
because sockets cannot start without it. Windows on Arm itself adds
`PROCESSOR_ARCHITECTURE` to every new process. The manager runs without a console, in
a new process group, and outside the client's job object when that job allows
breakaway; a job that forbids breakaway keeps the manager inside it, so closing
that job ends the manager.
The manager inherits only null stdin and the selected log. Other descriptors
and handles the client holds, including a pipe it inherited from its own
caller, close when the client exits, independently of the manager. To give a
manager an open resource, send it over a [live handover](live-handover.md)
session. On Linux before 5.11, and on macOS when the client has 1,024 or more
descriptors open, the manager can still inherit descriptors numbered at or above
the client's open-file limit, or 65,536 if that is lower.
On Windows, arguments retain Windows CRT quoting,
and the explicit environment is encoded as a case-insensitively sorted Unicode
block. Embedded NULs and invalid environment names are refused before launch.
The client reaps it on a dedicated thread while alive; `start_reaped()` returns
the join handle when the caller needs its exit result. An OS registration owns
the manager when `Service` activates it; registration/removal stay with the
product. The registration supplies the manager's environment; none of the
client's variables reach it. On Linux, activation reaches your systemd user
manager through `/run/user/<uid>`; implement `Launcher` yourself if that
manager uses another runtime directory.

`Service` has `Launchd(String)`, `Systemd(String)` and `ScheduledTask(String)`
variants. Activating a variant on a different platform returns `Unsupported`.

Windows `Service::ScheduledTask` activates an existing task using
`SystemRoot/System32/schtasks.exe`. It requires an absolute `SystemRoot`;
missing, empty or relative values return `Options`. Task names beginning with
`-` or `/` also return `Options`.

`Absent`, `Starting`, `Exited`, `Draining`, `Capacity` and `Incompatible` are
distinct. `Starting` means readiness is unconfirmed or an authorized startup
wait expired; `Exited` means the process that wait launched failed first.
On macOS it also covers a refused leased endpoint: the OS uses the same error
for a full backlog and a stale/closed listener, so those cases cannot be safely
distinguished. On Windows a full listener queue refuses at once and is reported
as `Capacity`. Interrupted kernel connection polls retry on the same socket
within the original deadline.
Local frame rejection writes nothing. A complete refusal is definite
non-admission. After any potentially partial send, lost admission or result
produces `OutcomeUnknown(request_id)`; inspect the product's durable outcome.
Malformed JSON and selected-envelope decode failures receive a bounded
`Code::Invalid` refusal attempt before closure, with no product callback.
The refusal preserves a valid bounded request ID when available and uses an
empty ID otherwise. After any refusal the Windows server ends its side of the
connection and reads what the client already sent until the client closes,
for at most 20 ms within the refusal's write budget; on Windows, closing with
unread request bytes would reset the connection and discard the refusal. A lost refusal
remains ambiguous to the caller. Unix closes after the refusal write without
draining input.
Never infer non-admission just because an acknowledgement was not received.
One-shot calls never replay. Explicit recovery requires the product decision
described above. Products allocate stable IDs and deduplicate durable mutations
by ID and content.

`client::submit(&root, &request, &options)` sends the same one-shot request and
returns an `Admitted` value once the acknowledgement arrives, so a caller can
wait for the result on one thread and give up on another. `Admitted::result`
reads the result frame within `options.io`. Use `result_with_timeout` to set a
separate result timeout, or pass `None` to wait until the result or socket
closure. `Admitted::abandon_handle` returns
an `Abandon` whose `abandon()` closes the connection in both directions: a
pending `result` returns `OutcomeUnknown(request_id)`, and the manager's handler
can observe the closed peer through `Context::stream`. Abandoning withdraws
nothing the handler already did; deciding what an abandoned request leaves
undone belongs to the product. A complete refusal from `submit` keeps its typed
error (`Draining`, `Starting`, `Incompatible`, `Capacity`, `InvalidVersion`);
any other refusal returns `Refused` with the reply.

```rust
use canonic_supervisor_kit::client;

let admitted = client::submit(&root, &request, &options)?;
let abandon = admitted.abandon_handle()?;
// Another thread calls abandon.abandon() if the caller stops waiting.
let reply = admitted.result();
```

`Lease::acquire` returns `AlreadyRunning` when its bounded wait expires. It does
not read a PID or delete lock anchors. An endpoint borrows its lease. Call
`Endpoint::unlink` to observe cleanup errors; drop also attempts identity-checked
cleanup. Preserve errors for diagnostics without using them as cleanup authority.
