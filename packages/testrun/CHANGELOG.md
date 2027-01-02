# Testrun changelog

## Unreleased

### Workflows

- **Breaking change.** Suites now run only Workflow Kit `.yml` and `.yaml` files. Directory scans ignore other extensions, and explicit selections require YAML. Give `--save-goal` or `saveGoal` a new YAML path to save a session.
- Ask an agent for judgment with an `agent` step, and check its answer with an `output` schema. Name the test agent in `TESTRUN_AGENT`. Agents run without tools and see only the step's instructions, prompt and data.
- Check any step's result in detail with `output`, a subset of JSON Schema.
- Sign in to a website with `browser: sign_in` and the name of a saved login. The workflow never holds the address or the password, and stops before its first step when a login is missing.
- **Breaking:** A step fails when its result contains a secret used in the run, such as a script that prints a value from `secret_env`. Return only what later steps need.

### Website logins

- Save a website login by name with `testrun credential add`. It finds your password managers, searches 1Password and Bitwarden for the site, and keeps a typed password in Keychain, Credential Manager or the system keyring. It signs in once in a browser window before saving. `credential list`, `test` and `remove` manage saved logins, and no command shows a password.
- **Breaking:** `drivers::sign_in::Login` has a `withhold` field, a callback that receives the password before it is entered. Use `None` to keep the previous behavior.
- Share your login settings between computers with `testrun storage move`. It moves them to iCloud Drive, Dropbox, Google Drive, OneDrive or another folder. Passwords and approvals stay on each computer.

## 0.32.0

### Updates

- Update an existing Testrun installation and its bundled resources with `testrun update`, or check for a newer stable release without changing files using `testrun update --check`. Updates verify the archive checksum and pinned ML-DSA-65 release signature, show progress in interactive terminals, and support `--json` output.

## 0.31.0

### Guided setup

- `testrun setup` and `testrun init` show the planned changes with a clear heading, one bullet per change and wrapped details before asking you to confirm.
- Guided prompts use distinct colors for questions, selected choices and keyboard shortcuts, and wrap explanations at word boundaries. Short terminals show a shortened explanation instead of hiding it, and narrow terminals keep the main key hints.
- The project, platform and tool permission prompts have shorter explanations. The tool permissions prompt says whether the marked tools come from a saved or default selection.

## 0.30.0

### Terminal screen capture and replay

- Capture a deterministic PNG and versioned JSON cell frame from live terminal and command targets with `testrun --target TARGET_ID observe --screenshot` or MCP `observe` with `screenshot: true`, including an image attachment for agents.
- Save named terminal or command output screenshots in Markdown goals (`screenshot NAME [on terminal]`) and YAML workflows (`terminal: screenshot`, with `output: true` for the most recent command or script), and automatically capture `failure.png` and its frame when a terminal check or interaction fails.
- Replay local asciinema v2 `.cast` recordings offline with `testrun snapshot render <recording> [--at-ms MS]` without launching the program, and configure terminal grid dimensions, font size, colors and palette under `cli.terminal`.

### Goals and browsers

- Device goals check text replacement support before tapping a field, and Android rechecks the field after focus changes. Partial accessibility trees cannot confirm `gone`; on iOS simulators, check for the next screen instead.
- Browser goals reject ambiguous downloads and avoid repeating input after an uncertain result.

### Command line

- Share terminal styling roles across Testrun CLI listings and headings while keeping target IDs intact on narrow terminals and preserving machine-readable output.

## 0.29.0

### Terminal, command and MCP targets

- Waits without a `cursor` return only the newest output that no earlier `connect`, `observe` or `wait` result already returned, instead of repeating the latest output in every result.
- Add `limit` and `compact` to `wait` for terminal, command and MCP targets to cap returned output bytes and omit raw terminal output/styles or repeated entry lists, refusing them when talking to an older manager that does not support them.
- Limited reads now end with the newest output and report older output that `observe` omitted.
- On Windows, send each key in a press separately so interactive terminal programs do not misread typed keys as a paste.

### Goals and MCP calls

- Expand run variables such as `${WORK}` inside the JSON of `call`, `request` and `answer` goal steps.
- Fail a goal immediately when an MCP `call` returns an unexpected error so later checks cannot mask it, show the MCP reply when a `json result` or `result error` check fails, record every request and reply in the transcript, report missing files on `json file:` checks, and mask secrets and redact paths inside nested or escaped JSON strings.

### Reliability

- Include `closed: false` in the recovering health status while a failed target release retries, matching other unfinished release reports.

## 0.28.0

### YAML workflows

- Write tests as `.yml` or `.yaml` workflows in `goals/`, next to Markdown goals. Workflows take typed inputs, pass results between steps, and support conditions, loops, parallel branches and reusable local workflows. Run them with `testrun suite run` or `suite_run`.
- Combine Node, Python and shell scripts, commands, MCP tools, HTTP requests, browsers, devices and terminals in one workflow.
- Give a workflow a test account through `TESTRUN_CONNECTION_<NAME>` and a program its secrets through `TESTRUN_SECRET_<NAME>`. Known secrets are masked in text evidence.
- Existing `.yml` and `.yaml` files inside your goal paths are now read as workflows. Move unrelated YAML elsewhere.

### Goals and reports

- Keep a goal's MCP session open while it uses a terminal, so you can approve something at a prompt and then check it over MCP.
- Failed `contains`, `matches` and `empty` checks show the text they read. Long text is saved as evidence and named by `actualPath`.
- Reusing a report directory replaces the evidence of the goals that ran and keeps the rest.

### Browsers

- When a locator is ambiguous, matches nothing or never becomes ready, the failure lists the matches or similar elements, what the element was waiting for and what covered it.
- An action that ends before sending any input reports `dispatchCompleted: false`, so you can correct it and send it again.
- Replace an existing screenshot file with `overwrite: true` in `capture`.
- A `status` wait with nothing pending returns at once with `waitSkipped`.
- Page reads and snapshots use their whole byte limit, so less text is cut off.

### Devices

- A slow first simulator boot has time to finish. Repeat `connect` to keep waiting, or `disconnect` to stop the boot and shut the simulator down.
- Reads that name a device released while idle connect it again with its previous settings. Reads over MCP don't reconnect after a `disconnect`, start a simulator or install a runner.
- Read one Android app's screen with an `app` scope or `--app-id`. If another app is in front, the read returns `APP_NOT_FOREGROUND` and names it.
- Element references stay valid while only unnamed parts of the screen change. A refused reference says what changed.
- Collect live iPhone log samples of up to 30 seconds, and keep the lines already read when you stop one early. A source that fails reports why.

### Command line

- `testrun mcp serve --check --json` is documented as the way to print every tool's complete input schema.
- A data root path that is too long for the manager's socket is refused with the limit and how to set a shorter one.

## 0.27.0

### Several items in one call

- Act on up to 64 items in one command: repeat `--target`, or pass several values to commands such as `app install`, `app uninstall`, `preview stop`, `recording stop`, `cancel`, `browser doctor` and `build cancel`. MCP tools accept matching arrays such as `targetIds`, `appIds` and `recordingIds`. Items run in parallel, results keep the order you gave, and one failure does not undo the others. Single-item calls return the same results as before.

### Physical iPhones

- A lost connection no longer holds the phone. Testrun releases it once its video session is confirmed closed.
- When iOS asks for the passcode to enable UI automation, `connect` returns `UI_AUTOMATION_APPROVAL_REQUIRED` and the runner keeps waiting. Enter the passcode and repeat `connect` to join it without installing the runner again.
- App operations work after a connection has ended.
- `testrun doctor` distinguishes `blocked` prerequisites from `unknown` ones that could not be checked.
- When a Testrun process stops before replying, the error names the process and its log.

### Browser network evidence

- Long journeys keep the newest 512 request inputs instead of refusing new ones. Released inputs report `HTTP_REQUEST_INPUT_EVICTED`.
- Keep Chrome response bodies readable after the page navigates with `retainResponseBodies` on `diagnostics_start`.
- Tell apart requests that differ only by query string with `includeQuery`, and read the last several matches by combining `latest` with `limit`.
- Saved JSON and text bodies use `.json` and `.txt` files and report their `contentType`. Unavailable bodies give a reason and a next action.

### Browsers on Linux

- Launch managed browsers on distributions with systemd older than 254, including Ubuntu 22.04 and Debian 12, where launches failed with `BROWSER_LAUNCH_FAILED` or `DRIVER_START_FAILED`.

### Agent tools

- Wait for a device to finish its accepted actions and connection changes with `waitMs` on `status`, or `testrun status --wait-ms`.
- Refused tool calls name the unsupported or missing field, and point browser actions sent to a device, or device actions sent to a browser, to the right target or tool.

## 0.26.0

### Browsers on Linux

- Run isolated Chrome, Firefox and WebKit on any Linux x86_64 distribution, including Ubuntu 22.04 and later, Debian and Fedora. Testrun selects the Firefox and WebKit builds that match the distribution. The browser libraries are still required.
- Launch browsers without a systemd user manager, as in many containers. Testrun then follows the browser's process tree instead of using a systemd scope. `testrun browser doctor --include-details` reports the method as `lifecycle.processContainment`, which replaces `processPrerequisite`.

### Browsers on Windows

- Disconnecting Chrome waits for it to exit fully before removing its isolated profile, so the disconnect no longer stays at `CLEANUP_PENDING` on `temporary_profile`.
- Browsers that used a preview, viewer or recording finish disconnecting instead of staying at `CLEANUP_PENDING` on every retry, and their temporary folders are removed.

### MCP tool approvals

- Choose which MCP tools ask before they run with `approvals` in `testrun.yml`, such as `app_uninstall: ask`. The agent's form shows the tool and its arguments, and a declined or unavailable answer returns an error without running the tool. Tools run without asking by default. Reconnect the server after changing the setting.

## 0.25.0

### Browsers

- Run isolated Chrome, Firefox and WebKit on Ubuntu 26.04 x86_64, with the documented systemd user-manager and browser-library prerequisites. Headed launches require a graphical session.
- Record browser video on Linux. Owned Firefox launches prepare capture support privately; attached Firefox on Linux and headed Firefox on Windows omit preview coordinate authority when content placement cannot be verified.
- Chrome actions that navigate settle when the new document commits and report `documentReplaced`. Later batch steps act on the new document, and page-level URL postconditions follow the main frame through navigation.
- Chrome dialogs wait for an answer instead of being dismissed automatically. New page work reports `DIALOG_PENDING` without sending input, and a failed answer leaves the dialog available for retry. Navigation to Chrome's network error page reports `NAVIGATION_FAILED` with the unreachable URL.
- Finish Windows browser disconnects when the driver's browser-kill helper stalls, terminating the owned browser process tree and reporting forced cleanup.

### Setup and first interactions

- Repeat `testrun setup` quietly when the selected registration is verified unchanged. Use `testrun mcp setup` or explicit agent names to change the selection. Matching shared definitions remain unowned, and interactive setup can offer reviewed publication through Hub.
- Repeat plain `testrun init` to validate existing settings without rewriting them. Project discovery can suggest conventional Xcode, Android, React Native and Flutter debug build recipes without running project scripts.
- Check local project settings with `testrun doctor` without selecting a device. Pass a mobile target ID for device readiness checks.
- Request compact target lists, receive the first observation with a ready mobile connection, and use bounded waits and compact status when connecting programs or following builds.
- Reuse verified browser runtimes. When a download is needed, terminal startup reviews its size and asks for confirmation; use `--download-runtime` for an approved unattended download.

## 0.24.0

### Downloads

- macOS packages require macOS 15 or later on Intel and Apple Silicon.

### Goals

- Write goals as Markdown with executable `goal` blocks, inline files, named arguments, secrets and questions for a reviewer. Reports retain evidence for goals that need review and mark them as skipped in JUnit.
- Migrate existing `.goal` files to Markdown in `goals/`: put steps in fenced `goal` blocks, fixtures and tags in front matter, and inline files in fenced blocks marked `file=PATH`. Use `goals.paths` in `testrun.yml` for other locations. Recorded sessions now save Markdown goals.
- Pass goal arguments with `testrun suite run --arg NAME=VALUE`, configuration or front-matter defaults. Declared secrets come from `TESTRUN_SECRET_` environment variables and are redacted from textual results and evidence.

### Browser testing

- Test pages from goals in isolated Chrome, Firefox or WebKit sessions: navigate, click, fill fields, press keys, check visible elements and URLs, and keep screenshots. Goals can switch between named pages and terminal or MCP sessions.
- Browser locators support visible-only matching and regular expressions for roles, text, labels and filters. Page waits can check that a control is unchecked.
- Managed browsers work on macOS 15 and later, reusing the pinned browser bundle for the host architecture.

### iPhone runner signing

- Each Apple development team gets its own XCTest runner bundle ID, avoiding registration conflicts between teams. Set `ios.signing.team_id` and optional `runner_bundle_id` in `testrun.yml` to share signing settings across a project; connection overrides and `testrun.local.yml` can specialize them.
- Override the runner ID with `--runner-bundle-id` on `connect` or `testrun signing setup`. Use `--default-runner-bundle-id` with signing setup to restore the team's default ID.

## 0.23.1

### Fixes

- MCP replies are sent as soon as they are ready. A reply that finished while output was blocked could wait for the next request or a deadline.
- On macOS and Linux, a command that starts the background manager no longer keeps its caller's output open. Scripts and agents reading that output could appear to hang until the manager exited.
- When a connection fails during startup, such as an emulator that cannot boot, the error reports the original cause instead of the cleanup that followed.

### Setup

- If `testrun setup` cannot read the tool catalog, the error includes the output of the failed check.
- Tool approvals written for Hub name the agents that enforce them. Running setup again updates a definition from an earlier version.

### Guides

- The guides have clearer titles and first steps, and cover service URLs and startup timeouts for command and MCP server goals. Read them offline with `testrun docs list`.

### Downloads

- Windows executables are publisher-signed through Azure Artifact Signing. macOS executables remain notarized, and Linux archives keep their Canonic signatures.

## 0.23.0

### Setup

- Run `testrun setup` to register Testrun with your coding agents, repair the registration, or remove it with `--remove`. `testrun mcp setup` runs the same flow.
- Use `--project <PATH>` with either setup command to set up another project without changing directories.
- Setup refuses to register Testrun through Hub (`--agent hub`) and directly with other agents in the same install. Removing both together with `--remove` still works.

### Command and browser testing

- Test one-shot commands, interactive terminal programs, and MCP servers with reusable goal files. Each run uses its own fixtures and can check exit codes, output, files, terminal screens, and MCP responses.
- Run managed browsers on Windows 11 ARM64 with x64 emulation. Chrome, Firefox, and WebKit also run on Apple Silicon Macs with macOS 15.

### Status and discovery

- Browser and device status return compact summaries by default. Use `--history` on a selected target to page through retained operations. Use `--action-id` or the browser's `--operation-id` to retrieve one full outcome. Mobile receipts remain available after disconnect.
- Lists of browser connections can omit inactive entries with `testrun browser status --active-only` or MCP `browser_status` with `activeOnly: true`.
- Browser readiness and diagnostics capability commands return summaries. Use `--include-details` in the CLI or `includeDetails: true` in MCP to read the full capabilities.

### Recovery

- On macOS, compatible upgrades can hand over active manager sessions while preserving selected targets and operation history. Use `testrun manager status` to see which version owns your sessions.
- Chrome value-only evaluation timeouts leave room for other commands and context cleanup. Disconnect can reap an already-exited Chrome process on macOS and reports the cleanup stage if a retry is required.
- Compact Android network status retains dispatch and connectivity evidence. Detailed device discovery preserves verified session capabilities when an older manager is running.
- The background manager exits after its idle grace period once all sessions and cleanup have finished.
- Reconnecting to a saved device keeps its session and action history when the Testrun data folder is reached through a different path, such as a symbolic link.

### Downloads

- macOS archives contain notarized executables signed with a Developer ID. Linux archives keep their Canonic signatures; the public key is at https://canonic.sh/linux-release.pub. Windows archives are not publisher-signed.

## 0.20.0

### Mobile QA

- Discover iOS simulators, physical iPhones, Android emulators, and Android devices. Connect to an explicit target, inspect its screen and UI, send input, and capture screenshots or video.
- On physical iPhones, choose HID for full-display gestures and continuous video or the XCTest runner for accessibility inspection and app-scoped input. iOS testing requires macOS.
- Describe test builds, apps, and targets in `testrun.yml`. Prepare, build, install, launch, and inspect test apps through the CLI or MCP.

### Browser QA

- Open isolated Chrome, Firefox, and WebKit sessions on supported hosts. Navigate pages, inspect elements, send input, and capture screenshots. The [browser guide](https://canonic.sh/testrun/docs/browser/) describes engine and host differences.
- Exercise page workflows with explicit frame and page selection, conditional waits, file transfer, and reusable app sessions. Capture evidence through screenshots, recordings, and viewer control on supported engines.

### Diagnostics and agents

- Collect logs, traces, test failures, and network evidence into investigations. Compare attempts and export the evidence needed for a report.
- Register Testrun with a coding agent using `testrun mcp setup`. CLI and MCP clients share the same background manager, so a selected test connection can survive a client exit.
- Read the guides offline with `testrun docs list`, `testrun docs search`, and `testrun docs read`.

### Downloads

- Portable x64 and ARM64 archives for Linux, macOS, and Windows. Linux archives include Canonic signatures. Windows and macOS downloads are offered without publisher signing. For platform requirements, see the [distribution guide](https://canonic.sh/testrun/docs/distribution/).
