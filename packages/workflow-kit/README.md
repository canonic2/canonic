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

This source package uses Rust 1.102 and edition 2024. In a sibling project
under `packages/`, add it as a path dependency.

```toml
[dependencies]
canonic-workflow-kit = { path = "../workflow-kit" }
```

- [Write a workflow](docs/format.md) covers inputs, variables, calls, loops and effects.
- [Embed the engine](docs/host.md) covers permissions, deadlines and results.
- [Use the editor schema](src/workflow.schema.json) for completion and shape checks.
- [Packing list](examples/portable.yml) and [its host](examples/host.rs) show
  Python passing a typed result to Node.
- [Development](DEVELOPMENT.md) lists the local tools and checks.

See the [license](LICENSE) and [changelog](CHANGELOG.md).
