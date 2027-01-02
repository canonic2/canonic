# Embed the workflow engine

A run is a state machine. The host chooses what it can do, performs I/O
and reports outcomes. The same compiled workflow can start many independent
runs with different inputs and permissions.

## Execute a plan

```rust
use canonic_workflow_kit::{Action, Capability, Completion, Event, Map, Value, Workflow};

fn check() -> Result<Value, Box<dyn std::error::Error>> {
    let plan = Workflow::parse("version: 1\nsteps: [{id: ask, review: Check}]\n")?;
    let grants = [Capability::Review].into();
    let mut run = plan.start(Map::new(), &grants)?;
    let Event::Dispatch(request) = run.poll(0)? else {
        return Err("expected a question".into());
    };
    let Action::Review(question) = request.action else {
        return Err("unexpected action".into());
    };
    assert_eq!(question, "Check");
    run.complete(request.ticket, 1, Completion::Success(Value::Null))?;
    match run.poll(1)? {
        Event::Complete(output) => Ok(output),
        Event::Failed(error) => Err(error.into()),
        _ => Err("expected a final result".into()),
    }
}
```

1. Call `Workflow::parse` on one document. A parse error has a one-based
   line. Read `inputs()`, `tags()` and `triggers()` for presentation. Pass
   typed JSON inputs or use `arguments()` to convert CLI strings. Non-string
   input types take JSON. The engine checks default values and required names.
2. Choose grants independently. Check `required()` against the host's
   policy. Validate `targets()`, including operations in unselected branches.
   For drivers, `DriverArguments::sample` preserves literal fields while
   you supply valid examples for computed ones. An entirely computed object
   has no sample. Check the actual arguments again before acting.
   Bind declared connections, secrets, logins and fixtures. Resolve file
   references under an authorized root and retain the checked content.
3. Start the run. Use milliseconds from one monotonic clock throughout.
   Poll until `Waiting` or a terminal event. A dispatch includes a unique
   ticket within this run, source line, step ID and attempt. Timed actions
   carry an absolute `deadline_ms` in that clock. Enforce it during I/O.
4. Complete each ticket once. Multiple branches may be outstanding at
   once. Match each reply by run and ticket. On `Waiting`, poll again when a
   reply arrives or the optional `until_ms` is reached, whichever comes
   first. With no timer, wait for an answer or cancellation. The host can
   serialize requests for shared targets. Timed actions keep their deadlines.
5. `Complete` contains the output. `Failed` includes the failing step, line
   and failure category. Stop and clean up outstanding work on failure or
   cancellation. `cancel()` ends dispatch. `outstanding()` lists tickets whose
   effects the host still owns.

## Choose grants

Actions use their names as capabilities. `mcp_start` and `mcp_request` use
`mcp`. Starting a local server or terminal, or overriding the default
interpreter, also requires `run`. Fixture declarations require `fixture` and
a secret binding requires `secrets`. Verify executable identity, file access
and individual driver operations separately. The YAML file cannot supply
permission to sign into an account.

`browser: sign_in` requires `sign_in` as well as `browser`. Look up every name
in `logins()` before the run starts, and stop with a message that says how to
add a missing one. Take the site, the form and the password from your own
settings, never from the workflow. Enter the password only on that site, and
keep it out of arguments, results, errors and evidence.

An approval has no deadline. Park the question while its owner is live.
Pause the waiting branch's execution budget and keep independent work
running. Cancel the request if its session ends. Before returning
`Completion::Approved`, recheck the identity, permissions and exact proposal.
Ask again if the proposal changed. A boolean success cannot authorize it.
A host without a live approval mechanism can report a question and end
its run.
The library holds state in memory. It does not persist resumable checkpoints.

Use `FailureKind::Transient` only with evidence the action did not take
effect. A disconnected client after a possible write yields `Unknown`.
`Failed` describes a known outcome such as a rejected request. Return
short diagnostics that leave out credentials and response bodies. Dispatched
arguments and outputs can contain private data. Redact evidence in the host.

## Run scripts

Use `script::Prepared::new` with the language, literal source, input object
and a fresh nonce. The prepared file uses `.cjs`, `.py` or `.sh`. Write it
privately and invoke the authorized interpreter with that file as one
argument. Pipe `stdin` separately. Collect bounded stdout and stderr.
After a successful exit, `decode` separates a JSON return value from
ordinary stdout. Remove the file on all exit paths.

- Node uses CommonJS and calls `main(input)` or `module.exports.main(input)`.
  It awaits a returned promise.
- Python calls `main(**input)` and awaits a coroutine.
- Shell reads the input object as JSON on stdin and returns UTF-8 stdout.

A missing, malformed or duplicate return record is an error. The marker
separates output streams and carries no authority. Check the exit status,
impose process and output limits and apply the host's isolation policy.

[The sample host](../crates/workflow-kit/examples/host.rs) runs only [the bundled packing
example](../crates/workflow-kit/examples/portable.yml) with two fixed interpreter names.

## Run agents

Grant `Capability::Agent` only when the host can run an agent. The library
defines the question and checks the answer. The host owns the harness, the
model connection, the conversation and the enforcement of tools.

Before starting, check every `Target::Agent`:

- Load file definitions with `agent::parse_agent` and file prompts with
  `agent::parse_prompt`, under the same authorized root as script files.
- Choose a harness and model when the definition omits them. Refuse a harness
  the host doesn't have.
- Refuse the workflow when the host can't limit the agent to the listed
  `tools`. An agent without tools must receive nothing beyond its definition,
  prompt and input: no project instructions, personal settings, skills, MCP
  servers, earlier conversations or workspace files. Generic facts a harness
  adds, such as the date, are fine. Refuse a harness that can't guarantee that.

For each `Action::Agent`, open a new conversation and let `agent::Exchange`
drive it:

```rust
use canonic_workflow_kit::agent::{Exchange, Reply};
use canonic_workflow_kit::{Agent, Completion, FailureKind, Value};

fn answer(
    agent: &Agent,
    prompt: &str,
    input: &Value,
    output: Option<std::sync::Arc<canonic_workflow_kit::Contract>>,
    mut ask: impl FnMut(&str) -> String,
) -> Completion {
    let mut exchange = Exchange::new(agent, prompt, input, output);
    let mut answer = ask(exchange.prompt());
    loop {
        match exchange.receive(&answer) {
            Reply::Accept(value) => return Completion::Success(value),
            Reply::Correct(message) => answer = ask(&message),
            Reply::Reject(message) => {
                return Completion::Failure(FailureKind::Invalid, message);
            }
        }
    }
}
```

Use `exchange.instructions()` as the conversation's system prompt. Send a
correction in the same conversation and within the dispatch's original
`deadline_ms`. A correction asks for the answer again. It must not repeat tool
calls the agent already made.

Report `Transient` only when the agent had no tools, or when none of them
could have taken effect. `retry` then runs the step again from a new
conversation.

## Limits

A run can start 10,000 steps, hold up to 64 concurrent lanes including the
root and nest blocks and calls up to 32 levels. Local call chains have a
separate limit of 16 definitions. A 16 MiB accounting budget limits retained
results and expanded input data, including structural costs. Apply a separate
wall clock and resource budget to the host.
