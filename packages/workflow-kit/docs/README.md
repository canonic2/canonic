# Workflow Kit documentation

Start with [the file format](format.md) to write a goal or an automation.
Use the same YAML and [editor schema](../crates/workflow-kit-engine/src/workflow.schema.json) for either.
The [host guide](host.md) explains how an application binds inputs and
permissions, runs actions and handles approvals. Use the [async runner](runner.md)
for shared deadlines, parallel jobs, cancellation and action adapters.

[Prepare reminders](../crates/workflow-kit/examples/reminders.yml) uses a connection and only
asks for approval when a record meets a threshold. [Prepare a packing
list](../crates/workflow-kit/examples/portable.yml) transfers an object from Python to Node.
[Categorize spending](../crates/workflow-kit/examples/spending.yml) asks an agent for judgment
and checks its answer in Python.
