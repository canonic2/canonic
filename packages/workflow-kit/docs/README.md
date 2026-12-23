# Workflow Kit documentation

Start with [the file format](format.md) to write a goal or an automation.
Use the same YAML and [editor schema](../src/workflow.schema.json) for either.
The [host guide](host.md) explains how an application binds inputs and
permissions, runs actions and handles approvals.

[Prepare reminders](../examples/reminders.yml) uses a connection and only
asks for approval when a record meets a threshold. [Prepare a packing
list](../examples/portable.yml) transfers an object from Python to Node.
