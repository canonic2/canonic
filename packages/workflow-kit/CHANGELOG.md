# Workflow Kit changelog

## Unreleased

- Use `canonic-workflow-kit-engine` for host-driven execution without
  script wrappers. Existing `canonic-workflow-kit` imports still work.
- Ask an agent for judgment with an `agent` step. Define agents under
  `agents`, in the step or in Markdown files, and keep prompts in the
  workflow or in files. Agents have no tools unless the workflow lists them.
- Check any step's result with `output`, a bounded subset of JSON Schema.
  `returns` stays the shorthand for a plain type.
- **Breaking:** Hosts receive the new `Capability::Agent`, `Action::Agent` and
  `Target::Agent`, and each `Dispatch` has an `output`. `agent::Exchange` builds the question, decodes the answer and allows one
  correction.
- Sign in to a website with `browser: sign_in` and a name from the new `logins`
  list. The workflow holds no address, username or password.
- **Breaking:** Hosts receive the new `Capability::SignIn` and
  `drivers::Command::SignIn`. Check every name in `Workflow::logins` before
  starting a run.
- Fail a step whose result holds a secret by implementing
  `runner::Host::exposes_secret`. Later steps never see that result.
- Run an admitted plan with `canonic-workflow-kit-runner` or enable the
  `runner` feature for `canonic_workflow_kit::runner`. Hosts can share
  deadlines, cancellation, parallel work and optional adapters for agents,
  connections, drivers and programs.

## 0.1.0

- Use `canonic-workflow-kit` or depend directly on
  `canonic-workflow-kit-core` and `canonic-workflow-kit-scripts`.
- Parse version 1 YAML and check references, input types, capabilities and
  targets across all branches before dispatch.
- Run conditions, loops, parallel branches and local calls with typed
  results, approval receipts, deadlines and bounded retries.
- Prepare Node.js and Python scripts with separate data inputs. The host
  chooses how to run commands, connect to services and handle cancellation.
