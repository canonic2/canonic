# Install and update Testrun

<a id="distribution"></a>

The [Install page](https://canonic.sh/testrun/install/) lists the latest complete
release when available. Release archives target macOS, Windows and Linux on
ARM64 and x64 (AMD64). Linux archives carry Canonic signatures. The hosted
macOS signing workflow produces notarized Developer ID Application executables.

## Install from the terminal

On macOS or Linux, run:

```sh
curl -fsSL https://canonic.sh/testrun/install.sh | sh
```

On Windows, run this in PowerShell:

```powershell
irm -UseBasicParsing https://canonic.sh/testrun/install.ps1 | iex
```

The installer selects the archive for your host and checks its SHA-256 against
the Canonic release manifest before extracting it. On macOS and Linux it links
the command into `~/.local/bin` and prints a reminder if that directory is missing
from your PATH. On Windows it adds Testrun to your user PATH. Open a new
PowerShell window to pick up the change.

Run `testrun --version` to verify the installation. Run the same installer again
to update. Use the archive steps below to verify a Linux signature with Cosign.

## Install in one command

On macOS or Linux:

```sh
curl -fsSL https://canonic.sh/testrun/install.sh | sh
```

On Windows, run in PowerShell:

```powershell
irm -UseBasicParsing https://canonic.sh/testrun/install.ps1 | iex
```

Open a new terminal if prompted and run `testrun --version`. Rerun the same
command to update your installation.

## Install a release archive manually

1. Download the archive for your operating system and architecture. Compare its
   SHA-256 with the published checksum. On Linux, verify the Sigstore bundle with
   Cosign and the trusted Canonic Linux release public key as well.
2. Extract the archive to a directory you own. Keep `bin/` and `share/` together so
   the executable can find the bundled runner resources. Add that `bin/` directory
   to your PATH.
3. Run `testrun --version` to confirm the installed version. See
   [host requirements](#host-requirements) before connecting to a target.

For Linux signature verification, download the [Canonic Linux release public key](https://canonic.sh/linux-release.pub)
from the Canonic website. Replace `ARCHIVE` with the downloaded `.tar.gz` path.

```sh
cosign verify-blob --key linux-release.pub --bundle ARCHIVE.sigstore.json --insecure-ignore-tlog=true ARCHIVE
```

Run `testrun --help` to see the available commands and `testrun docs list` to
find the guides embedded in your build.

## Build from source

Install Rust through rustup and run the following from the Canonic source
checkout.

```sh
cd packages/testrun
cargo xtask install
```

On macOS and Linux, the installer puts the command in `~/.local/bin` and
its runner resources in `~/.local/share/testrun` by default. With the
command directory on your PATH, run `testrun --version`. See
[Development](development.md) for build requirements and options.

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

## Host requirements

Binary availability and target support depend on different prerequisites. Check
the host for the target you plan to test before installing SDKs or browsers.
Use the [host and target chooser](getting-started.md#choose-your-host-and-target)
to find your first workflow.

| Target | Host requirements | Setup guide |
| --- | --- | --- |
| iOS simulators and physical iPhones | macOS with Xcode and the selected simulator runtime or device support | [iOS QA](ios.md#setup-and-readiness) |
| Android devices and emulators | Android SDK platform tools (`adb`). Emulator launches also need an installed emulator and AVD. | [Android QA](android.md#setup-and-readiness) |
| Isolated Chrome, Firefox and WebKit | A native Testrun build on macOS 15 (Apple Silicon or Intel), Windows x64, or Windows 11 ARM64 with x64 user-mode emulation. Headed Windows launches require the manager in the active console session. | [Browsers](browser.md) |

`testrun browser doctor --engine chrome` checks the browser host and prepared
dependencies without opening a browser or downloading anything. For mobile
targets, [check readiness](troubleshooting.md#the-device-is-missing-or-unavailable)
using the target's discovered ID.

## Update an existing installation

The binary includes generated Playwright and native CDP protocol schema data.
Their upstream notices are installed as `browser/PLAYWRIGHT-LICENSE`,
`browser/PLAYWRIGHT-NOTICE` and `browser/CDP-LICENSE` under
`PREFIX/share/testrun`. This does not install
Node, Playwright runtime files or browser builds. An explicit browser connection
prepares those private dependencies on the supported host; see [browser setup](browser.md).

Testrun starts without a configuration file. Agents and tools on the same host
use the one installed command. Restart an agent's Testrun MCP server to load a
new installation.

On macOS, compatible managers from verified installations can pass settled
device, browser, and program sessions to the newer coordinator. Existing
targets keep their IDs and owners. New targets start with the newer release.
The older manager keeps serving if a target is opening or closing, an operation
is unsettled, or a resource cannot be transferred. See `testrun manager status`
for the handover result.

Managers without live handover support retire when their work and sessions
settle. When the running manager uses an incompatible protocol, requests can
return retryable `OWNER_UPGRADE_PENDING` until it retires. Use
`testrun manager stop` to stop an empty manager or `testrun manager drain` to
finish admitted work and release its targets. An open MCP connection can follow
the replacement on its next request.

On Apple Silicon macOS 15 and Windows 11 ARM64, browser connections require a
manager with support for that host's browser bundle. Testrun replaces an
incompatible empty manager. If it is busy, finish its current work before
retrying.

## Diagnostic tools

Diagnostics bundle one component: the analysis parser, which is the `testrun`
executable itself and updates when you install a new build. Every other tool a
diagnostic source uses is yours to install and update; Testrun never downloads
or updates it. Install only the tools for the sources you use. A missing tool
affects only that source's sections; other commands and sources keep working.

| Source | Install on the host | Override |
| --- | --- | --- |
| Android logs, state and native capture | Android SDK platform tools (`adb`), on PATH | `TESTRUN_ADB` |
| iOS simulator and device | Xcode with its command-line tools (macOS only) | `TESTRUN_XCRUN` |
| iOS device logs | libimobiledevice's `idevicesyslog`, on PATH | `TESTRUN_IDEVICESYSLOG` |
| Apple symbolication | Xcode (`dwarfdump`, `atos`) | `TESTRUN_XCRUN` |
| Native traces on Apple targets | Xcode Instruments (`xctrace`) or macOS `sample` | `toolPath` |
| Perfetto or simpleperf conversion | Perfetto `trace_processor` or the NDK's simpleperf scripts | `toolPath` (required) |

Apple sources need macOS. On another host they return `APPLE_HOST_UNSUPPORTED`.
React Native, Flutter and Dart sources connect to the app's own endpoint and
need no SDK on the host. See [diagnostic access](diagnostic-access.md) for
`diagnostics_capabilities` and `diagnostics_prepare`.
