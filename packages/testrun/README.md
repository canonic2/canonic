<img src="docs/assets/product-icon.png" width="56" height="56" alt="">

# Testrun

Inspect and control iOS, Android, and browser targets from a CLI or coding
agent. Read the UI, send input, capture evidence, and investigate failures.
Test command-line programs, terminal UIs and MCP servers end to end in
isolated runs; see [Test command-line programs](docs/cli-targets.md).

[Install Testrun](docs/distribution.md) · [Inspect your first target](docs/getting-started.md) · [Browse the guides](docs/README.md)

## Quickstart

### Install

The installer uses OpenSSL 3.5+ or Node.js 24.6+ to verify the ML-DSA-65
release signature before extracting the archive. Install either tool first.

On macOS or Linux, run this in a terminal.

```sh
curl -fsSL https://canonic.sh/testrun/install.sh | sh
```

On Windows, run this in PowerShell.

```powershell
irm -UseBasicParsing https://canonic.sh/testrun/install.ps1 | iex
```

Run `testrun --version` to verify the installation. The
[installation guide](docs/distribution.md) covers PATH setup, release archives,
and updates.

### Start testing

You can connect directly to a device, a browser or a [program](docs/cli-targets.md).
Use `testrun setup` to register coding agents. Use `testrun init` when you want
to share project settings. Both commands can be repeated.

Run `testrun project list` to see configured projects or detect apps without
creating files. `testrun doctor` checks local configuration. Add
`--target TARGET_ID` to diagnose a specific mobile target.

### Inspect a target

With a [supported mobile target](docs/distribution.md#host-requirements) ready,
list the devices, emulators, and simulators Testrun can see.

```sh
testrun target list --compact
```

The [first-target guide](docs/getting-started.md) helps you choose a host and
target, capture a mobile screenshot or check a browser's page list, and release
the connection after the run.

## MCP tools

Follow [MCP setup](docs/mcp.md#agent-setup) to register Testrun with your
coding agents and review permissions. Agents can discover targets, inspect
screens and UI elements, send input, and collect evidence. The
[tool catalog](docs/mcp.md#tool-catalog) groups the available operations.

## Guides

- [iOS](docs/ios.md), [Android](docs/android.md), and [browsers](docs/browser.md)
  cover setup and which operations each target supports.
- [YAML workflows](docs/workflows.md) combine typed inputs, scripts, CLI
  commands, MCP tools and UI actions in a test suite.
- [Test builds](docs/builds.md) explains how to build, install, and launch
  an app from a configured workflow.
- [Investigate failures](docs/debugging.md) explains how to capture, query,
  and export diagnostic evidence.
- <a id="cli"></a>[CLI output](docs/cli.md) covers JSON, exit status, cancellation, and recovery.
- [Troubleshoot Testrun](docs/troubleshooting.md) helps diagnose installation,
  target readiness, and cleanup problems.

The [full guide index](docs/README.md) groups all user guides. Read them
offline with `testrun docs list`, `testrun docs search QUERY`, or
`testrun docs read PAGE`. See [release notes](CHANGELOG.md) for version changes.

## Development

[Development](DEVELOPMENT.md) covers building from source, local checks,
fixtures, and platform acceptance.

## License

Testrun is subject to the [Canonic Proprietary License](LICENSE).
Third-party components retain their own licenses and notices.
