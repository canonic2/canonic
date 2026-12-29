<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./.github/canonic-wordmark-white.svg">
    <img src="./.github/canonic-wordmark.svg" alt="Canonic" width="177">
  </picture>
</h1>

<p align="center">Tools for building with coding agents.</p>

<p align="center">
  <a href="https://canonic.sh/">Website</a> ·
  <a href="https://github.com/canonic2/canonic/releases">Releases</a> ·
  <a href="https://github.com/canonic2/canonic/issues">Issues</a>
</p>

[Review interfaces](#workbench) · [Test apps](#testrun) ·
[Set agent permissions](#shield) · [Manage coding workspaces](#hub) ·
[Build with the libraries](#libraries)

## Workbench

Review pages, component states, Storybook stories, and running apps side by side
on a VS Code canvas. Compare them at different viewport sizes, then turn your
annotations and a screenshot into a prompt for a coding agent.

[Install the extension](https://canonic.sh/workbench/install/) ·
[Preview your first page](packages/workbench/docs/getting-started.md) ·
[Workbench docs](packages/workbench/docs/README.md)

## Testrun

Test iOS, Android, and web apps from the CLI or through MCP. Inspect UI elements,
send input, and capture screenshots, recordings, and diagnostics to investigate
failures.

[Install Testrun](https://canonic.sh/testrun/#install) ·
[Inspect your first target](packages/testrun/docs/getting-started.md) ·
[Testrun docs](packages/testrun/docs/README.md)

## Shield

Set project permissions for Claude Code and Codex. Shield checks commands, file
reads, and web requests against rules stored with your project and explains each
**Allow**, **Ask**, or **Deny** decision.

[Install Shield](https://canonic.sh/shield/#install) ·
[Set up a project](packages/shield/docs/getting-started.md) ·
[Shield docs](packages/shield/docs/README.md) ·
[Permission packs](https://github.com/canonic2/shield-registry)

## Hub

Create isolated Git worktrees for coding tasks. Keep each workspace's goal,
plan, agent configuration and persistent data together, and run its commands
and services on demand.

[Install Hub](https://canonic.sh/hub/install/) ·
[Create your first workspace](packages/hub/docs/getting-started.md) ·
[Hub docs](packages/hub/docs/README.md)

## Libraries

The Rust kits are published on crates.io and Lattice on npm. Each package's README covers its requirements and setup.

| Package | Use it to | Start here |
| --- | --- | --- |
| [Agent Kit](packages/agent-kit/README.md) | Register and manage an MCP server in coding agents' native configuration | [Quick start](packages/agent-kit/docs/getting-started.md) |
| [MCP Kit](packages/mcp-kit/README.md) | Build MCP servers with tools, resources and user interaction over stdio or HTTP | [Quick start](packages/mcp-kit/docs/getting-started.md) |
| [Supervisor Kit](packages/supervisor-kit/README.md) | Supervise local applications and share a background manager | [Application guide](packages/supervisor-kit/docs/applications.md) |
| [Registry Kit](packages/registry-kit/README.md) | Acquire verified packs from signed registries and resolve their dependencies | [Quick start](packages/registry-kit/docs/getting-started/quick-start.md) |
| [TUI Kit](packages/tui-kit/README.md) | Build terminal interfaces and guided setup flows from reusable components | [Quick start](packages/tui-kit/docs/getting-started.md) |
| [Lattice](packages/lattice/README.md) | Manage JavaScript state, keyed collections and Web Component bindings | [Quick start](packages/lattice/docs/guide/quick-start.md) |

## Development

This repository contains the source for Shield, Testrun, Hub, and the libraries, plus
Workbench's guides and releases. Workbench's implementation lives in a private
repository.

To build a product from source, start with the `DEVELOPMENT.md` in its package:
[Testrun](packages/testrun/DEVELOPMENT.md), [Shield](packages/shield/DEVELOPMENT.md),
[Hub](packages/hub/DEVELOPMENT.md), or the library's own. Run Cargo commands from the Rust package's own directory. For
example, to run Agent Kit's tests, use these commands from the repository root.

```sh
cd packages/agent-kit
cargo nextest run --locked --all-features
```

## Help, security and contributing

- **Questions and ideas:** [Discussions](https://github.com/canonic2/canonic/discussions).
- **Bugs and feature requests:** [open an issue](https://github.com/canonic2/canonic/issues/new/choose).
- **Security problems:** report privately, as [SECURITY.md](.github/SECURITY.md) describes.
- **Release notes:** each product's `CHANGELOG.md` and its
  [GitHub releases](https://github.com/canonic2/canonic/releases).

The source is public, but outside pull requests aren't accepted. See
[CONTRIBUTING.md](.github/CONTRIBUTING.md) for how issues are triaged and how
agents take part, and the [code of conduct](.github/CODE_OF_CONDUCT.md).

## License

Canonic's source is available to read here but isn't open source.
Canonic-owned software, documentation and assets are subject to the
[Canonic Proprietary License](LICENSE). Third-party components retain their own
licenses and notices.
