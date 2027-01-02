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
- `exposes_secret` defaults to false. Return true when a result contains a
  secret your host used in this run. The runner then fails the step and drops
  the result, so no later step, agent or output can read it. Look inside each
  text, number and field name of the result. A script can still change a secret
  beyond recognition, so give secrets only to programs you trust. Failure
  messages aren't checked, and later steps can read one after
  `on_error: continue`, so leave secrets out of them.

## Choose adapters

The runner enables no adapters by default. Each feature below works on
either crate. On `canonic-workflow-kit` it also enables `runner`.

| Feature | What it handles | What your host supplies |
| --- | --- | --- |
| `programs` | Command and script arguments, temporary wrappers, stdin, process cancellation, result decoding | A private run root, admitted source snapshots and a Driver Kit launch prepared for the reviewed argv |
| `drivers` | Browser, device and terminal operation names, typed arguments and selectors | Session ownership, driver actions and artifact policy |
| `connections` | HTTP requests and MCP tool calls through Connection Kit, including operation checks and safe errors | Explicitly allowed account bindings, a credential store and output policy |
| `agents` | A fresh tool-free Claude Code conversation through Agent Kit with one correction inside the original deadline | A trusted executable and account, admitted model and Workflow Kit exchange |

Treat successful results as potentially sensitive. Limit what the host
records, displays or passes to another step.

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
