# Workflow Kit

Write a workflow once and let each host choose where its actions can run.
`canonic-workflow-kit` reads versioned YAML, checks all branches and runs
the control flow. Your Rust application supplies time, permissions and I/O.

```yaml
version: 1
name: Route an order
description: Cold goods need a refrigerated truck.
inputs:
  cold: {type: boolean}
steps:
  - id: route
    if: inputs.cold
    then:
      - {id: chilled, set: refrigerated}
    else:
      - {id: regular, set: standard}
outputs:
  truck: ${{ steps.route.result }}
```

## Add the library

Use Rust 1.102 or newer. Add the dependency to your `Cargo.toml`.

```toml
[dependencies]
canonic-workflow-kit = "0.1.0"
```

## Choose a component

The main library includes core types and script preparation. Add the
[async runner](docs/runner.md) to share execution across hosts.

| Crate | Use |
| --- | --- |
| `canonic-workflow-kit-core` | Action, agent, capability, language and source types and JSON data limits |
| `canonic-workflow-kit-scripts` | Prepare Node, Python and shell scripts and decode results without a YAML parser |
| `canonic-workflow-kit-runner` | Run an admitted workflow with Tokio and optional Agent Kit, Connection Kit and Driver Kit adapters |

## Guides

- [Write a workflow](docs/format.md) covers inputs, variables, calls, loops and effects.
- [Embed the engine](docs/host.md) covers permissions, deadlines and results.
- [Use the editor schema](crates/workflow-kit/src/workflow.schema.json) for completion and shape checks.
- [Packing list](crates/workflow-kit/examples/portable.yml) and [its host](crates/workflow-kit/examples/host.rs) show
  Python passing a typed result to Node.
- [Categorize spending](crates/workflow-kit/examples/spending.yml) asks an agent for
  judgment, then checks its answer in Python.
- [Development](DEVELOPMENT.md) lists the local tools and checks.

See the [license](LICENSE) and [changelog](CHANGELOG.md).
