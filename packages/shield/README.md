<img src="docs/assets/product-icon.png" width="56" height="56" alt="">

# Shield

Set project permissions for coding agents. Shield checks supported tool
requests against rules kept with your project and explains each **Allow**,
**Ask**, or **Deny** decision.

[Install Shield](docs/installation.md) · [Set up your first project](docs/getting-started.md) · [Browse the guides](docs/README.md)

## Quickstart

<a id="installation"></a>

### Install

The installer uses OpenSSL 3.5+ or Node.js 24.6+ to verify the ML-DSA-65
release signature before extracting the archive. Install either tool first.

On macOS or GNU/Linux, run this in a terminal.

```sh
curl -fsSL https://canonic.sh/shield/install.sh | sh
```

On Windows, run this in PowerShell.

```powershell
irm -UseBasicParsing https://canonic.sh/shield/install.ps1 | iex
```

Run `shield --version` to verify the installation. See
[Install and update Shield](docs/installation.md) for supported systems, PATH
setup, release archives and updates.

<a id="quick-start"></a>

### Set up a project

In the project you want to protect, run `shield setup` and review the
proposed policy and agent integration before applying. Run `shield status`
to check the project policy and connected agent. Follow
[Your first Shield project](docs/getting-started.md) to load the integration
and verify a real request in Shield's history.

## Work with project permissions

<a id="highlights"></a>

- <a id="writing-a-rule"></a>[Write a project rule](docs/policy-rules.md) to match a command, file, or URL
  and the context in which it is used.
- <a id="permission-packs"></a>[Find and manage permission packs](docs/local-registry.md) to reuse rules
  for the tools your project uses.
- <a id="agents"></a>[Connect a supported coding agent](docs/introduction.md#supported-agents) and
  check how its host handles approvals and enforcement.
- [Review policy and request history](docs/project-review.md) to understand
  an unexpected decision.

<a id="what-shield-does-not-do"></a>

Shield checks the requests its integrations receive. Keep the agent's
sandbox active and check [how the host handles Ask](docs/policy-decisions.md#what-happens-after-ask).
After setup, verify hook activity with a recorded request.

## Documentation

Use the [guide index](docs/README.md) for workflows and reference, or go
straight to [troubleshooting](docs/troubleshooting.md). Agents can read
the bundled guides through Shield's MCP tools. See [release notes](CHANGELOG.md)
for version changes.

## Development

[Developing Shield](DEVELOPMENT.md) covers the source layout, building from
source, and verification.

## License

Shield is subject to the [Canonic Proprietary License](LICENSE).
Third-party components keep their own licenses.
