# Install and update Hub

The same Hub executable provides the command-line interface and MCP server.
For binary downloads and release notes, see the
[Hub downloads page](https://canonic.sh/hub/releases/).

Extract the archive for your platform and add the directory containing
`hub` or `hub.exe` to your PATH. Run `hub --version` to confirm the
installation. To update a binary installation, replace the executable with
one from the newer archive.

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

## Update a source installation

Switch the Canonic checkout to the revision you want to install and rerun
`cargo xtask install` from `packages/hub`. Use the same prefix as your
current installation and confirm the version with `hub --version`.

On macOS, the installer uses an available Apple Development identity to
preserve Keychain grants across rebuilds. If signing fails, unlock or repair
the signing key. See [Development](development.md) for selecting an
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
