# Supervisor Kit documentation

`canonic-supervisor-kit` supervises local applications and lets short-lived
commands share one per-user process. Your application decides which resources
keep the process alive.

## Get started

- [Quick start](getting-started.md) builds a program with a manager and a client
  that sends it a request.

## Guides

- [Manage applications](applications.md) covers readiness, recovery, background
  operation, socket activation, shared work and dependencies.

- [Serve draining generations](draining-generations.md) keeps new independent
  work and origin-bound continuations on their respective processes.
- [Build a live manager handover](live-handover.md) shows how an update can
  preserve running resources. It covers admission fences, standby copies,
  platform boundaries and application-owned commit and recovery.
- [Rejoin an application after its worker restarts](rejoin.md) keeps an
  application's native handle in a helper process, so a crashed worker's
  successor regains control. It also specifies the protocol for helpers in
  other languages.
- [Replace workers behind a stable frontend](worker-replacement.md) shows how a
  host connection can outlive implementation updates. It covers dispatch
  reservations, process-adapter callbacks, bounded deferral and shutdown.

## Reference

- [API reference](reference.md) covers admission transfers, control extensions,
  launch choices, limits and failure handling.
