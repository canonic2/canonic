# Install and update Shield

Put the `shield` CLI on your `PATH`, then set up a project.

macOS requires version 15 or later on Intel and Apple Silicon.

## Install Shield

The installer uses OpenSSL 3.5+ or Node.js 24.6+ to verify the ML-DSA-65
release signature before extracting the archive. Install either tool first.

On macOS or Linux, run:

```sh
curl -fsSL https://canonic.sh/shield/install.sh | sh
```

On Windows, run in PowerShell:

```powershell
irm -UseBasicParsing https://canonic.sh/shield/install.ps1 | iex
```

The installer selects an archive for your platform and architecture, checks
its SHA-256 and signature, then runs the extracted `shield --version` before replacing the
installed command. On macOS and Linux, add `~/.local/bin` to your `PATH` if
needed. On Windows, the installer adds Shield to your user `PATH`. Open a new
terminal and run `shield --version`.

### Supported systems

Shield has builds for x64 and ARM64. The Linux build needs a GNU system with
glibc 2.35 or newer, such as Ubuntu 22.04; it doesn't run on musl-only
systems. Both Windows archives include a digitally signed `shield.exe`.
On Windows, the Claude Code and Codex integrations are verified on x64 only.

The [checked native runner](native-run.md#supported-contract) has its own
system requirements.

## Install a release archive manually

<a id="portable-archives"></a>

1. Download the archive for your system from the
   [Shield download page](https://canonic.sh/shield/#install) and compare its
   SHA-256 digest with the published checksum.
2. On Linux, also verify the signature bundle with Cosign and the
   [Canonic Linux release public key](https://canonic.sh/linux-release.pub).
   Replace `ARCHIVE` with the downloaded archive name:

   ```sh
   cosign verify-blob --key linux-release.pub --bundle ARCHIVE.sigstore.json --insecure-ignore-tlog=true ARCHIVE
   ```

3. Extract it into a stable directory you own, add the folder containing
   `shield` or `shield.exe` to `PATH`, and run `shield --version` in a new
   terminal.

## Set up a project

Once `shield --version` works, follow
[Your first Shield project](getting-started.md). For integration choices and
host-specific approval behavior, see [Supported agents](introduction.md#supported-agents).

## Update Shield

1. Run `shield update` to install the latest stable Shield release. To check
   the version first, run `shield update --check`. The command uses the
   installer's checksum and signature checks. It leaves your packs and
   project policy alone. For a manually extracted archive, replace
   the executable at its installed path and restart the agent.
2. Check `shield --version`. In each enrolled project, run `shield status` and
   `shield doctor`. If either reports a changed executable or registration,
   review `shield setup` to refresh the saved integration. For a managed
   integration, follow the reported publisher action before restarting the agent.
3. Inspect `shield history list` after a supported request to check that the
   hook ran. An enrolled MCP session started with worker update support can
   load a compatible worker from the same installer once pending work settles.
   Reconnect Shield MCP or restart the agent if the update changes the MCP
   connection contract, the session predates worker update support, or the
   agent connected while the installer was still publishing the initial receipt.

Keep the project's `.shield/` directory across updates. See
[upgrade and recovery](troubleshooting.md#the-agent-still-uses-the-previous-shield)
if the host still uses the previous version.

## Remove Shield

In each project, run `shield mcp setup --remove`, select the owned integrations,
and review the changes. A Hub installation also needs the host to remove
its published entries. Follow
[managed integration removal](claude-project.md#set-up-through-hub).
Once the agents stop using Shield, remove the installed executable or portable
folder. If present beside the installed executable, remove the
`shield.mcp-update.json` receipt (`shield.exe.mcp-update.json` on Windows) and
the `.shield-mcp/` image store. Keep `.shield/` if you want to retain the
project's policy and history.
