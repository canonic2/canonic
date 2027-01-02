# Run a workflow with Tokio

Enable the `runner` feature of `canonic-workflow-kit` for a Tokio execution
loop, or use `canonic-workflow-kit-runner` directly. The [engine](host.md)
also works on its own, without Tokio or platform drivers.

## Admit the workflow

Parse the workflow, check every target and capability against your policy,
and snapshot the files it needs. Resolve accounts and resources yourself.
A workflow's `permissions` can narrow what you allow. They cannot grant it.
Pass the effective grants and input values to `Workflow::start`.

## Connect the host

Implement `Host` for a single execution. The caller retains the host and
the runner until all resources have settled.

```rust
use canonic_workflow_kit::{Capability, Map, Value, Workflow};
use canonic_workflow_kit::runner::{Host, Outcome, Runner};
use std::collections::BTreeSet;

async fn execute<H: Host>(
    plan: &Workflow,
    inputs: Map<String, Value>,
    grants: &BTreeSet<Capability>,
    host: &mut H,
) -> Result<Outcome, Box<dyn std::error::Error>>
where
    H::Error: std::error::Error + 'static,
{
    let run = plan.start(inputs, grants)?;
    let mut runner = Runner::default();
    Ok(runner.run(run, host).await?)
}
```

- `exclusive` defaults to true. The runner settles earlier jobs before
  dispatching an action that shares files, a page or a device. Return false
  for independent actions that can run together.
- `dispatch` receives a resolved action, an absolute deadline and a
  cancellation signal. Check the current grant before performing an effect.
  Return `Work::Complete` for an immediate receipt. For independent work
  return `Work::Pending` with an owned future. The runner polls these
  futures together and matches completions to tickets.
- `finish` collects output, checks isolation findings and supplies the
  receipt for a pending job. Use `FailureKind::Unknown` when an effect may
  have occurred. Only a known transient failure permits automatic retry.
  Override `cancelled` to attach a stopped sibling's output to the
  transcript without replacing evidence for the failed step.
- A live approval has no step deadline. Return `Completion::Approved` only
  after the required user decision. To end a test at that boundary, record
  the question and return `Work::Stop`. The caller receives `Outcome::Stopped`.
  A completed run returns `Outcome::Complete` with its typed outputs.

## Choose adapters

The runner enables no adapters by default. Each feature below works on
either crate. On `canonic-workflow-kit` it also enables `runner`.

| Feature | What it handles | What your host supplies |
| --- | --- | --- |
| `programs` | Command and script arguments, temporary wrappers, stdin, process cancellation, result decoding | A private run root, admitted source snapshots and a Driver Kit launch prepared for the reviewed argv |
| `drivers` | Browser, device and terminal operation names, typed arguments and selectors | Session ownership, driver actions and artifact policy |
| `connections` | HTTP requests and MCP tool calls through Connection Kit, plus named API operations including operation checks and safe errors | Explicitly allowed account bindings, a credential store and output policy |
| `agents` | Isolated Claude Code or Agent Kit Messages with explicit tools, skills and a single correction | A trusted executable and account, admitted model and Workflow Kit exchange |
| `credentials` | Check a Connection Kit delegated value grant against a declared `secret_env` input | Principal, approved launch recipient, deadline and trusted input callback |
| `desktop` | Validate semantic commands and run them against Driver Kit | Approved desktop session on a bounded worker and private screenshot sink |
| `durable` | Store per-operation claims, receipts, approvals and timers in Agent Kit | Private store, clock, approved snapshots and result retention |

Treat successful results as potentially sensitive. Limit what the host
records, displays or passes to another step.

## Bind a managed agent

Use `agents::Sources` at admission to pin files. A `provider::Grant` fixes the
harness, model, output budget, maximum tool calls, tool schemas and skill text.
Bind each definition before execution. Implement `provider::Harness` for your
trusted transport and handlers. Validate each tool input and its resource
permissions in the handler. The runner checks names, call IDs and turn limits.
A correction cannot call tools. An error after a tool started has an unknown
outcome and must be reconciled.

## Recover a delivery

Use `durable::Admission` with a revision identifying the exact workflow,
engine version, imports, external files, input policy and grants. Reserve names
starting with `_steps/`. Keep a private store per authorization scope. Call
`Admission::deliver` with a stable ID for manual requests, authenticated events
and webhooks. For schedules evaluate `schedule::Cron` over real minutes in
the chosen time zone and pass the matching `Minute`. Persist the cursor after
admission. The scheduler chooses the lookback window and repeated-hour policy.

Hold an exclusive worker lease. Call `Admission::resume` with the returned
delivery or a parent returned by `Admission::pending` after startup. Reuse `Session::advance` after
each transition. Recovery replays computation from the approved revision in
dispatch order, serializing effects even in parallel blocks. Execute only `Next::Effect`, with
the returned timeout and `claim.operation_id()` as the downstream idempotency
key. Call `settle` with its receipt. For `Reconcile`, look up the prior effect
before recording its outcome. For `Sleep`, wake at the recorded time. For
`Approval`, authenticate the decision and signal the returned run's `effect` step.
Only `End` is terminal. Restore required external sessions separately before
continuing or stop if their identity cannot be established.

Journal receipts above 15 MiB fail the run. Use artifact references for large
results. The store keeps both parent and child records. Limit its lifetime to the
required recovery and deduplication window. Never prune receipts of active runs.
The journal contains inputs and intermediate results. Exclude secrets and keep
it private. The summary callback controls the parent result. For live runs,
`Host::observe` receives ticket, source line, elapsed time and dispatch or
receipt status without inputs or results. Use `artifacts::capture` with a
shared byte budget before redacting and publishing files.

## Stop a run

Pending work must listen for cancellation, stop its resources and return
its final evidence. The runner drains these jobs on failure or stop. A host
error during cleanup cannot replace the first failure. Make inline
operations safe to drop when their deadline expires.

For an outer timeout keep the runner outside the timed future. Use
`runner.drive` inside it, save the outcome and always call `runner.cancel`
outside the timeout. This preserves the original failure when cleanup
takes longer than the remaining budget. Return HTTP calls as pending work
so that cancellation can stop a queued request and join a request already
in flight. A pending approval holds no exclusive resources. Each runner drives one execution.
