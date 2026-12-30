# Install and update Hub

The same Hub executable provides the command-line interface and MCP server.
Managed checkouts need [Git 2.31 or newer](checkouts.md#git-compatibility).

macOS requires version 15 or later on Intel and Apple Silicon.

## Install Hub

The installer uses OpenSSL 3.5+ or Node.js 24.6+ to verify the ML-DSA-65
release signature before extracting the archive. Install either tool first.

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
to confirm the installation.

If your shell reports `hub: command not found`, check that the installation
directory is on your PATH. If you see the wrong version, `command -v hub`
shows which copy your shell uses.

### Install a release archive manually

Download the archive for your platform from the
[Hub Install page](https://canonic.sh/hub/install/), extract it and add the
directory containing `hub` or `hub.exe` to your PATH.

## Update Hub

Run `hub update` to install the latest stable Hub release with the same
checksum and signature checks as the installer. Run `hub update --check`
to see whether an update is available without installing it. On Windows,
open a new terminal after updating. For a manual installation, replace the
executable with the one from a newer archive. The
[changelog](https://canonic.sh/hub/changelog/) lists what changed.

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

Run `hub setup` to connect agents, or [create a workspace](getting-started.md)
directly. After an upgrade, compare `hub --version` with the version in your
host's MCP connection. If the host still runs an older server and you need
new behavior, reconnect its Hub integration when its work is settled.
