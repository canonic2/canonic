# Process Kit documentation

`canonic-process-kit` gives many short-lived commands one per-user process that
retains shared live state. Your application decides what that state means and
when it can be released.

## Get started

- [Quick start](getting-started.md) builds a program with a manager and a client
  that sends it a request.

## Guides

- [Serve draining generations](draining-generations.md) keeps new independent
  work and origin-bound continuations on their respective processes.
- [Build a live manager handover](live-handover.md) shows how an update can
  preserve running resources. It covers admission fences, standby copies,
  platform boundaries and application-owned commit and recovery.
- [Replace workers behind a stable frontend](worker-replacement.md) shows how a
  host connection can outlive implementation updates. It covers dispatch
  reservations, process-adapter callbacks, bounded deferral and shutdown.

## Reference

- [API reference](reference.md) covers admission transfers, control extensions,
  launch choices, limits and failure handling.
