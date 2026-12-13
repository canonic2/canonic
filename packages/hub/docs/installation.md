# Install and update Hub

The same Hub executable provides the command-line interface and MCP server.

## Install from a release

On macOS or Linux, run:

```sh
curl -fsSL https://canonic.sh/hub/install.sh | sh
```

The installer puts `hub` in `~/.local/bin`. Add that directory to your PATH if prompted.

On Windows, run in PowerShell:

```powershell
irm -UseBasicParsing https://canonic.sh/hub/install.ps1 | iex
```

Open a new PowerShell window to pick up the updated user PATH. Run `hub --version`
to confirm the installation. Rerun the same command to update Hub.

For manual downloads, see the [Hub Install page](https://canonic.sh/hub/install/).
Extract the archive for your platform and add the directory containing
`hub` or `hub.exe` to your PATH. Replace the executable with one from a
newer archive to update a manual installation. See the
[changelog](https://canonic.sh/hub/changelog/) for release notes.

## Before building from source

- Install Rust through rustup. It selects the toolchain pinned by Hub.
- Use [Git 2.31 or newer](checkouts.md#git-compatibility) for managed checkouts.
- Get a [Canonic source checkout](https://github.com/canonic2/canonic).

## Install from source

From the root of the Canonic checkout, run the following.

```sh
cd packages/hub
cargo xtask install
```

The installer puts `hub` in `~/.local/bin` by default. Add that directory
to your `PATH`, then verify the installed version.

```sh
hub --version
```

If your shell reports `hub: command not found`, check that the installed
`bin` directory is on your PATH. If you see the wrong version,
`command -v hub` shows which copy your shell uses.

To install into a different location, run
`cargo xtask install --prefix /path/to/prefix` and add the chosen prefix's
`bin` directory to your `PATH`.

You don't need a signing key to install from source. Without one, the
installer says that company signing isn't configured and installs your build.

Canonic maintainers get a company-signed build by default on macOS and Linux
when signing is configured. Set `CANONIC_MACOS_SIGNING_IDENTITY` to the full
Canonic Inc. Developer ID Application name on macOS. On Linux, configure
Cosign 3.1.3 or newer, the Azure Key Vault URI in `CANONIC_LINUX_SIGNING_KEY`,
and the independently trusted public PEM in `CANONIC_LINUX_SIGNING_PUBLIC_KEY`.
The installer verifies the signature before replacing the installed binary,
and stops if signing fails. `--company-signed` requires a signature, and
`--unsigned` installs without it.

## Update a source installation

Switch the Canonic checkout to the revision you want to install and rerun
`cargo xtask install` from `packages/hub` with the same options and prefix,
and confirm the version with `hub --version`.

On macOS, a build without the company signature uses an available Apple Development
identity to preserve Keychain grants across rebuilds. If signing fails,
unlock or repair the signing key. See [Development](development.md) for selecting an
explicit identity or ad-hoc signing.

### Check which build is in use

From the project you use with Hub, compare the installed command with the
manager that owns the project's running work.

```sh
hub --version
hub manager status --json
```

| Where you see the version | What it describes |
| --- | --- |
| `hub --version` | The executable found on this shell's PATH. Use `command -v hub` to see its location. |
| `data.binary_version` in manager status | The manager serving this project, if one is running. On macOS, a run from a newer Hub can request a handover. If it defers, manager status shows the reason and the old manager keeps serving. |
| The version your agent shows for Hub | The MCP server it connected to. A compatible update can switch the command worker and its bundled guides while the displayed version stays tied to that connection. Reconnect to load changed tool schemas or skills. |

If a tool returns `recovery_action: reconnect_mcp`, reconnect Hub in that
agent before retrying. See [MCP implementation updates](mcp.md#installed-implementation-updates)
for the worker behavior and [manager lifecycle](workspaces.md#state-and-lifecycle-owner)
for handover and saved-state compatibility.

## Next step

[Create your first Hub workspace](getting-started.md) and verify its checkout
path and task goal.
