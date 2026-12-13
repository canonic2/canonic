# Install and update Shield

Put the `shield` CLI on your `PATH`, then set up a project.

## Install from the terminal

When a binary release is available, run the installer for your host.

On macOS or Linux:

```sh
curl -fsSL https://canonic.sh/shield/install.sh | sh
```

In Windows PowerShell:

```powershell
irm -UseBasicParsing https://canonic.sh/shield/install.ps1 | iex
```

The installer selects an archive for your platform and architecture, checks
its SHA-256, then runs the extracted `shield --version` before replacing the
installed command. On macOS and Linux, add `~/.local/bin` to your `PATH` if
needed. If you switch from a source build to the one-line installer, move the
existing executable out of that directory first.
On Windows, the installer adds Shield to your user `PATH`. Open a new terminal
and run `shield --version`.

## Portable archives

Check the [Shield download page](https://canonic.sh/shield/#install) for
published archives and release notes. Compare the archive's SHA-256 digest
with the checksum for your OS and architecture. For Linux, verify the signature
bundle with Cosign and the [Canonic Linux release public key](https://canonic.sh/linux-release.pub):

```sh
cosign verify-blob --key linux-release.pub --bundle ARCHIVE.sigstore.json --insecure-ignore-tlog=true ARCHIVE
```

Replace `ARCHIVE` with the downloaded archive name and use its matching bundle.
Extract into a stable directory you own, add the folder containing `shield`
or `shield.exe` to `PATH`, and run `shield --version` in a new terminal.
The hosted macOS signing workflow produces notarized Developer ID Application
executables.

## macOS and GNU/Linux source builds

Install Rust through [rustup](https://rustup.rs/) and install your platform's
compiler tools. The checkout selects the pinned Rust toolchain. In a terminal:

```sh
git clone https://github.com/canonic2/canonic.git
cd canonic/packages/shield
cargo xtask install
```

The installer puts `shield` in `~/.local/bin`. Add that directory to your
`PATH`, or pass `--prefix /path/to/prefix` and add the chosen prefix's `bin`
directory. Run `shield --version` to check that the command is available.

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

To build and check a portable Linux archive, follow
[Linux development and packaging](development.md#native-linux-development).
The GNU/Linux targets are x64 and ARM64. The portable release checks startup
on Ubuntu 22.04 and caps its glibc symbol requirements at 2.35. See
[Linux compatibility](development.md#linux-installation-and-compatibility)
for the archive metadata and checked-execution requirements.

## Windows

Build a portable `shield.exe` using the pinned MSVC Rust toolchain and Visual
Studio C++ build tools. Follow the
[Windows build instructions](development.md#native-windows-development) and
[portable package instructions](development.md#portable-windows-packages).
Extract the archive to a stable folder you own and add that folder to `PATH`.
Run `shield --version` from a new terminal.

AMD64 has native verification for the CLI and the Claude Code and Codex
integrations. The ARM64 build and packaging paths are implemented. Native ARM64
acceptance remains pending. See
[Windows coverage](development.md#supported-windows-commands-and-acceptance)
for the verified commands and host boundaries.

## Set up a project

Once `shield --version` works, follow
[Your first Shield project](getting-started.md). For integration choices and
host-specific approval behavior, see [Supported agents](introduction.md#supported-agents).

## Update Shield

1. For a source install, build and install the desired revision with the same
   command and prefix. Run the same one-line installer to update an installation
   it manages. For a manually extracted portable build, replace the executable
   at its installed path and restart the agent.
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
if the host still uses the previous build.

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
