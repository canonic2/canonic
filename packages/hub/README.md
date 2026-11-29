<img src="docs/assets/product-icon.png" width="56" height="56" alt="">

# Hub

Create a separate checkout for each coding task. Keep its goal, plan, agents,
and persistent data together. Run project services and commands on demand
from a terminal or coding agent.

[Install Hub](docs/installation.md) · [Create your first workspace](docs/getting-started.md) · [Browse the guides](docs/README.md)

## Quickstart

### Install

On macOS, install Rust through rustup and make sure Git 2.31 or newer is
available. Run these commands from the Canonic source checkout.

```sh
cd packages/hub
cargo xtask install
```

Make sure `~/.local/bin` is on your `PATH` and run `hub --version`.
See [Install and update Hub](docs/installation.md) for prerequisites and
other install locations.

### Create a workspace

From the root of a Git project with at least one commit, run `hub init` if
the project has neither `hub.yml` nor `.config/hub.yml`. In a project that
uses Git worktrees, run the following with an unused workspace and branch name.

```sh
hub workspace create feature --from HEAD --goal 'Verify the development setup'
hub workspace show -w feature
```

The second command shows the new checkout path. Follow
[Your first Hub workspace](docs/getting-started.md) to inspect the saved goal
and remove the example workspace.

## Run services and commands

On macOS, declare services and commands in `hub.yml` and start a named
target with `hub process run TARGET -w WORKSPACE`. In
[Run your first service](docs/run-a-service.md), you’ll serve a local page,
open it in a browser, and stop it again.

## Guides

- [Coding workspaces](docs/workspaces.md) covers inspection, removal, and
  data reset.
- [The workspace task](docs/task.md) shows how to record steps, checks,
  evidence, and notes.
- [Set up Hub and your agents](docs/agent-configuration.md) explains how
  `hub setup` connects coding agents and publishes project MCP definitions.
- [Project configuration](docs/configuration.md) lists the `hub.yml` keys
  and local overrides.
- [CLI reference](docs/cli.md) shows common commands and how they select a
  project or workspace.
- [Troubleshooting](docs/troubleshooting.md) helps diagnose setup, startup,
  and cleanup problems.

Read the bundled guides through `hub docs list`, `hub docs search QUERY`,
or `hub docs read PAGE`.

## License

Hub is subject to the [Canonic Proprietary License](LICENSE).
Third-party components retain their own licenses and notices.
