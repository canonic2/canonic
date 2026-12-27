# Test command-line programs

Testrun can test a command-line program end to end: a one-shot command, an
interactive terminal program or an MCP server. Each run gets a fresh,
isolated directory seeded from fixtures you declare. Write checks as
[YAML workflows](workflows.md) or Markdown goals. Both run from your
terminal, from CI and from a coding agent through MCP.

Use it when you want to check what a user of your CLI sees: exit codes,
output, files the program writes, a full-screen terminal UI, or the tools
your MCP server publishes.

## Before you start

- Testrun installed on `PATH` ([Distribution](distribution.md)).
- A program to test that your project can build. The examples use a fictional
  `acme` CLI built into `target/acme`.
- macOS or Linux for the write guard. On Windows, runs use environment
  isolation only (see [Isolation](#isolation)).

## Try a program directly

On macOS or Linux, try `testrun connect --kind command --program /bin/echo -- hello`.
Read the output and exit status, then run `testrun disconnect --target TARGET_ID`
with the returned ID. No goal or project file is required.

Through MCP send `connect` with
`{"kind":"command","program":"/bin/echo","args":["hello"],"compact":true}`.
Commands wait up to one second by default. Use `waitMs` from 0 to 10000
(`--wait-ms` on the CLI). A running command returns a `wait` suggestion.
Check the exit code even when the tool succeeds. Follow the output cursor
with `observe` for more text. For an interactive prompt use `kind: "terminal"`
and wait for its text before typing. For `kind: "mcp"`, inspect the handshake
then send an `mcp_list` action with `what: "tools"`.

## Write your first goal

1. Declare the program and a fixture in `testrun.yml` at the project root:

   ```yaml
   version: 2
   projects:
     acme:
       root: .
       kind: cli
       cli:
         binaries:
           acme:
             path: target/acme
             build:
               command: [cargo, build, --bin, acme]
             version: [--version]
         fixtures:
           repo:
             files:
               README.md: "Acme\n"
             setup:
               - command: [acme, init, demo]
   ```

   `binaries.acme` is the program under test. Testrun runs its build command
   once per run, records its path, SHA-256 and version, and puts it first on
   `PATH` inside each run. The `repo` fixture starts from one file and runs
   `acme init demo` once; later runs reuse the result.

2. Create `goals/init.md`:

   ````markdown
   ---
   use: [repo]
   ---

   # Start a project

   `acme init` writes the project's name to `acme.toml`:

   ```toml file=want.toml
   name = "demo"
   ```

   ```goal
   run acme --version
   stdout matches '^acme \d+\.\d+\.\d+$'
   file acme.toml == want.toml
   ```

   ## Initialize it again

   ```goal
   run acme init again
   stdout contains 'Initialized again'
   ```
   ````

   Each line of a `goal` block is a step. `use: [repo]` seeds the working
   directory from the fixture, `run` starts the program, and the lines after
   it check what it did. A `run` whose exit you don't check must exit 0. The
   block marked `file=want.toml` is a file the goal compares against. The
   rest is for people and agents to read.

3. Run it:

   ```console
   $ testrun suite run
   ```

   Testrun builds `acme`, prepares the fixture, runs the goal in its own run
   root and prints each goal's outcome. The command exits 1 when a goal
   fails. A failing goal's run root is kept for inspection; its path is in the
   result.

## Write goals in Markdown

A Markdown goal is a file in `goals/` with a `goal` or `console` block. Testrun reads
these parts and ignores everything else:

| Part | Purpose |
| --- | --- |
| Front matter | What the goal needs: `use`, `args`, `secrets` and `tags` |
| Headings | Name the steps below them. A failure says which section it is in |
| ` ```goal ` | Steps, one per line. A goal can have several blocks; they run in order and share the same run |
| ` ```LANGUAGE file=PATH ` | A file placed in the working directory before the first step, exactly as written |
| ` ```review ` | Questions for a person or agent ([below](#leave-questions-for-a-reviewer)) |
| ` ```console ` | A transcript to check ([below](#run-readme-examples-as-tests)) |

Add `,ignore` after the language, as in ` ```goal,ignore `, to show a block
without running it. Testrun does not run `js` blocks; a goal that has one
fails until you mark it `js,ignore`.

### Pass arguments

Declare a goal's arguments in front matter and use them as `${{ name }}`:

````markdown
---
use:
  - repo branch=${{ branch }}
args:
  branch: main
  url:
---

```goal
run acme push --to ${{ url }}
stdout contains 'Pushed ${{ branch }} to ${{ url }}'
```
````

`branch` has a default. `url` has none, so the goal fails before it starts
unless you give it a value:

```console
$ testrun suite run --arg url=https://example.com
```

Values that every goal shares go in `testrun.yml`, and values for your own
machine in `testrun.local.yml`:

```yaml
    goals:
      args:
        url: https://staging.example.com
```

`--arg` wins over these files, which win over the goal's default. A value
always stays one word, even when it has spaces or quotes. It can fill in a
step's words but not the step's name or its conditions. To write a literal
`${{`, use `"\${{ name }}"`. Run variables such as `${WORK}` work inside a
value as they do in a step.

### Use secrets

List the names of secrets, never their values:

```yaml
---
secrets: [token]
---
```

Set the value in the environment as `TESTRUN_SECRET_` and the name in
capitals, with `-` written as `_`: here, `TESTRUN_SECRET_TOKEN`. When an agent
runs the suite through MCP, set it in the environment that starts the Testrun
MCP server; setting it in the agent's shell has no effect. Give it to the
program with `env ACME_TOKEN=${{ secrets.token }}`. Testrun shows `[SECRET]`
instead of the value in results, reports, evidence and snapshots, and doesn't
keep terminal recordings of goals that use secrets. A fixture can't take a
secret, because prepared fixtures stay on disk. If the goal fails, its kept
run root can still hold files where the program wrote the secret; use
`--no-keep-failed` to remove it.

### Leave questions for a reviewer

Some things need judgment, such as whether a message is clear:

````markdown
```review
Does the error say how to fix the problem?
```
````

When the steps pass, the goal reports `review` instead of `passed`, with its
questions. That doesn't fail the suite. `--report-dir` keeps the goal's
evidence so the reviewer can answer.

To ask about a picture, name a screenshot the goal takes:

````markdown
```review screenshot=members
Is every row aligned with its heading?
```
````

The goal fails to load if no `screenshot members` step takes it. With
`--report-dir`, the question's `screenshotPath` in the summary is the picture's
file.

## Snapshots

A snapshot keeps a command's whole result (command, exit code, stdout and
stderr) in a file beside the goal, so you don't write the expected text by
hand:

```text
snapshot as help acme --help
```

The first run fails because the snapshot is new, and writes
`goals/snapshots/init/help.snap.pending`. Review it, then accept it:

```console
$ testrun snapshot accept
```

Later runs compare against `help.snap` and write a new pending file when the
output changes. A snapshot file the goal no longer uses also fails the goal.

Before comparing, Testrun replaces changing values with placeholders: run
paths with `[ROOT]`, `[CWD]`, `[HOME]` and `[TMP]`, your own home directory
with `[HOST_HOME]`, timestamps with
`[TIME]` and loopback addresses with `[LOCALHOST]`. On Windows, `\`
becomes `/` and the `.exe` suffix is dropped, so write `acme[EXE]` to match
on every OS. In expected text, `[..]` matches any text within a line and a
`...` line matches any number of lines. `contains`, `matches` and `json` accept
either the placeholder or the real value. Add your own placeholders under
`cli.redact`:

```yaml
       redact:
         "[VERSION]": '\d+\.\d+\.\d+'
```

`--update-snapshots` writes changes in place for local work. It is refused in
CI (when `CI` is set) with `SNAPSHOT_UPDATE_REFUSED` and exit status 2, the
status for invalid arguments, so CI never updates a snapshot.

## Test a terminal program

A `terminal` step starts the program in a pseudo-terminal with a real
terminal emulator. Assertions read the emulated screen, not raw bytes:

```text
terminal --size 100x30 acme ui
wait text Projects within 5s
press Down Enter
wait text 'demo selected'
screen contains 'demo selected'
press Ctrl-C
wait exit
```

Always `wait` for what you expect instead of pausing for a fixed time. Keys
use names such as `Enter`, `Tab`, `Up`, `PageDown`, `F5`, single characters
and `Ctrl-`, `Alt-` or `Shift-` prefixes. `type` sends text, `paste` pastes
(bracketed when the program turned bracketed paste on), `resize 120x40`
resizes, `signal INT` signals the program
and `click 'Save'` clicks the first place that text appears on screen.
On Windows, Testrun leaves a short pause around each pressed key, because
programs there can take keys that arrive together for a paste. `resize` and
`signal` don't wait for those keys, so wait for the screen to show their
effect first.

Failed terminal goals keep an asciinema recording of the session with the
evidence.

## Capture terminal evidence

On an existing terminal or command, run
`testrun --target TARGET_ID observe --screenshot`. Through MCP use
`observe` with `{"targetId":"terminal:…","screenshot":true}`. Wait for the
text you expect before taking the picture. The reply keeps the observation
and adds `screenshot.path` for a PNG and `screenshot.framePath` for a
version 1 JSON frame. Agents also receive an image attachment. Large
attachments use a smaller preview. Both original files stay in Testrun's
private data directory after disconnect. A new capture removes terminal
artifacts older than seven days. Copy evidence you need to keep.
`missingGlyphs` counts symbols the bundled fonts could not draw. The
frame retains the original Unicode text.

In Markdown goals, give the screenshot a name. Use `on terminal` if you
also have a page open.

```text
terminal --size 100x36 acme ui
wait text Projects
screenshot projects
press Down
wait text Selected
screenshot selection
```

With `--report-dir`, look for `selection.png` and `selection.frame.json` in
the goal's evidence folder. A failed screen check or terminal interaction
also tries to save `failure.png` and its frame before teardown. Pair a
`review screenshot=selection` block with a named screenshot to link both
files from the report. Program pictures are unavailable in goals with
secrets or custom redactions. Those goals also omit terminal recordings.
A goal skips pictures that show the host home path, including run folders
under that path. Look in the transcript for a skipped failure capture.
Use non-sensitive fixtures. Images, recordings
and cell text can reveal any visible data.

The frame records where its contents came from.

| Source | What the image shows |
| --- | --- |
| `emulated` | The live pseudo-terminal's visible grid, including styled blank cells and the cursor |
| `synthetic` | An 80 × 24 console drawing of piped command output. It uses up to the last 16 KiB of stdout followed by the last 16 KiB of stderr, skipping a partial first line when possible. `truncated` indicates clipped output or scrollback. |
| `replayed` | The visible grid reconstructed from a local asciinema v2 recording |

To capture command output in a goal, put `screenshot NAME` after `run` with
no active browser or device. The command still runs with pipes and can
produce different output when connected to a terminal. An MCP server under
test has no terminal screen.

To inspect a recording at 1.5 seconds, run
`testrun snapshot render terminal-1.cast --at-ms 1500`. Omit `--at-ms` to
render its end. A program that has exited may already have cleared its
alternate screen. Playback uses only recorded output and resize events,
never launches the program, and accepts files up to 32 MiB.

### Configure the grid

Testrun renders with bundled DejaVu Sans Mono, using DejaVu Sans for
missing symbols. Complex scripts and unsupported characters can differ
from your desktop terminal. To match a terminal's geometry and defaults,
set `cli.terminal` in the project or its local overlay.

```yaml
terminal:
  cell_width: 8
  cell_height: 16
  font_size: 13
  foreground: [204, 204, 204]
  background: [0, 0, 0]
```

Dimensions are pixels. You can also set `palette` to an array of 16 RGB
triples. The emulator answers foreground, background and pixel size queries
using this profile. Captures support up to 65,536 cells, 8,192 pixels per
axis and 12 million pixels in total. Resize a larger terminal first.

## Test an MCP server

An `mcp` step starts the server and keeps one MCP session for the rest of the
goal:

```text
mcp acme mcp serve
list tools -> snapshot tools
call greet '{"name":"Ada"}'
result contains 'Hello Ada'
expect notification notifications/progress within 5s
call greet '{}'
result error tool
```

Use `mcp --url https://mcp.example.com/mcp` for a server that is already
running over Streamable HTTP. Every exchange must succeed unless a
`result error` step expects it to fail: without one before the next exchange,
the goal fails at the `call` with the server's error. To check the error's text
too, add `result contains` before or after `result error`. Failures have a
class:

| Class | Meaning |
| --- | --- |
| `transport` | The server process or connection failed |
| `auth` | The HTTP server refused the credentials (401 or 403) |
| `protocol` | A JSON-RPC error response, including invalid parameters, which many servers return for an unknown tool |
| `tool` | The tool ran and returned `isError: true` |
| `schema` | The tool's structured result does not match its output schema |
| `timeout` | No answer in time |

`expect notification`
asserts a message the server sent on its own, and `answer accept JSON`,
`answer decline` or `answer cancel` answers the server's next elicitation.

Run variables work in the JSON of `call`, `request` and `answer`. Use
`${WORK}`, the folder the goal starts in, for a tool that takes an absolute
path:

```text
mcp acme mcp serve
call show '{"path":"${WORK}/projects"}'
json result /structuredContent/path == '"[CWD]/projects"'
```

The session stays open while the goal uses a terminal, so you can approve
something at a prompt and then check it over MCP:

```text
mcp acme mcp serve
call request_access '{"name":"Ada"}'
terminal acme review
wait text 'Allow Ada?'
type y
press Enter
wait exit 0
call list_members
result contains Ada
```

A goal has one terminal and one MCP session at a time. Another `terminal` step
closes the earlier terminal, and another `mcp` step ends the earlier session
and starts a new one.

## Test a page in a browser

`open` starts a browser and loads a page. The steps after it use what a person
sees: a button called **Sign in**, a field labelled **Email**:

```text
use site
open browser.chrome ${ACME_URL}/sign-in
fill Email jo@example.com
fill Password ${{ secrets.password }}
click button 'Sign in'
expect heading 'Good morning, Jo'
click button Actions in row 'Sam Rivera'
expect dialog Member
press Escape
expect dialog Member is gone
```

Here `site` is a [service fixture](#fixtures) that serves the app and puts its
address in `ACME_URL`. A goal can also start the server itself with `terminal`,
wait until it's ready and then open its page.

Use `browser.chrome`, `browser.firefox` or `browser.webkit`. Each `open` starts
a separate headless browser with an empty profile and closes it when the goal
ends, so a goal never uses your own browser or its logins. Testrun downloads a
browser the first time you use it. Browser steps run on the hosts in
[Isolated browsers](browser.md). On Linux, check the
[Linux prerequisites](browser.md#linux-prerequisites) before opening a browser.

### Name an element

| Write | Finds |
| --- | --- |
| `button 'Sign in'`, `heading Members`, `tab General` | An element with that ARIA role and accessible name |
| `dialog` | The only element with that role |
| `text 'Settings saved'` | Text on the page |
| `field Email` | The form field with that label. `fill Email …` means the same |
| `testid save-button` | The element with that `data-testid` |
| `button Actions in row 'Sam Rivera'` | An element inside another one |
| `button Pay in frame Checkout` | An element inside the frame with that title, name or label |

A name has to match in full, including capital letters. `text`, and the name of
a `row` or `listitem`, match any part and ignore capitals. Write `/…/` for a
JavaScript regular expression, as in `tab '/^Members/'`; it has no flags, so it
is case-sensitive. Quote a name that has spaces or is also a keyword, such as
`button 'in'`.

Steps ignore what a person can't see. If a name fits more than one element, the
step fails and lists them. Say what holds the one you mean with `in`, or pick
one by position with `nth 2`.

### Check the page

`expect` waits up to 5 seconds for the page to get there. Add `within 20s` to
wait longer. With only an element, it checks that the element is visible. You
can also check that it `is gone`, `is enabled`, `is disabled`, `is on`,
`is off`, or `has VALUE` for a field. `expect url` checks the address, in full
or against a `/…/` pattern.

`click` and `fill` wait up to 10 seconds for the element to be ready, so you
don't need an `expect` before them.

### Use more than one page or program

Name a page with `as` when you need a second one, and switch with `on`:

```text
open browser.chrome ${ACME_URL} as owner
open browser.chrome ${ACME_URL} as guest
click 'Request access'
on owner
expect text 'New request'
```

A page without `as` is called `browser`. `on terminal` and `on mcp` switch to
the terminal or the MCP server. What you started or switched to last decides
where these steps go:

| Steps | Use |
| --- | --- |
| `close` | The current page, app, terminal or MCP server |
| `click`, `press` | The current page or app, otherwise the terminal |
| `wait`, `signal`, `exit`, `stdout`, `stderr`, `output` | The terminal or MCP server you started or switched to last; after `run`, `exit` and the output checks read that command |
| `type`, `paste`, `resize`, `screen` | Always the terminal |
| `list`, `call`, `request`, `answer`, `expect notification` | Always the MCP server |

### Follow a new tab or popup

`popup` switches to the page the current page just opened, such as a link with
`target="_blank"`, and calls it `popup`. Name it with `as`, and switch back with
`on`:

```text
click link Receipt
popup as receipt
expect heading Receipt
on browser
```

It waits up to 5 seconds, or `within`. It fails if the page opened no page, or
more than one: then follow each one right after the step that opens it.

### Answer a dialog

A JavaScript `alert`, `confirm` or `prompt` waits for its answer:

```text
click button Delete
dialog 'Delete Acme?' accept
click button Rename
dialog '/^Rename/' accept 'Acme 2'
click button Leave
dialog dismiss
```

The step that opens a dialog finishes as soon as the dialog shows. The text
after `dialog` is optional. It matches any part of the dialog's message,
ignoring capitals, or a `/…/` pattern. Text after `accept` is what
a `prompt` gets. The step waits up to 5 seconds for a dialog, or `within`. A
dialog nobody answers is dismissed after 30 seconds.

### Upload and download files

```text
upload Avatar file avatar.png
upload Attachments files a.txt b.pdf
download link Export to out/members.csv
file out/members.csv contains 'Sam Rivera'
```

`upload` attaches files from the working directory to the file input with that
label, even one the page hides behind its own button. Each file can be up to
4 MiB. `download` clicks the element, waits up to 30 seconds for the file and
writes it to a path in the working directory, where the file checks read it.
The browser must start a download. If WebKit opens a CSV as text, use a
same-origin link with a `download` attribute, such as
`<a href="/members.csv" download="members.csv">Export</a>`.

### Keep a value for later steps

`save` keeps what an element shows, or the page's address, for later steps to
read as `${NAME}`:

```text
save field 'Order number' as ORDER
save url as RECEIPT
run acme order show ${ORDER}
goto ${RECEIPT}
```

A field gives its value; anything else gives its text. Programs started after
`save` see the value in their environment too.

### Keep a screenshot

`screenshot NAME` saves the page as `NAME.png` in the goal's evidence, also when
the goal passes. A step that fails on a page keeps the page's text and a
`failure.png`. Testrun can't hide a secret in an image, so a goal with secrets
doesn't keep `failure.png`. Don't use `screenshot` while a secret shows.

## Test an app on a phone

`open` with a device's target ID and an app ID starts the app on that iPhone,
iPad, simulator, Android device or emulator. The same steps as on a page then
use what a person sees:

````markdown
---
args:
  device:
  app: com.acme.app
---

```goal
open ${{ device }} ${{ app }} install build/Acme.app
click switch 'Corrected mode'
expect switch 'Corrected mode' is on
relaunch
expect text 'Launch 2' within 20s
```
````

Pass the device with `--arg device=simulator:UDID`. Find target IDs with
`testrun target list`; Testrun never picks a device for you. The target has to
be written in the goal or come from `${{ … }}`, because Testrun tells a device
from a browser when it reads the goal.

- `install PATH` removes the app and its data, then installs the `.app` or
  `.apk` at that path, relative to the project, so each run starts fresh.
  Without it, the app installed on the device starts with its own data.
- `open` boots a simulator or an emulator listed as `android:avd:NAME` that
  isn't running, and stops it when the goal ends. A physical iPhone connects
  through its XCTest runner, which [iOS](ios.md) sets up. Signing comes from
  the suite's selected `--root` and `--config`, including its local overlay,
  before the host default.
- `relaunch` quits the app and starts it again. `goto URL` opens a link in the
  app, such as a deep link.
- `click` taps, `fill` taps a field and replaces its text, and `press` sends a
  key: `Enter`, `Escape`, the arrows, `back` and `home_screen` on Android, or a
  letter with `Meta-`, `Ctrl-`, `Alt-` or `Shift-`.
- `swipe up|down|left|right` moves a finger across the screen. `scroll to
  ELEMENT` swipes until the element shows, up to 12 times; add a direction to
  scroll the other way, as in `scroll up to text 'Today'`.
- `expect`, `save`, `screenshot` and `close` work as on a page.

On Android, `fill` needs an enabled text field with a unique identifier or
label. Testrun resolves the field again after the tap and verifies that it
has focus. Physical iOS through XCTest cannot replace text, send key chords
or open URLs. A refused replacement leaves the field untouched when the
target cannot support it.

An incomplete accessibility tree cannot confirm that an element is gone.
The iOS simulator reports partial coverage, so use a positive check for the
next screen there. When traversal is cut short, Testrun also cannot confirm a unique match.

Elements use the app's accessibility labels. A role names what the platform
reports: `button`, `switch`, `checkbox` (which also finds a switch), `textbox`
(any text field), `img`, `alert`, and `row` or `listitem` for a list's cells.
`text` finds any element whose label contains the text, and `testid` its
accessibility identifier. When a label repeats a smaller element's, such as a
row that repeats its title, the smaller one is found. A phone has no frames.
Elements off the screen don't match, so scroll to them first.
Physical iOS reads the opened app's tree; other mobile targets read the
display's frontmost app. Text an app does not expose to accessibility cannot
be found by these steps.

A goal holds each device it opens until it ends, so two goals never use one
device at the same time; the second waits. A goal disconnects only a device it
connected. A step that fails in an app keeps the screen's labels and a
`failure.png`.

## Drive a program from an agent or the CLI

The same targets work interactively through `connect`. From the CLI:

```console
$ testrun connect --kind terminal --program acme --fixture repo -- ui
```

`connect` prints the target ID, such as
`terminal:6f1c2a4e-…`. Pass it to the next commands with `--target`; here
`$TARGET` holds it:

```console
$ testrun --target "$TARGET" wait '{"text":"Projects"}'
$ testrun --target "$TARGET" act '{"action":"press","keys":["Down","Enter"]}'
$ testrun --target "$TARGET" observe
$ testrun --target "$TARGET" disconnect --save-goal goals/explored.md
```

`connect` also returns the run's environment, the binary's digest
and version, the fixture digest and the isolation that applied. Paths under
your home directory, such as entries of the inherited `PATH`, appear as
`[HOST_HOME]` in `connect` and `status` results, even when you run Testrun
with `HOME` set elsewhere. `observe`
returns output since a cursor, or the terminal screen. `wait` waits inside
Testrun for exactly one of `text`, `regex`, `idleMs`, `exit` or an MCP
`message` and says whether the program `settled`, is `still_running` or was
`killed`.

A `wait` returns the newest output that no earlier `connect`, `observe` or
`wait` result returned. Everyone using the target shares that position. To
read output again, call `observe`, which returns the newest output, or set
`cursor` to an earlier `nextCursor` to get what follows it. In both tools,
`truncatedBefore` says older output was left out. Two more fields keep a
`wait` result small:

- `limit` caps the bytes of output, up to 65536.
- `compact: true` returns a terminal's screen without styles or raw output,
  and another program's output text without the separate `entries`.

```console
$ testrun --target "$TARGET" wait '{"text":"Projects","compact":true}'
```

A program that was already running when you updated Testrun keeps the `wait`
behavior of the version that started it. Connect it again to use these
fields.

When an `act` action is refused, the error names the failed action's `index`,
the results of the actions before it in `completed`, and whether the failed
action may have sent input in `dispatched`. Refusals such as `MOUSE_DISABLED`
or `PROGRAM_EXITED` send nothing and report `dispatched: false`.

`--save-goal` writes everything you did as a Markdown goal, with a `wait` before
each action in place of a pause, so you can replay the session. Where you
acted on what you observed rather than on a `wait`, the saved wait is the
terminal's cursor line, such as `wait text 'Name:'`. When the cursor line is
blank, it's the last line on screen without a leading prompt such as `>` or
`$`, because a replay can print that prompt elsewhere; a line that is only a
prompt becomes `wait idle 200ms`. Review the saved waits before you commit
the goal: your own `wait` steps are the most precise. Text given
with `connect --stdin` becomes the goal's stdin file, a terminal session ends
with its `wait exit CODE`, and each finding becomes a `violation` step, or
`violations none` when there were none.

Through MCP, agents use the `connect` tool with `kind` (`command`,
`terminal` or `mcp`), then `act`, `observe`, `wait`, `status` and
`disconnect`, and `suite_run` and `snapshot_accept` for goals.

## Fixtures

A fixture is the starting state of a goal's working directory:

| Field | Meaning |
| --- | --- |
| `tree` | A directory, relative to the project root, copied in first |
| `files` | Inline files: path → contents |
| `setup` | Commands run once, in isolation, to finish the fixture |
| `extends` | Another fixture to start from |
| `params` | Defaults for `{{name}}` in setup arguments, environment and file contents; override with `use repo branch=dev` |
| `env` | Variables every program in the goal receives |
| `service` | A helper server instead of files (below) |

Testrun stores a prepared fixture under a digest of everything that went into
it: files, setup commands, parameters, platform and, for fixtures with setup,
every declared binary. Setup finds declared binaries first on `PATH`, as goals
do. When nothing changed, goals reuse the fixture without running setup again;
rebuilding `acme` prepares fixtures with setup again. Each goal gets a
copy-on-write clone (APFS `clonefile`, btrfs/XFS reflinks, otherwise a copy),
so goals never see each other's changes. Prepared fixtures unused for 14 days
are removed.

A service fixture starts a helper, such as a mock API, once per suite run on a
free port:

```yaml
         fixtures:
           api:
             service:
               command: [target/acme-mock, --port, "{port}"]
               env_var: ACME_API_URL
```

Goals that `use api` receive its URL in `ACME_API_URL`, and the URL is
written as `[LOCALHOST]` in compared output. The URL is
`http://127.0.0.1:{port}` unless you set `url`, for example to add a path.

Testrun waits up to 30 seconds for the service to accept connections on its
port. Set `ready_timeout_ms` (100 to 600000) for a service that starts more
slowly.

## Isolation

Every run gets its own run root with a fresh `HOME`, XDG directories,
`TMPDIR` and working directory. The environment starts empty except for
`PATH` and predictable defaults: `TZ=UTC`, a UTF-8 locale,
`SOURCE_DATE_EPOCH`, `TERM`, and Git settings that keep Git inside the run
root. Commands and MCP servers also get `COLUMNS=80` and `LINES=24`; a
terminal program reads its size from its PTY, as in a real terminal, so it
sees the new size after a `resize`. Add variables with `environment.env`, or pass named
host variables through with `environment.inherit_env`. Set
`environment.home: strict` to make `HOME` a path that doesn't exist.

Each run is its own process group (a job object on Windows). Processes still
running after the program exits are reported as leftovers and stopped; assert
none with `leftovers none`.

On macOS and Linux a write guard is on by default (`isolation: auto`):

- Writes outside the run root fail. On macOS each blocked write becomes a
  finding naming the path, and the goal fails at the line of the program that
  tried it unless a step expects it: `violation write /Users/acme/.acmerc`
  or, as saved goals write it, `violation write '[HOST_HOME]/.acmerc'`.
  Allow extra paths with `environment.writable`.
- Network access goes through a Testrun proxy that allows only the hosts in
  `environment.network.allow` (exact, or `*.example.com`). Other hosts become
  `network` findings.
- On macOS, the keychains and other programs' Unix sockets (such as
  `docker.sock` or an SSH agent) are out of reach; an attempt becomes a
  `keychain` or `network` finding.
- On macOS, and on Linux kernels with Landlock ABI 4 or later, a guarded
  program can connect only to the proxy and service fixtures on loopback, so it cannot reach a local server it started itself on another
  port. Declare such a server as a service fixture instead.
- On Linux the guard uses Landlock, or bubblewrap where Landlock is missing.
  Linux cannot report what it blocked, so findings appear only on macOS, and
  bubblewrap applies neither the network allowlist nor the loopback limit.

Set `isolation: guard` to refuse hosts without a guard, or `environment` to
skip it. Windows has no write guard; `auto` uses environment isolation there
and says so in the result.

For untrusted programs or hermetic Linux runs, `isolation: container` runs
each program in a Docker or Podman container:

```yaml
       environment:
         isolation: container
         container:
           image: debian:stable-slim
```

The binary must run inside that image, so on macOS and Windows it must be a
Linux build. Containers have no network unless `environment.network.allow`
lists a host; any entry turns on the runtime's ordinary network for every
host, without the proxy or `network` findings.

Programs started with `launchctl` on macOS run outside the run and are not
reported.

## Run suites in CI

```console
$ testrun suite run --shard 1/4 --retries 1 --report-dir test-results
```

| Flag | Effect |
| --- | --- |
| `--shard INDEX/TOTAL` | Run one stable part of the goals |
| `--jobs N` | Goals at once; default: up to 8 |
| `--retries N` | Retry failed goals, 0 to 5 times; a goal that passes on retry is reported as flaky |
| `--tag NAME`, `--filter TEXT` | Select goals by tag or path |
| `--arg NAME=VALUE` | Give goals an argument; a name no goal declares is refused |
| `--report-dir DIR` | Write `junit.xml`, `ctrf.json`, `summary.json` and evidence for goals that failed, need a review or took a screenshot |
| `--no-keep-failed` | Remove failed goals' run roots too |

The evidence for a goal holds each program's arguments and
environment, the variables it did not receive, the working directory's added,
changed and removed files, findings, leftovers, terminal recordings and a
transcript of the programs' output and a Markdown goal's MCP requests and
replies. Evidence is redacted like compared output, and no
evidence file or finding shows your home directory: paths under it appear as
`[HOST_HOME]`. The summary names the shard only when you ran one.

When a `contains`, `matches`, `empty`, `json` or `result error` check fails,
`actual` in the failure shows the text or MCP reply it read. For a long text it
shows the start and the end, and `actualPath` names the evidence file with up to
1 MiB of it.

You can use the same report directory again. Each run replaces the reports and
the evidence of the goals it ran. Evidence of goals it didn't run stays, and so
do files you added.

Goals are reported by their path relative to the project root, whether you
named them relatively or with an absolute path, so the baseline matches
either way. JUnit has no "fixed" or "review" status, so it reports a `fixed`
goal as a failure and a `review` goal as skipped, with its questions.

`suite run` exits 1 when the suite fails. With `--json` it prints only the
suite report; read `state` and each goal's `outcome` from it.

Under GitHub Actions, failures also appear as annotations on the failing goal
line and in the job summary, which counts each outcome, including `fixed`.

Suite settings in `cli.suite`:

| Setting | Effect |
| --- | --- |
| `retries`, `jobs`, `timeout_ms` | Defaults for the flags and the per-goal timeout (default 300 s) |
| `fail_on_flaky` | Fail the suite when a goal is flaky |
| `baseline` | A file listing goals expected to fail, one path per line. They report `known`; one that passes reports `fixed` and fails the suite until you remove it |
| `keep_failed_days` | Days to keep failed run roots (default 7) |

Tag a goal with `tags: [quarantine]` to run it without letting it fail the
suite.

Goals live in `goals/` at the project root. To keep them elsewhere, or to add
other files, set `goals.paths` in `testrun.yml`:

```yaml
    goals:
      paths: [goals, README.md]
```

## Run README examples as tests

Markdown files with `console` blocks run as goals when they are in `goals/` or
listed in `goals.paths`:

````markdown
```console
$ acme --version
acme [..]
$ acme init
? 2
usage: acme init NAME
```
````

`$` lines are commands; the lines after them are the expected output, and
`? CODE` the expected exit code (default 0). Mark a block `console,ignore` to
skip it, and add goal steps with comments such as `<!-- testrun: use repo -->`.
In a page without a `goal` block, every other block is only for readers.

## Step reference

Words split on spaces; quote with `'…'` (literal) or `"…"` (with `\n`, `\t`,
`\e`, `\$` and `\xHH` escapes). Lines that start with `#` are comments. Start a line with conditions to run it only when
they hold, such as `[macos]`, `[!windows]`, `[exec:git]`, `[env:CI]`,
`[guard]`, `[net]` or `[container]`. `!` before an assertion negates it.

| Step | Effect |
| --- | --- |
| `tag NAME…`, `timeout DURATION` | Goal tags and time limit |
| `skip [REASON]` | Skip the goal, usually behind a condition: `[!exec:git] skip` |
| `use FIXTURE [NAME=VALUE…]` | Seed the working directory |
| `env NAME=VALUE`, `cd DIR` | Set a variable or the directory for later programs |
| `run [--stdin FILE] PROGRAM ARGS…` | Run a command to completion |
| `snapshot [as NAME] PROGRAM ARGS…` | Run a command and compare its whole result with a snapshot |
| `exit CODE`, `exit nonzero` | Check the last command's exit |
| `stdout`, `stderr`, `output`, `screen`, `result` + `contains TEXT`, `matches RE`, `== FILE`, `snapshot NAME`, `empty` | Check text |
| `file PATH` + the same checks or `exists` | Check a file in the working directory |
| `tree DIR == WANT_DIR` | Compare two directories |
| `json stdout /pointer == JSON` | Check a JSON value (also `stderr`, `result`, `file:PATH`) |
| `violations none`, `violation write PATH`, `violation network HOST`, `violation keychain SERVICE`, `leftovers none` | Check isolation findings |
| `terminal [--size COLSxROWS] PROGRAM ARGS…` | Start a terminal program |
| `wait text\|regex\|idle\|exit [CODE]\|notification … [within DURATION]` | Wait for a condition |
| `type`, `paste`, `press`, `resize`, `signal`, `click TEXT [nth N]`, `close` | Terminal input and stop |
| `mcp PROGRAM ARGS…`, `mcp --url URL` | Start an MCP session |
| `list tools\|resources\|templates\|prompts`, `call TOOL [JSON]`, `request METHOD [JSON]` | MCP requests; add `-> snapshot NAME` to snapshot the result |
| `result error [CLASS]`, `expect notification METHOD`, `answer …` | MCP assertions and elicitation answers |
| `open browser.chrome\|firefox\|webkit URL [as NAME]` | Start a browser and load a page |
| `open TARGET APP [install PATH] [as NAME]` | Start an app on a phone, tablet, simulator or emulator |
| `on NAME` | Switch to an open page or app, or to `terminal` or `mcp` |
| `goto URL`, `reload` | Load another page, or this one again; in an app, `goto` opens a link |
| `relaunch` | Quit the app and start it again |
| `click ELEMENT`, `fill FIELD VALUE`, `press KEY…`, `close` | Use the page or app, or close it |
| `swipe up\|down\|left\|right`, `scroll [DIRECTION] to ELEMENT` | Move an app's screen |
| `expect ELEMENT [is visible\|gone\|enabled\|disabled\|on\|off] [within DURATION]`, `expect FIELD has VALUE` | Wait for an element's state |
| `expect url URL\|/PATTERN/ [within DURATION]` | Wait for the page's address |
| `popup [as NAME] [within DURATION]` | Switch to the page the page opened |
| `dialog [MESSAGE] accept [TEXT]\|dismiss [within DURATION]` | Answer the page's JavaScript dialog |
| `upload FIELD file\|files PATH…`, `download ELEMENT to PATH` | Attach files to a file input, or keep a downloaded file |
| `save ELEMENT\|url as NAME` | Keep a value for later steps as `${NAME}` |
| `screenshot NAME` | Keep a picture of a page, app, terminal or command output |

`ELEMENT` is `[KIND] NAME [in KIND NAME]… [in frame NAME] [nth N]`, described in
[Name an element](#name-an-element).

Durations use `ms`, `s` or `m`.

## Troubleshooting

| Problem | Fix |
| --- | --- |
| `GOALS_NOT_FOUND` | Testrun found no goal to run. Create `goals/` with a goal in it, name a goal file or directory, or set `goals.paths` in `testrun.yml` |
| `GOAL_FORMAT` | The file uses the `.goal` format from Testrun 0.23. Rename it to `.md`, put its steps in a `goal` block, and turn each `-- PATH --` section into a block marked `file=PATH`. Move its snapshots if you move the file |
| `GOAL_SYNTAX` | The message names the line. In front matter, write a `use` entry that has `${{ name }}` on its own `- ` line, because YAML doesn't allow `{` in an unquoted `[…]` list |
| `BINARY_NOT_DECLARED` | Declare the program under `cli.binaries`, pass a path such as `./target/acme`, or set `path_lookup: true` to test the copy on `PATH` |
| `BINARY_BUILD_FAILED` | The result holds the build command's last output; fix the build or its command |
| A goal fails with a `write` finding | The program wrote outside its run root. Fix the program, expect it with `violation write PATH`, or allow the path with `environment.writable` |
| `WRITE_GUARD_UNAVAILABLE` | Use `isolation: auto` or `environment`, or run on macOS or Linux |
| `SNAPSHOT_UPDATE_REFUSED` (exit status 2) | Run `testrun snapshot accept` locally and commit the snapshots |
| A terminal goal times out on `wait` | Open the kept run root and the `.cast` recording from `--report-dir` to see the screen |
| A step says an element `matches 2 elements` | Say what holds the one you mean, such as `in row 'Sam Rivera'` or `in dialog Member`, or add `nth N` |
| `The page shows no …`, or an element `is on the page but hidden` | Check the name and its capital letters in the failure's page text. If something hides the element, do what reveals it first, such as opening its menu |
| `Cannot start chrome: Browser launch requires …` | Check the [supported hosts](browser.md) and CPU architecture. On Linux, use x86_64 and check the [browser prerequisites](browser.md#linux-prerequisites) |
| `The page showed no dialog …` or `The page opened no new page …` | Put `dialog` or `popup` right after the step that opens it, and add `within` if the page takes longer |
| `The screen shows no …` in an app | The element may be off the screen: add `scroll to ELEMENT` first. Compare its name with the labels the failure lists |
| `another goal used DEVICE until the goal's time ran out` | Another goal held the device the whole time. Give each goal its own device, or run them with `--jobs 1` |

Related: [Configure several projects](configuration.md),
[CLI output](cli.md), [AI agents (MCP)](mcp.md).
