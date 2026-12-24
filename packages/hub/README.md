<img src="docs/assets/product-icon.png" width="56" height="56" alt="">

# Hub

Create a separate checkout for each coding task. Keep its goal, plan, agents,
and persistent data together. Run project services and commands on demand
from a terminal or coding agent.

[Install Hub](docs/installation.md) · [Create your first workspace](docs/getting-started.md) · [Browse the guides](docs/README.md)

## Quickstart

### Install

The installer uses OpenSSL 3.5+ or Node.js 24.6+ to verify the ML-DSA-65
release signature before extracting the archive. Install either tool first.

On macOS or Linux, run this in a terminal.

```sh
curl -fsSL https://canonic.sh/hub/install.sh | sh
```

On Windows, run this in PowerShell.

```powershell
irm -UseBasicParsing https://canonic.sh/hub/install.ps1 | iex
```

Run `hub --version` to verify the installation. Managed checkouts need Git
2.31 or newer. See [Install and update Hub](docs/installation.md) for PATH
setup, release archives and updates.

### Create a workspace

In a Git project with a commit, create a workspace directly. Pick an unused
branch name. If you want coding agents in your workspaces, run `hub setup`
once in the project first and review the selected integrations.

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
- [Troubleshoot Hub](docs/troubleshooting.md) helps diagnose setup, startup,
  and cleanup problems.

The [full guide index](docs/README.md) groups all user guides. Read them
offline with `hub docs list`, `hub docs search QUERY`, or
`hub docs read PAGE`. See [release notes](CHANGELOG.md) for version changes.

## Development

[Development](DEVELOPMENT.md) covers building from source, checks, and tests.

## License

Hub is subject to the [Canonic Proprietary License](LICENSE).
Third-party components retain their own licenses and notices.
