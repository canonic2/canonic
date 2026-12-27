# Ask the user to confirm

This guide covers the initialization-based protocol. The opt-in modern path
uses [consumer-owned confirmation retries](skills.md#modern-confirmation-retries).

Some actions need the person using the host, not the agent, to agree. A
handler returns `Outcome::Confirm`; the host shows the message as a form with
Accept and Decline, which the user can also dismiss. Your continuation receives
the reported outcome.

```rust,ignore
use canonic_mcp_kit::{Decision, stdio::{Confirm, Outcome}};

fn call(&self, request: Request, context: &Context) -> Outcome {
    let plan = self.prepare_removal(&request); // nothing changes yet
    Outcome::Confirm(Confirm::new(
        format!("Remove the Acme service {} and its data?", plan.service),
        move |decision, context| match decision {
            Decision::Accepted => plan.apply(context), // recheck the plan, then act
            Decision::Declined | Decision::Cancelled => declined("The service was kept."),
            Decision::Unavailable => declined(
                "This host cannot ask for confirmation. Ask the user to run the removal in a terminal.",
            ),
        },
    ))
}
```

## What to rely on

- Only `Decision::Accepted` means the host reported that its user accepted.
  Treat everything else as no.
- `Declined` means an explicit refusal; `Cancelled` means the user dismissed
  the form without deciding. A host reply with a missing or unknown action
  yields `Unavailable`, so offer an alternative such as running the command
  in a terminal. Malformed modern confirmation retries instead return an
  invalid-params error.
- The host must declare form elicitation. Otherwise the continuation runs
  with `Unavailable` and no form is shown. Tell the agent what the user can do instead.
- While another legacy question is pending, the driver returns RPC error
  `-32000` with `data.code: "human_input_busy"` and its originating `requestId`.
  Answer that question or cancel its request with `notifications/cancelled`,
  then retry. The competing continuation does not run and the original stays live.
  Independent runtimes can inspect `Session::pending_question()` to distinguish
  a busy slot from unsupported input.
- If the encoded form exceeds `Options::max_output_bytes`, no form is sent
  and the continuation receives `Unavailable`.
- The worker is free while the user decides. The question has no response
  deadline while the request and connection remain live. Human waiting pauses
  the active request budget; the continuation receives only the time left.
- By default the request holds its key during the question. Callers can opt
  into releasing it while the question is pending. Recheck the proposal and
  permissions when the continuation runs. See [stdio keys](stdio.md#keys).
- The continuation never runs when the request is cancelled or the host
  disconnects. Late or duplicate answers are ignored.
- A continuation cannot ask a second time.

The library does not authenticate the user or the host. A confirmation is the
host's report of its user's choice; your server decides whether that is
enough for the action.

## Let configuration choose which tools ask

Give each tool a built-in approval, then apply the settings your server's own
configuration file holds when it starts. The driver asks before running a tool
that asks; your handler never sees a call the user did not accept.

```rust,ignore
use canonic_mcp_kit::{Approval, Catalog, Tool, ToolApproval};

let catalog = Catalog::new(vec![
    Tool::new("acme_status", "Show status", schema.clone()),
    Tool::new("acme_deploy", "Deploy", schema.clone()).with_approval(ToolApproval::Ask),
    Tool::new("acme_remove", "Remove", schema.clone()).with_approval(ToolApproval::Review),
    Tool::new("acme_setup", "Set up", schema).with_approval(ToolApproval::Required),
])?
// From `approvals: {acme_status: ask, acme_remove: allow}` in your configuration.
.with_approvals([("acme_status", Approval::Ask), ("acme_remove", Approval::Allow)])?;
```

| Built-in approval | Who asks | `ask` | `allow` |
| --- | --- | --- | --- |
| `Allow` (default) | nobody | the driver asks | runs without asking |
| `Ask` | the driver | the driver asks | runs without asking |
| `Review` | your handler, with its own review | your handler asks | your handler skips its review |
| `Required` | your handler, always | your handler asks | refused |

`Catalog::asks(name)` tells a `Review` handler whether to ask. A setting that
names an unknown tool, or allows a `Required` one, is refused, so a typo fails
at startup instead of silently changing nothing.

The driver's question names the tool and shows its arguments. It uses a legacy
confirmation or a modern input-required round, whichever the call uses. A
modern retry repeats the call with its `requestState` and the user's answer.
Each state is single use, bound to the tool, arguments and client, and lost
when the connection ends. A client without form elicitation gets an error
result and nothing runs. That result says the configuration can let the tool
run without asking.

If an approved handler requests another round, give each open call a unique
state using `pending::state`. This also applies to state-only retries. A
collision or full store returns an internal error after the handler ran.
Check the effects of the call before attempting it again.

Servers with their own transport build the same behavior from `approval::message`,
`approval::refused`, `Approvals::check` and `Catalog::driver_asks`. Check
`Approvals::keep_continuation` before publishing the handler's interim result.

Client capability declarations do not prove that the prompt is visible. The
driver relies on the live pending request and connection, and stops waiting on
explicit cancellation or disconnect. A host may impose its own deadline;
report that boundary and offer a fresh review when needed. Before effects,
revalidate the exact proposal and current permissions. If it materially changed,
obtain a new decision rather than applying the old answer to different work.
