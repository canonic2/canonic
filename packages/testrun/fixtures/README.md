# Testrun fixture apps

Each reusable app lives in `apps/<app>/`, with its own `testrun.yml` and
Markdown or YAML goals in `goals/`. Shared diagnostic faults live in
`shared/diagnostics/`. Protocol and unit-test inputs remain beside their tests.

| App | Goals | Prerequisite |
| --- | --- | --- |
| `native-ios` | Controls, reset and relaunch | Build and install the Xcode app on a selected iOS target |
| `native-android` | Controls, reset and relaunch | Build and install the Gradle app on a selected Android target |
| `expo` | Controls, reset and relaunch | Materialize, build and install the app; start its development server |
| `react-native` | Controls, reset and relaunch | Materialize, build and install the app; start Metro |
| `flutter` | Controls, reset and relaunch | Materialize, build and install the app |
| `web` | Corrected mode, caught exception and reset | Materialize one of the eleven frameworks and start its local server |
| `native-macos` | Explicit skip and manual UI review | Build the AppKit app; desktop UI goal automation is unavailable |
| `native-desktop` | Bounded C++ controls; explicit skip and manual UI review | Build the Windows/Linux fixture; desktop UI goal automation is unavailable |
| `cli` | Output, file creation and expected failure | Node.js |
| `terminal` | Prompt, typing, screen and exit assertions | Node.js and a supported PTY host |
| `mcp` | Tool result and expected tool error | Node.js |

The [app preparation guide](apps/README.md) contains native build and framework
materialization commands. Preparation copies the framework app's goals and
configuration into its generated `project/`. Generated native projects,
dependencies and build outputs stay outside the checked-in fixture sources.

## Run goals

Use a Testrun build supporting YAML workflows and Markdown goals. Run
from the selected app folder or pass its absolute path with `--root`.

```sh
testrun suite run --root /absolute/testrun/fixtures/apps/cli
testrun suite run --root /absolute/testrun/fixtures/apps/terminal
testrun suite run --root /absolute/testrun/fixtures/apps/mcp
```

Each of these apps has a Markdown goal and a YAML workflow. Both run from an
isolated copy of the source. Add `--tag workflow` to run only the YAML file.
Each project declares Node with `path_lookup: true`. Use
`--arg node=/absolute/bin/node` to select an installation. Keep `node` on
your `PATH` even when you supply this override.

CI runs these three commands on Linux and macOS with the build under test and
uploads the reports. Windows CI runs only the Windows browser profile tests, so
it doesn't cover these goals.

For mobile apps, build and install only the chosen fixture first, then pass
the exact target ID and installed package. Goals do not discover or install
apps implicitly. For example:

```sh
testrun suite run --root /absolute/testrun/fixtures/apps/native-android --arg device=android:SELECTED_SERIAL --arg app=com.example.acme.diagnostics
```

Flutter requires `app` explicitly because its generated Android and iOS
identifiers differ. Mobile goals use bounded controls with destructive actions
disarmed, then relaunch the same app. Select the default Debug state; Flutter's
`ACME_CORRECTED` must be false. These smoke goals do not exercise text input or
diagnostic capture; the acceptance harnesses have their own scope.

For web, run the copied goals from the prepared project with `--arg
url=http://127.0.0.1:SELECTED_PORT` and optionally `--arg engine=browser.firefox`
or `--arg engine=browser.webkit`. The default is `browser.chrome`.

The web and native Android examples also include a workflow. Use
`--tag workflow` to select it with the same arguments. The Android
workflow starts the installed fixture and reads its initial state. The
web workflow toggles the corrected mode checkbox in a fresh profile.

For native desktop controls, select only the `controls` tag and pass the built
test executable with `--arg controls=/absolute/acme-controls`. UI goals retain
their explicit skip until desktop UI automation exists; a skip is not a UI pass.

Keep reports outside fixture source trees with `--report-dir`. A goal file
describes checks; it does not establish that a device or framework has passed.
