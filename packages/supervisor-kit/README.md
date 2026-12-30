# Supervisor Kit

Manage local services and graphical applications from Rust. Share a background
manager across clients, or [supervise a program directly](docs/applications.md)
with readiness checks, recovery, private data and coordinated shutdown.

`canonic-supervisor-kit` is a Rust library for applications whose commands need to
share long-lived work. It provides private local IPC, single-instance leases,
explicit startup, request admission and coordinated shutdown. Your application
supplies the request handler and decides which resources keep the manager alive.

## Add the library

The crate name is `canonic-supervisor-kit`. Supervisor Kit supports
macOS, Linux and Windows 10 version 1803 or later, and requires Rust 1.102 or
newer. Until Rust 1.102 reaches the stable channel, build with a nightly
toolchain; `nightly-2026-11-09` is known to work on every supported platform.

On Windows, the optional `owned-command` feature uses an unstable
standard-library API, so it needs nightly whatever the Rust version. Everything
else in the library uses stable APIs.

Add the library and `serde_json`, which carries request and reply bodies in the
manager/client example:

```sh
cargo add canonic-supervisor-kit serde_json
```

## Start a manager and client

Follow the [quick start](docs/getting-started.md) to build a program
with an internal manager mode and an ordinary client mode. The example starts
an absent manager explicitly, sends an echo request and prints
`{"echo":"hello"}`. The manager exits after its empty grace period.

Inspection can connect without starting or preparing a manager. Clients that
may start work choose a launch path explicitly. For work that outlives a reply,
keep a resource hold until cleanup finishes so shutdown waits for it.

## Lifecycle and recovery

The admission core performs no I/O and accepts your clock. The synchronous
driver uses standard threads, without an async runtime or periodic idle poll.

Version-aware clients can replace an empty older manager; a busy older manager
retires after its work settles. Optional recovery supports owner-death detection,
stable-ID replay and explicit force-stop. Your product still owns durable
request-ID reconciliation and the meaning of a completed operation.

For live takeover, [build a planned handover](docs/live-handover.md) with reversible
admission quiescence, irreversible fencing and bounded file/socket copies. Your
application coordinates durable ownership and adoption; automatic version retirement
does not migrate running work.

When an application's native handle cannot move between processes,
[keep it in a helper](docs/rejoin.md). A worker that restarts after a crash can
then regain control of the same application. This needs the `rejoin` feature.

To keep a host connection open across implementation updates,
[replace workers behind a stable frontend](docs/worker-replacement.md).
The generic supervisor handles between-call cutover and retained obligations;
your adapters supply process control, protocol compatibility and owner-loss cleanup.

For concurrent application implementations, use [draining generations](docs/draining-generations.md).
New work selects the successor while existing calls and resource holds retain
their source. Shared writer ownership remains a product responsibility.

## Documentation

- [Managed applications](docs/applications.md) covers program launch, monitoring,
  reattachment and queues.
- [Quick start](docs/getting-started.md) builds a complete manager and client.
- [API reference](docs/reference.md) covers request handling, resource holds,
  control lanes, version handoff and recovery.

The [full guide index](docs/README.md) groups all the guides.

## Development

See [Development](DEVELOPMENT.md) for individual checks and fixture
ownership. Tests and socket fixtures use their own temporary roots.

## License

Supervisor Kit is subject to the [Canonic Proprietary License](LICENSE).
Third-party components retain their own licenses and notices.
