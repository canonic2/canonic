# The VS Code extension

The Workbench extension runs a local server for each space, shows the
sidebar in the Workbench view and the canvas in an editor tab, and connects
handoffs and source links to the editor. This page is the reference for its
commands and processes.

## Verify a VSIX download

macOS packages require macOS 15 or later on Intel and Apple Silicon.

Linux packages target Ubuntu 22.04 LTS or later (glibc 2.35 baseline) on x64
and ARM64. In a remote workspace, choose the package for the host that runs
the extension.

For a signed Linux release, download the VSIX and its matching
`.vsix.sigstore.json` bundle from [GitHub Releases](https://github.com/canonic2/canonic/releases).
Download the [Canonic Linux release public key](https://canonic.sh/linux-release.pub)
from the Canonic website and use Cosign 3.1.3 or newer to verify the package
before installing it. For example, on x64:

```sh
cosign verify-blob --key linux-release.pub \
  --bundle canonic-workbench-linux-x64.vsix.sigstore.json \
  --insecure-ignore-tlog=true canonic-workbench-linux-x64.vsix
```

On ARM64, use `linux-arm64` in both filenames. The command checks the VSIX
against the Canonic key. The release workflow keeps the signature out of the
public transparency log.

The macOS and Windows GitHub VSIX packages ship without a Canonic package
signature. Their browser runtime is code-signed separately: on macOS with
Canonic's Developer ID, and on Windows with its Authenticode signature.

## Activation

The extension looks for `workbench.yaml` and `.config/workbench.yaml` in
each open folder. It uses the root file when both exist. Each manifest
describes one space or several when it lists [`spaces`](configuration.md#spaces).
In a multi-root workspace, the first space shows unless the window last showed
another. With no project, open a folder and use **Start designing…** to
[create a page or connect existing work](getting-started.md).

**Workbench** in the status bar opens the Workbench sidebar in every window,
with or without a project. The sidebar also opens once on its own, the first
time the extension starts after you install it.

Selecting Workbench or running **Workbench: Open Canvas** opens the tab
immediately. It shows **Opening Workbench** while its server starts and the
editor connects to it. Services with a [configured start command](configuration.md#start-commands)
can start alongside Workbench while the canvas opens. The page list refreshes
when their readiness checks finish. A [Storybook Workbench manages](storybook.md#let-workbench-run-storybook)
starts on the first request through its proxy. The sidebar shows that it is finding
pages during preview discovery. Search becomes available when the list is
ready. The canvas shows **Loading pages…** while reading its pages. Preview loads show **Loading preview…** after 200 ms if still pending.
Later page changes mark the sidebar immediately and keep the previous preview
visible for up to 200 ms; a ready replacement appears immediately.

If startup fails, use **Retry** in the tab. Closing a loading tab keeps
it closed. After a disconnect, copy any unsaved notes before choosing
**Reconnect**. Saving a listed HTML file refreshes its canvas preview.

### Projects in a subfolder

Workbench checks the two default manifest paths relative to each open folder.
For a project rooted in a subfolder such as `apps/design` in a monorepo, either:

- open that subfolder as its own window, or
- add it to the workspace with **File** › **Add Folder to Workspace…**, so the
  rest of the repository stays open beside it.

The folder that holds `workbench.yaml`, or holds it as
`.config/workbench.yaml`, is the project root: every `src`, `root`, and `cwd`
in it is relative to that folder, and the server serves only that folder. See
[Where the file lives](configuration.md#where-the-file-lives). Implementation code elsewhere in the repository is reached
through an implementation's [`root`](configuration.md#implementations), such as
`root: ../../packages/ui`.

### Several spaces

One window can switch between several spaces: those described by the
`workbench.yaml` of the window's folders, which can list several each, and of
folders you add from elsewhere on disk. Each space has its own server and
port. See [Several spaces](spaces.md).

## Commands

| Command | Does |
| --- | --- |
| **Workbench: Start Designing…** | Creates an editable page, lists an HTML file or connects previews in a new project. |
| **Workbench: Open Configuration** | Opens the current manifest. |
| **Workbench: Open Canvas** | Opens the canvas in an editor tab. |
| **Workbench: Open Canvas in Browser** | Opens the same canvas in your default browser. |
| **Workbench: Copy Canvas URL** | Copies the canvas address, for a bookmark, a script, or an agent. |
| **Workbench: Refresh Pages** | Re-reads the selected manifest and its local override, finds [TypeScript previews](workbench-previews.md) and [`defineDocs`](docs-pages.md#declare-a-markdown-page-in-a-definition) Markdown pages again, and refreshes the sidebar and canvas. Workbench also detects manifest and preview definition changes automatically. |
| **Workbench: Switch Space…** | Lists the [spaces](spaces.md) and shows the one you pick. |
| **Workbench: Add Space…** | Adds a folder with a Workbench manifest and switches to it. |
| **Workbench: Show Log** | Opens the Workbench output log. |

**Open Canvas in Browser** and **Copy Canvas URL** use the current space.

## The server

Each space gets its own server:

- It listens on **127.0.0.1 only**. It serves your project folder, so nothing
  outside your machine can reach it.
- It uses port **3579**, then 3580 to 3583, then any free port the system
  offers. With several windows or spaces running, each space gets the next
  free port, in the order the servers started.
- It serves the project at `/` and the workbench at `/_workbench/` on the same
  origin, which is what lets the workbench read and capture the live page.
- It adds one `preview-compat.js` bundle to served HTML and managed previews. See
  [How pages are served](pages-and-scenarios.md#how-pages-are-served).

**Workbench: Copy Canvas URL** gives the actual address.

## The browser runtime

Screenshots, handoffs, design-system exports and the canvas's background
images come from Workbench's browser runtime, a Chromium (CEF) that
Workbench starts and owns. It is shared by every space in the window and
stays running until the extension stops, so screenshots are fast:

- It keeps an inert, scriptless copy of the page you're viewing up to date in
  the background. See [How screenshots are taken](annotations-and-handoff.md#how-screenshots-are-taken).
- It renders the background images and static copies that artboards you
  aren't running show on the canvas in a second runtime process, started when
  first needed, at a lower priority so your other apps stay responsive.
- Pages are windowless: it shows no window, and on macOS no Dock icon.
- The runtime isn't inside the `.vsix`. When Workbench first starts for a
  project, it downloads the runtime for your platform (about 140–190 MB) from
  the [Workbench release](https://github.com/canonic2/canonic/releases),
  checks it against the SHA-256 the extension carries, and unpacks it into
  `~/.canonic-workbench/runtime/`, next to the bundled Node (see below). A
  screenshot asked for meanwhile waits for it. An update downloads it again
  only when the runtime changed.
- If it crashes, the next screenshot starts it again and restores the latest
  view. If a page stops answering, that page is closed, and the page is loaded
  again the next time it's needed.

Your project's code (computed definitions, `workbench.config.ts`, Astro and
Vue pages) runs on the Node 24 the extension ships, so you don't need Node
installed. The first time project code runs, Workbench unpacks that Node into
`~/.canonic-workbench/runtime/`, which every Workbench version on the machine
shares; set `CANONIC_WORKBENCH_HOME` to use another folder. That first run
takes a few seconds longer. A copy that no running Workbench uses and none
has used for a week is removed the next time Workbench unpacks one.

If your project needs its own Node, for example because its native addons are
built for it, name it in `workbench.local.yaml`; it must be Node 24 or later:

```yaml
# workbench.local.yaml
node: /usr/local/bin/node
```

A path that doesn't exist, or a Node older than 24, stops project code with
an error naming this setting.

Screenshots need the browser runtime, which every platform's release
provides. On macOS it needs macOS 15 or later. On Linux it needs a graphical session
(`DISPLAY` or `WAYLAND_DISPLAY` set); over SSH without one, screenshots are
unavailable. Linux runs pages in Chromium's sandbox when the system allows
unprivileged user namespaces. Ubuntu 23.10 and later and most containers
don't by default, so there the runtime runs pages without that sandbox and
logs that it did. On Windows, pages run without Chromium's sandbox.
If the runtime can't be downloaded, unpacked or started, the camera and **Copy
handoff** show the reason instead of a screenshot, a design-system export
lists the missing reference screenshots as warnings, and the canvas shows
placeholders for artboards you aren't running. A failed download is tried
again the next time a screenshot is needed.

### Install the runtime yourself

The download honors `HTTPS_PROXY` (or `ALL_PROXY`) and `NO_PROXY`, and
checks the server against your system's certificates, including your
organization's own. To download it ahead of time, run:

```sh
workbench runtime install
```

On a machine without internet access, download the
`workbench-runtime-<platform>-<arch>.tar.gz` file for the same Workbench
version from the `workbench-runtime/v<version>` release on
[GitHub Releases](https://github.com/canonic2/canonic/releases), copy it over
and install it:

```sh
workbench runtime install --file workbench-runtime-darwin-arm64.tar.gz
```

Both print the runtime's path when it's ready. A file for another version or
platform is refused.

## The preview compiler

The server compiles [TypeScript previews](workbench-previews.md) and
[docs](docs-pages.md) examples itself. Project JavaScript that has to run
while they build runs in a separate Node process, the evaluator: definitions
that compute their values, `workbench.config.ts`, JavaScript loaders from its
`rules`, Vue single-file components, and Astro rendering. Packaged builds run
the evaluator on the bundled runtime, so it doesn't need a separate Node
installation.

- The compiler builds previews and docs examples when you open them, reuses
  its compiled modules for later pages, and stops with the server.
- The evaluator starts the first time a build needs it, and stops with the
  server. A space whose definitions are plain values and that has no
  `workbench.config.ts` never starts one.
- If the evaluator stops, the next build that needs it starts a new one.
- Changing the `previews` key in `workbench.yaml` replaces the compilers with
  new ones that use the new settings. With `previews: false`, nothing is
  compiled and no evaluator runs: docs show their Markdown, and each example
  panel says why its example is missing.

## Logs

Errors from the canvas, the browser runtime, the preview compiler, the server,
and handoffs are written to the **Workbench** output log. Run **Workbench: Show Log** to open it.

- VS Code manages the log and its retention. Nothing is written to your project.
- Each server stops logging after 2 MB in a session.
- Entries contain event details and errors only, never screenshots, page HTML,
  or handoff prompts.

## Workspace trust

Workbench doesn't declare support for untrusted workspaces, so VS Code doesn't
run it in Restricted Mode. Trust the folder to use it. Trusting a folder lets
Workbench run [start commands](configuration.md#start-commands), which are
shell commands from `workbench.yaml`, and
[TypeScript previews](workbench-previews.md) and
[docs page](docs-pages.md) examples, which run project code.

## Files and network access

The canvas writes these project files:

- `.canonic/.handoffs/`, the screenshots that **Copy handoff** saves. Add it to
  `.gitignore`.
- The selected manifest, when you save **Configure pages**, **Custom size…**,
  or **Edit sizes…**.

CLI commands can also write explicitly requested outputs, such as authoring
types, portable builds, saved captures, and edited images. See
[Preview commands](workbench-previews.md#command-line-tools) and [Agent tools](agent-tools.md).

Outside the project:

- The camera's screenshots go to your browser's or editor's downloads folder.
- The bundled Node and the downloaded browser runtime are unpacked into
  `~/.canonic-workbench/runtime/`.
- The browser runtime's page profiles go into
  the extension's storage in your editor's user data folder (`globalStorage`).
  A standalone server uses the system's temporary folder instead.
- The log is kept by VS Code. See [Logs](#logs).

Network access:

- The server listens on `127.0.0.1` only, so other machines can't reach it.
- The extension sends no telemetry. Its one download is the
  [browser runtime](#the-browser-runtime), from GitHub, once per runtime
  version.
- The canvas loads what you point it at: your own pages and their assets,
  [URL implementations](lenses.md), and Storybook. Implementations load
  through a proxy on `127.0.0.1` that adds the
  [preview bridge](lenses.md#screenshots-through-a-url-lens) to their pages.
  If the bridge hasn't connected, the browser runtime loads a lens's URL
  itself to capture it.
- `url: auto` probes local ports for a running Storybook, and start commands
  probe the `check` and `ready` addresses you configure.
- A handoff goes only to your clipboard and `.canonic/.handoffs/`. Nothing is
  sent to an agent until you paste it.

## Updating

An install from the Visual Studio Marketplace updates like any other
extension. For an install from a `.vsix`, get the newer package from
[Workbench downloads](https://canonic.sh/workbench/install/) and install it
the same way as the first one. It replaces the installed version.
To switch a `.vsix` install in VS Code to Marketplace updates, uninstall it
and install **Canonic Workbench** from the Extensions view.

Then run **Developer: Reload Window** in each open project window. Installing
replaces the files on disk, but running windows, servers, browser runtimes,
and preview evaluators keep the old code until their window reloads. Reloading
the canvas or running **Refresh Pages** isn't enough.

## Uninstalling

Uninstall **Canonic Workbench** from the Extensions view, or from the terminal:

```sh
code --uninstall-extension canonic.canonic-workbench
```

Then reload any window that had a project open, to stop its server and
helpers. Uninstalling leaves your projects as they are; to remove Workbench's
files from a project too, see
[Removing Workbench from a project](getting-started.md#removing-workbench-from-a-project).

## The Workbench command

Every editor window sets up the command when the extension starts, with or
without a folder open.
The extension links its bundled executable in `~/.local/bin` on macOS and Linux,
or creates `workbench.cmd` in `%USERPROFILE%\.local\bin` on Windows. Put that
directory on `PATH` for your terminal and any agent that runs Workbench. Open a
new terminal and run `workbench --version` to verify the version it finds. If
the command is missing, open **Workbench: Show Log** and look for `command.link`
messages. The extension leaves a command installed without VS Code, and any
unrelated command or link, in place. On Windows, `workbench.cmd` can exist
beside a command installed without VS Code; the installer puts its own folder
first in your user `PATH`, so new terminals find the installed command.
You can also run `workbench` directly from the installed extension's
`server/bin/<platform>-<arch>/` folder. On Windows, the executable is `workbench.exe`.

## Running without VS Code

### Install the command

The installer uses OpenSSL 3.5+ or Node.js 24.6+ to verify the ML-DSA-65
release signature before extracting the archive. Install either tool first.

Workbench's command, with its MCP server for agents and its browser runtime,
installs without an editor. On macOS or Linux, run:

```sh
curl -fsSL https://canonic.sh/workbench/install.sh | sh
```

On Windows, run this in PowerShell:

```powershell
irm -UseBasicParsing https://canonic.sh/workbench/install.ps1 | iex
```

The installer checks the archive for your computer against the release's
signed SHA-256 before extracting it. On macOS and Linux it links `workbench` into
`~/.local/bin` and reminds you when that folder isn't on your `PATH`. On
Windows it adds Workbench to your user `PATH`; open a new PowerShell window to
use it. Run `workbench --version` to verify the installation.

Run `workbench update` to install the latest stable command and its bundled
resources. It uses the same checksum and signature checks as the installer.
Use `workbench update --check` to check for a release without installing it.
On Windows, open a new terminal after updating. VS Code manages extension
updates separately.

To install without the script, download the archive for your platform from the
[release page](https://github.com/canonic2/canonic/releases), extract it into a
folder you own, keep `bin/` and `share/` together, and add `bin/` to your
`PATH`.

To uninstall the command, close the sessions that use it, then remove what the
installer added:

- On macOS and Linux, delete `~/.local/bin/workbench` and
  `~/.local/share/workbench`.
- On Windows, delete `%LOCALAPPDATA%\Canonic\Workbench` and remove its entry
  from your user `PATH`.

### Open a project

For a new project, run `workbench setup` once. From the project folder, run

```sh
workbench start
```

Open the printed `/_workbench/` address in a browser. Pass a folder path to
serve a different project, or several paths to open [several spaces](spaces.md#in-a-browser).
For a different manifest, pass `--config <path>` with one project folder.
Use `--untrusted` to disable project preview compilation and live docs examples.
Press
Ctrl+C to close this terminal session's spaces when no other client is using them.

What works where:

| | VS Code, or **Open Canvas in Browser** | `workbench start` in a browser |
| --- | --- | --- |
| Pages, scenarios, sizes, zoom | Yes | Yes |
| Lenses | Yes | Yes |
| TypeScript previews | Yes | Yes |
| Docs and their examples | Yes | Yes |
| Annotations and camera | Yes, with the browser runtime for captures | Yes, with the browser runtime for captures |
| Handoff | Yes | No |
| Open source files in the editor | Yes | No |
| Start commands | Yes | No |
| Design-system export | Yes, with [format-specific requirements](design-system-export.md) | Yes, with the same requirements |
| Switch spaces | Yes; add and remove in VS Code | Between the folders it was given |
| Problems list | Yes, in VS Code's sidebar | Yes, above the page list |

### Inspect the project manager

`workbench start` and the agent tools use a background manager for the project.
After its last client leaves, it can stay active for five minutes. The editor
manages its own session and stops it when the window closes.

Run `workbench manager status` to see the background manager's version, clients,
and spaces without starting it. `workbench manager stop` shuts it down when
it has no connected clients. `workbench manager drain` closes those clients
and spaces before stopping it. Add `--project <path>` to inspect or stop the
manager for another project.

## Platform support

Desktop macOS is the most exercised platform. Windows and Linux builds, remote
workspaces (SSH, containers, WSL), and other platforms have had less
validation. A remote workspace runs the extension on the remote machine, so
install the `.vsix` built for that machine's platform. Check
[The browser runtime](#the-browser-runtime) for packaged capture support.
Browser-only VS Code, such as vscode.dev, can't run the local server or browser
runtime.
