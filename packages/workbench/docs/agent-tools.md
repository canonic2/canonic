# Agent tools

Workbench lets a coding agent render your pages, inspect their structure and
styles, check problems, and exercise interactive states. Captures use private
browser pages. `view set` is the command that changes the user's canvas.

## Connect an agent

Check that your terminal and agent can find the
[Workbench command](extension.md#the-workbench-command). In a project where
Hub already publishes Workbench, use that connection. To configure agents,
run this in the project folder.

```sh
workbench setup --select
```

Ordinary `workbench setup` prepares project files without changing agent
settings. Use `workbench mcp setup` for registration only. Choose the agents
to configure and review the paths, launch command and tool
approvals before applying. Project scope is the default. A project configured
for Hub offers a server definition for `hub`, which publishes it to the agents
each developer selects. The picker shows the available agents and
identifies any that require user-scope or manual setup.

For an explicit, noninteractive workflow, inspect first:

```sh
workbench setup --agent claude --agent codex --dry-run --json
workbench setup --agent claude --agent codex --yes --json
```

For Claude Code, Codex, Gemini CLI, and GitHub Copilot CLI, setup also installs
the prompt hook `workbench hook user-prompt` (`UserPromptSubmit` for Claude Code
and Codex, `BeforeAgent` for Gemini CLI, `userPromptSubmitted` for Copilot CLI).
It supplies the current canvas reference on each prompt while a canvas is open,
formatting stdout for the invoking host (plain text for Claude Code and Codex,
JSON `hookSpecificOutput.additionalContext` for Gemini CLI, JSON
`additionalContext` for Copilot CLI; `--format` overrides auto-detection).
Codex uses `.codex/hooks.json` beside its MCP configuration; Claude Code uses
`.claude/settings.local.json` in project scope and `~/.claude/settings.json` (or
`$CLAUDE_CONFIG_DIR/settings.json`) in user scope; Gemini CLI uses `.gemini/settings.json` (or
`$GEMINI_CLI_HOME/.gemini/settings.json` in user scope); Copilot CLI uses
`.github/hooks/workbench.json` in project scope and
`~/.copilot/hooks/workbench.json` (or `$COPILOT_HOME/hooks/workbench.json`) in
user scope. A Hub definition includes this hook for the host to publish to those
agents. Other agents use `view_show`.

Setup edits only Workbench's server entry, its owned approval rules and prompt
hook, keeping other servers, settings and hooks. Rerun it to repair an owned
registration without adding duplicate hooks. `--remove` removes the selected
owned registration and hooks; equivalent hooks already present before setup
remain unowned. It refuses conflicting external edits.
If all explicitly selected agents already have the exact Workbench launch
entry, Workbench can use that connection without claiming ownership,
installing hooks or changing permissions. Leave its management with the
original publisher. If the entries differ, review the command, arguments
and environment with that publisher before switching.
`--scope user` explicitly chooses personal configuration, and `--project`
selects another project. The launch command is `workbench mcp serve` in both
scopes, so agents must find `workbench` on `PATH`.

Tool approvals are reviewed separately. `project_setup` can write files and
is excluded from the default approval set.
Existing saved choices remain in effect on repair and are labeled in the picker.
Run `workbench setup --agent codex --reset-tool-permissions` to restore current
defaults; add `--dry-run --json` to preview without writes. Reset conflicts with
`--remove` and retains normal setup authorization. You can also use
`--tool-permissions` to open the permissions picker before applying setup.

Then reload or reconnect the agent and approve its prompt hook if requested. Inspect
the agent's MCP server list to confirm Workbench connected. With a canvas open,
run `workbench view show --json` from that checkout to check the current reference,
and `workbench hook user-prompt` to check prompt-hook output. Then ask the agent
which Workbench page is open; it should name the selected page and scenario.
A hook with no open canvas prints nothing. A failed host connection, a missing
canvas and a successful registration are separate states.

Configure your MCP client to run `workbench mcp serve` from a folder inside
the project. The server finds `workbench.yaml` or `.config/workbench.yaml` in
that folder or an ancestor. To choose a project explicitly, pass
`--project /path/to/project`; to use another manifest, pass
`--config /path/to/workbench.yaml` with an absolute path. A `--config` file
that is missing fails each tool with `config_not_found` rather than falling
back. The CLI agent commands (`workbench page`, `workbench config show` and
the others) take the same two options.
The `workbench` command must be on `PATH`. Page rendering requires the
Workbench browser runtime on the host; `capture_unavailable` explains a
missing runtime or unsupported host.

After VS Code activates a compatible Workbench update, an active MCP session
uses the new tool implementations once its current calls finish. Open page
handles and captures stay with the same connection. If the MCP server log
reports a contract change, reconnect the Workbench server in your agent to
load the update.

Run `workbench mcp serve --check` to validate and print the installed tool
catalog as JSON without opening the MCP transport or starting a project manager.

The CLI exposes the same operations. Add `--json`
for its structured result. From your project root, pass a known page source
path directly.

```sh
workbench page screenshot pages/pricing.html --size mobile --json
```

For “this screen”, call `page_screenshot {}` to render the selected target
privately. A private render starts from the configured state, so unsaved
form input on the canvas won't appear. When multiple canvases are open,
read `view_show` and confirm the target. `page_inspect`, `page_snapshot`,
`page_console` and `page_check` also accept the current selection.
`config_show` lists pages. Pass `page` for its scenarios, sizes and lenses
or `details: true` for all variants. A layered image page's scenarios are the
pages of its file, each with the ids of its `artboards`. `page_list` lists
open private sessions.

For a new project, `project_setup` creates missing files in the connected
folder. Use `dryRun: true` to preview changes, `starter: true` for an
example, or `page` to list existing HTML in a new manifest. It never
registers agents. Pass the returned target directly to `page_screenshot`.
A target names a `page`, optionally a `space`, `scenario`, `artboard`,
`iteration`, `lens`, and `size`. Use `width` and `height` instead of `size`
for explicit CSS dimensions. The CLI takes these as flags. Set
`--color-scheme light` or `--color-scheme dark` on private page renders that
accept it to check CSS media preferences. Use `--scenario` for a declared page
variant. If several spaces contain the page, supply `--space` with the space's
key in `workbench.yaml`, such as `web`, or its generated ID from `config show`.

## Read the Workbench workflow

The server publishes the `canonic-workbench` skill, covering authoring,
configuration and review workflows. A host with native Skills-over-MCP support
can discover it through the standard Skills methods. Other resource-capable
clients can list resources and read:

```text
skill://workbench/canonic-workbench/SKILL.md
```

Ask your agent to read it with MCP `resources/read`. It is bundled
with the executable and available without a project or running manager.
Reading it does not install instructions, activate a skill or grant tool
permissions. Your host owns skill loading and approval. Existing local skill
copies are not changed by the server.

## Read the bundled guides

The CLI includes a copy of the guides from its own build. Read them from any folder:

```sh
workbench docs list
workbench docs search screenshot
workbench docs read extension.md
```

Agents can use the matching MCP tools `docs_list`, `docs_search`, and `docs_read`.
The CLI and MCP documentation tools do not start a project manager.
Pass `--path` to search within one guide. CLI `--cursor` and `--limit` control
pagination. List and search default to 50 rows and accept up to 100. Read
defaults to 100 lines and accepts up to 400. Pass `next_cursor` back as `cursor`
with the same filters until it is null. A cursor binds the query and guide build.
If you get `invalid_cursor`, start again without it.

Pages stop at 256 KiB of serialized rows or lines, allowing one larger first
item within transport bounds. Search may return a continuation to an empty final
page. In read results, `start_line` reports where the returned text starts.
Human output prints the next command. Use `--json` for the structured fields.

## Open a page in an external browser

Call `page_resolve` with a `target`, or run `workbench page resolve` from the
project you want to open:

```sh
workbench page resolve pages/pricing.html --scenario annual --json
```

Workbench returns the complete `url` and the resolved `target`, including the
space and the defaulted variant fields. Pass `url` verbatim to your browser.
Without `--json`, the CLI prints the URL on its own. Resolution uses the live
address for the selected space and works without the Workbench browser runtime
or a private page handle. To reproduce the target's viewport and appearance,
apply its returned `width`, `height`, and any `colorScheme` in the browser.

The MCP connection holds the space until it disconnects. The CLI holds the
space for the project manager's lifetime, including its five-minute idle grace
after the last client disconnects. Resolve again after the space or its manager
restarts. If Workbench reports `manager_upgrade_required`, reconnect after
restarting the manager with the current Workbench version. For an ambiguous
page, choose a space from `config_show` and include its `key` or `id` as the
target's `space`.

## Check a page

```sh
workbench page check pages/pricing.html --sizes mobile,laptop --json
workbench page inspect pages/pricing.html --selector h1 --properties font-size,color --json
workbench page snapshot pages/pricing.html --size mobile --json
workbench page console pages/pricing.html --json
```

`page_check` runs build, console, layout and accessibility checks. A clean MCP
result is `{"ok":true}`. Request `details: true` for the full report. Use
`--checks build,console` to select checks. Problems carry a severity, message
and target; compiler diagnostics include their source file and range when
available. `ok` means there are no errors; warnings can still need review.
Layout checks identify document overflow, clipped elements, truncated text,
overlapping controls, failed images and controls smaller than 24 × 24 CSS
pixels. Intended clipping and layered controls can produce warnings.

The accessibility check runs [axe-core](https://github.com/dequelabs/axe-core)'s
WCAG 2.2 level A and AA rules on the rendered page, at each size and scenario
you ask for. To run it alone:

```sh
workbench page check pages/pricing.html --sizes mobile,laptop --checks accessibility --json
```

- Text below 4.5:1 contrast, or 3:1 for large text, is an error. `contrast`
  gives the measured and required ratios and both colors.
- A button, link or form field without an accessible name is an error.
- A field whose own border and fill stay below 3:1 is a warning, as is
  anything the rules can't decide, such as text over an image or gradient.
- `kind` is the rule, such as `color-contrast`, and `wcag` lists its success
  criteria, such as `1.4.3`.

Automated rules cover only part of WCAG. A clean result doesn't make a page
accessible: still check keyboard use, focus order, reading order and whether
names and text make sense. Frames inside the page aren't checked, nor are
rules about the whole document, such as its title and language.

`page_inspect` returns up to 20 matching elements, their selectors, accessible
roles and names, border boxes in document CSS pixels, and computed styles.
Use `--role button --name 'Send message'` for an accessible name instead of
a selector. `matched` and `more` disclose additional matches.
`page_snapshot` returns the accessibility tree and readable text.
`page_console` reads errors and warnings by default; `--levels` selects other
levels and `--after` reads entries following an earlier `last` sequence.

## Capture sizes and compare views

```sh
workbench page sheet pages/pricing.html --sizes mobile,laptop --json
workbench page compare --a '{"page":"pages/pricing.html","size":"mobile"}' --b '{"page":"pages/pricing.html","scenario":"dark","size":"mobile"}' --json
```

`page_sheet` returns one labelled PNG with the requested sizes. Without
`--sizes`, it uses every supported size, up to 12. Its base target cannot
include a size or explicit dimensions. Fit and Resizable use 1440 × 900
when there is no canvas to measure; filled axes use the corresponding
dimension. Each entry in `sizes` includes its target and console problems.

`page_compare` takes two JSON targets or page handles and returns A, B and
their difference side by side. Both must have the same CSS dimensions.
`changed` is the fraction of visibly different pixels, from 0 to 1, at one
device pixel per CSS pixel. Comparison uses a white background and exact
pixel equality. `bounds` contains up to 20 region boxes in those pixels;
nearby changes can share a box. Each side includes its console problems.

Both tools return `file`, the full-resolution PNG, and a capture `resource`.
MCP also receives a smaller inline image fitting 1,568 pixels. Composition
refuses pictures beyond 32 megapixels, 16,384 pixels per edge, 12 MiB of input
PNGs, or a 16 MiB output PNG; request fewer or smaller sizes when refused.

For one page, use `--full-page` for the full document or `--clip '#selector'`
for one element. `--clip` also accepts a JSON rectangle with `x`, `y`, `width`,
and `height` in CSS pixels.
Use `--device-scale-factor 2` or `--device-scale-factor 3` for denser CLI
captures, or set `deviceScaleFactor` in MCP. The range is 1 to 3 and the
default is 1. Each capture can be up to 32 megapixels and 16,384 pixels per
edge. `--save` also writes that screenshot into
`.canonic/.handoffs/`. The MCP catalog marks `page_screenshot` as write-capable
because it supports saving. Other captures are temporary and go in a private
folder in the system's temporary folder, or in `CANONIC_WORKBENCH_HOME` when it
is set. MCP captures last for their connection, while CLI captures keep the
project's newest 50. The system can clear its temporary folder sooner, so use
`--save` for a screenshot you want to keep.

`page_screenshot` includes `warnings` when every captured pixel is the same
colour. The image is still returned: a blank page can be intentional. If the
page should show content, try `page_start` and capture its returned page handle
again. Normal captures omit `warnings`.

Readiness waits for eager images even before they have a layout size. Lazy
images outside the viewport or clipped out by a scrolling container do not
block capture. Scroll them into view before capturing that part of the page.

## View a capture in chat

When your chat host supports MCP Apps, `page_screenshot` can display a page
preview beside its result. Use **Zoom** to fit the captured image or view it
at 100% or 200% of its image pixels. **Full resolution** loads the retained PNG
when the host supports resource reads. If it has expired or exceeds the
resource limit, ask the agent to capture again or use the returned file.

**Refresh** takes another screenshot with the original arguments, except that
it does not save the capture into handoffs. It requires the host to support
tool calls from the preview. Captures use the same private browser and leave
your canvas alone.
An open page handle keeps its existing lifetime; if it expires, ask the agent
to start or capture the page again.

The displayed image updates on capture, not automatically on source edits.
Chat hosts control whether the UI appears and which operations it can use.
Hosts without Apps keep the ordinary image, text and structured result.

## Exercise interactive states

```sh
workbench page start pages/contact.html --size mobile --json
workbench page list --json
workbench page interact --handle pg_0123456789abcdef --steps '[{"action":"click","target":{"role":"button","name":"Show details"}}]' --snapshot --json
workbench page stop --handle pg_0123456789abcdef --json
```

`page list` and `page_list` accept `cursor` and `limit` (`--cursor` and
`--limit` in the CLI). Pages are ordered by handle and return `pages` and
`nextCursor`, null at the end. The default limit is 50, maximum 100; zero and
larger limits are invalid. A 256 KiB encoded item budget can end a page early.
Pass the cursor with the same selectors to continue. Human output prints the
next command when more remain.

Replace the example handle with `page_start`'s `page`. Handles retain the
page's state between calls; `page_interact` returns each step's outcome,
new console entries and a screenshot. Use `--snapshot` to include the
accessibility tree and `--no-screenshot` to omit the screenshot.
Send up to 20 steps using `click`, `hover`, `type`, `press`, `select`, `scroll`,
or `wait`. Target an element by CSS `selector`, visible `text`, or accessible
`role` and `name`. Pointer actions can also take `x` and `y` in viewport CSS
pixels. Use a specific target if several elements match.

Steps stop at the first failure. If evidence collection fails after the steps ran, the
result keeps the step outcomes and names the missing evidence in `evidenceErrors`.
Inspect the page's current state before repeating an input step whose outcome
is uncertain. Calls using the same handle run one at a time, including a
comparison that uses the handle. MCP handles stay open for their connection.
CLI handles belong to the project and close after 10 minutes of inactivity
or when the manager stops.
Pass handles to `page_compare` to compare states already reached through input.

## Inspect and edit images

Images handed over for a page are rarely ready to use. Workbench reads and
writes them itself, with no image tools to install:

```sh
workbench image inspect assets/banner.png --json
workbench image list pages/home.html --sizes mobile,laptop --json
workbench image edit assets/banner.png \
  --steps '[{"trim":{}},{"fit":{"ratio":"16:9"}},{"round":{"radius":12}}]' \
  --outputs '[{"format":"webp","width":320,"densities":[1,2,3]}]' \
  --out public/images
```

`image_inspect` reports an image's format, size and aspect ratio, bits per
channel, colour profile, frame count and file size; its transparency; the box
its content fills and the padding around it; its edge, corner and dominant
colours; and a preview over a checkerboard. It reads PNG, JPEG, WebP, GIF,
TIFF, BMP and ICO files up to 64 MiB, 16,384 pixels an edge and 32
megapixels. AVIF can be written but not read.

`image_list` renders a page privately at each requested size and lists every
`<img>`, `<picture>` and CSS background image: its element, the file it
loads, the size it is shown at and its own pixels. Findings name what to fix:
`undersized` (blurry at one of `densities`, 1 and 2 by default), `oversized`
(more than twice the pixels the largest density needs), `no_density_variants`
(no `srcset` or `image-set()`), `aspect_mismatch` (stretched or cropped by
`object-fit`), `heavy` (over 50 KiB and more than 1 byte a pixel for JPEG,
WebP and AVIF, or 3 for other formats) and `not_found`. An image inside a
shadow root has no `selector`; `shadowHost` names the element that hosts it,
and `image_edit` cannot show an edit in its place.

`image_edit` runs a list of steps, then writes each output:

| Step | Arguments |
| --- | --- |
| `crop` | `x`, `y`, `width`, `height` in pixels |
| `trim` | `tolerance`, 0–255: crop to the content box |
| `pad` | `all`, `top`, `right`, `bottom`, `left`, `colour` |
| `fit` | `ratio` such as `16:9`, `mode` `pad` or `crop`, `anchor`, `colour` |
| `resize` | `width`, `height` (one keeps the ratio), `filter` |
| `rotate` | `turns` 1–3 quarter turns, or `degrees` for any angle, clockwise |
| `straighten` | `degrees`, −45 to 45: turn and crop off the empty corners |
| `flip` | `axis` `horizontal` or `vertical` |
| `round` | `radius` in pixels, for rounded corners |
| `mask` | `file`, `channel` `alpha` or `luminance` |
| `remove_background` | `colour` (the top-left pixel's by default), `tolerance`, `softness`: for a plain background |
| `cut_out` | `at`, `grow`, `keep`, `remove`, `softness`, `show`: [keep a photo's main subject](#cut-out-a-subject) |
| `adjust` | `brightness`, `contrast`, `saturation`, each −1 to 1 |
| `levels`, `curves`, `gradient_map` | [Tones and duotones](#change-tones-and-colours) |
| `blur`, `sharpen`, `grain` | [Softness, sharpness and film grain](#blur-sharpen-and-add-grain) |
| `blend` | [Lay another image over this one](#blend-another-image) |
| `convert_colour` | `to` `srgb` or `display-p3` |

Colours are `#rrggbb`, `#rrggbbaa` or `transparent`. An output names its
`format` (`png`, `jpeg`, `webp`, `avif`, `gif`, `ico`, `tiff` or `bmp`) and
optionally `quality`, `lossless` (WebP), `colors` (a smaller palette PNG),
`effort` (PNG and AVIF) and `background` (behind transparency in JPEG); an
option the format does not use is refused. Give `width` or `height` in CSS
pixels with `densities` for `@2x` files, or `widths` for a `srcset` with
width descriptors. Without outputs, the source's format is written at its
size. An edit writes at most 12 files, each within 16,384 pixels an edge and
32 megapixels (WebP 16,383 an edge, ICO 256).

The result lists each file with its size and any change the format required,
such as transparency flattened for JPEG, a before/after picture, and the
`srcset` text for the files. Add `--page` and `--selector` (`target` and
`selector` for MCP) to see the edited image in its element on the page, before
and after; the pictures cover the element at both its old and new size. An
MCP call that reaches its `timeout` keeps nothing it finished later. A format
that cannot carry the image's colour profile, such as
lossy WebP for a Display P3 image, is refused until a `convert_colour` step
converts it.

Nothing is saved until you give `--out` (`out`): a file for one output,
otherwise a folder where files are named after the source, or `--name`, with
`@2x` or `-640w`. Existing files are kept unless you add `--replace`. MCP
paths are relative to the project; CLI paths to the working directory.
`--steps` and `--outputs` also take `@file` for a JSON or YAML file, so a
recipe can live beside its images.

To build a picture from several photos, colours, text and shapes, write a
[layered image](layered-images.md) and draw it with `image_compose` or
`workbench image compose`. A revision changes one layer of the file, by hand
or with [`image_layer_edit`](#change-a-layered-images-layers). A file
that holds
[several artboards](layered-images.md#keep-several-artboards-in-one-file) is
drawn one artboard a call: `artboard` (`--artboard`) names it by its id.
Without it the first is drawn, or the one that holds the `layer` you ask
for.

To find your way in a layered image without reading its whole file,
[list its artboards and layers](layered-images.md#find-and-look-at-layers):

```sh
workbench image page list covers/launch.design.json
workbench image artboard list covers/launch.design.json
workbench image layer list covers/launch.design.json --artboard wide --kind image
workbench image layer show covers/launch.design.json wide-photo
workbench image compose covers/launch.design.json --layer wide-photo --scale 0.5
```

`image_page_list` lists the pages with how many artboards each holds, and
`image_artboard_list` the artboards with their pages, sizes and layer
counts. `image_layer_list` lists one artboard's layers, bottom to top, each
with its place in the tree and the box it is drawn in; narrow it to a group,
a kind, a name, a property the layer writes, or the layers at a point.
`image_layer_show` returns named layers with their boxes, how far those are
from the artboard's edges and from another layer, and every property the
file writes for them. `image_compose` with `layer` draws one layer alone,
with `region` one part of the artboard, and with `scale` either one larger
or smaller; `marks` numbers the boxes of the listed layers that are in the
picture, on the preview. None of these changes the layered image, and
`image_compose` writes its pictures only with `out`. The three lists return
50 rows a call by default and 100 at
most (`limit`, `--limit`): pass `nextCursor` back as `cursor` (`--cursor`)
with the same arguments until it is null. A cursor is for one version of the
file, so after the file changes it is refused with `invalid_cursor`; list
again without it. `image_layer_show` answers up to 256 KiB of layers in one
call: past that it fails with `limit_exceeded` and says how many of the
layers you named fit.

<a id="change-a-layered-images-layers"></a>
To change layers without rewriting the file's JSON, give `image_layer_edit`
(`workbench image layer edit`) a list of
[operations](layered-images.md#change-layers):

```sh
workbench image layer edit covers/launch.design.json --operations '[
  {"move": {"layer": "wide-photo", "by": [0, -20]}},
  {"set": {"layer": "wide-photo", "properties": {"opacity": 0.8}}}
]'
```

The operations are `add`, `remove`, `reorder`, `duplicate`, `group`,
`ungroup`, `set`, `move`, `resize`, `rotate`, `align` and `distribute`. They
name layers by id and run in order on one artboard, all of them or none.
`move`, `align` and `distribute` take places and distances in the artboard's
pixels; `add`, `set` and `resize` write what the file writes. The tool
writes the changed JSON over the layered image's own, a file or a folder,
and returns the layers that changed, the file's new `revision` and a picture
of the artboard before and after. With the artboard edit and undo and redo
below, it is the only image tool that changes a file without `out`:

- `dryRun` (`--dry-run`) returns the same result and picture and writes
  nothing.
- `ifRevision` (`--if-revision`) takes the `revision` an earlier result
  gave. If the file has changed since, the call fails with
  `document_changed` and nothing is written.
- A layer with `"locked": true`, and every layer inside a locked group,
  stops the edit with `layer_locked` until an operation of its own unlocks
  it: `{"set": {"layer": "logo", "properties": {"locked": false}}}`. A
  [locked clip](layered-images.md#locked-layers) is unlocked the same way,
  through the layer it shapes.
- An archive is not edited in place: unpack it, edit the folder and pack it
  again. A read-only file is not written either.
- A call that is cancelled or runs out of time before the file is written
  writes nothing. When a call ends without a result for another reason,
  such as a dropped connection, read the file's `revision` before repeating
  it: the edit may have been written, and a `move` with `by` would apply a
  second time.

<a id="change-a-layered-images-artboards-and-pages"></a>
To change the artboards and pages themselves, give `image_artboard_edit`
(`workbench image artboard edit`) a list of
[operations](layered-images.md#change-artboards-and-pages) the same way:

```sh
workbench image artboard edit covers/launch.design.json --operations '[
  {"duplicate": {"artboard": "wide", "as": "banner"}},
  {"resize": {"artboard": "banner", "width": 1600, "height": 400, "anchor": "center"}}
]'
```

The operations are `add`, `remove`, `duplicate`, `reorder`, `set` and
`resize` for artboards, `add-page`, `remove-page`, `duplicate-page`,
`reorder-page` and `set-page` for pages, `paginate`, which turns a file with
one `canvas` into one with pages, and `set-document`. They name artboards
and pages by id and run in order, all of them or none. `resize` keeps the
layers where they are from its `anchor`. The tool writes the file as
`image_layer_edit` does, with `dryRun` and `ifRevision`, and returns the
artboards and pages that changed and the file's new `revision`. It reads
only the file's JSON: it works outside a project and on a file whose photos
are missing, draws nothing and returns no picture, and a `locked` layer does
not stop it.

<a id="undo-an-edit-and-compare-versions"></a>
Workbench keeps each version of the file that `image_layer_edit` or
`image_artboard_edit` writes, and
the version it started from, so an edit can be
[taken back](layered-images.md#undo-redo-and-compare-versions):

```sh
workbench image history list covers/launch.design.json
workbench image history undo covers/launch.design.json
workbench image history redo covers/launch.design.json
workbench image history compare covers/launch.design.json
```

- `image_history_list` returns the versions, newest first: each edit with
  the names of its operations, each version Workbench found the file at, and
  the number of `undo` or `redo` steps that lead to it. It reads only the
  history and works outside a project. It returns 50 versions at a time and
  100 at most (`limit`, `--limit`): pass `nextCursor` back as `cursor`
  (`--cursor`) for the versions after those.
- `image_history_undo` and `image_history_redo` write the version `steps`
  steps back or forward over the file, one step by default, and return what
  that changed with a before/after picture. They take `dryRun` and
  `ifRevision` as the edit does. With no version that way they write
  nothing and say so in `notes`, with `steps` `0`.
- `image_history_compare` returns the artboards and layers that differ
  between two versions and a picture of one artboard in both, and writes
  nothing. Without arguments it compares the version one undo back with the
  file as it is. `from` and `to` name versions by a `revision` from the list
  or the start of one; `against` names another layered image, such as a
  copy from version control, as the older version.

A change made to the file outside Workbench is a version too: an edit and
undo keep a copy of it before they write over it, and redo brings it back.
When Workbench cannot keep that copy, the call fails with
`history_unavailable` and writes nothing; the guide says
[what to do](layered-images.md#what-the-history-keeps-and-where). The
history holds the file's JSON only, on this computer and outside the
project, up to 100 versions for a file; it is not a substitute for version
control. Tools that write a layered image take turns, and one that is still
waiting after 30 seconds, or when its `timeout` ends, fails with `timeout`
and writes nothing.

<a id="export-a-layered-images-files"></a>
A layered image can list the files it ships as
[export settings](layered-images.md#export-the-files-a-layered-image-ships)
on its artboards and layers. `image_export` (`workbench image export`)
writes them all into one folder:

```sh
workbench image export brand.design.json --out public/brand/
workbench image export brand.design.json --out public/brand/ --layer logo --dry-run
```

- Each file is named after the layer or artboard it shows, then its size:
  `logo.png`, `logo@2x.png`, `logo-256w.webp`. An artboard's file is the
  whole artboard; a layer's file is that layer alone, cut to what it draws,
  a line around a shape included.
- `artboard` (`--artboard`) keeps one artboard's settings and `layers`
  (`--layer`, repeated) those of the named layers and the layers inside
  them. Without either, every setting in the file is written.
- `dryRun` (`--dry-run`) lists the files without drawing or writing any,
  and needs no `out`.
- Existing files are kept unless `replace` (`--replace`) is set. Every file
  is drawn before any is put in the folder, so a call that fails, is
  cancelled or times out while drawing writes nothing. If putting them in
  place fails part of the way, the error's `details` list the files
  `written` and `notWritten`.
- `ifRevision` (`--if-revision`) refuses a file that changed since the
  `revision` an earlier result gave, with `document_changed`.

The result lists the first 100 files with their sizes and says how many
there are; one call writes up to 1,000. A file without export settings
returns no files and a note that says how to add one.

`image_layer_list`, `image_layer_show`, `image_layer_edit`,
`image_history_compare`, `image_export` unless it is a dry run, and
`image_compose` with `layer`,
`region`, `scale` or `marks`, need the project's Workbench manager to be the
version you run. When an earlier one is still running they fail with
`manager_upgrade_required`; stop it with `workbench manager stop` and call
again.

To send a layered image with every photo and font it names, pack it into one
file with `image_pack` or `workbench image pack`; `image_unpack` writes such
an archive back out as a folder
([keep it in a folder or send it as one file](layered-images.md#keep-it-in-a-folder-or-send-it-as-one-file)).
`image_compose` draws the file, the folder and the archive alike. Packing a
folder takes every file in it, named by the image or not, and the file each
link in it leads to; only names that start with a dot and `__MACOSX` are
[left out](layered-images.md#what-goes-into-an-archive). Look through the
folder before sending its archive.

### Cut out a subject

`cut_out` finds the people, animals or objects that stand out in a photo and
makes the rest transparent, even on a busy background. It uses macOS's own
model on your computer; the photo is not sent anywhere.

```sh
workbench image edit portrait.jpg \
  --steps '[{"cut_out":{"softness":2}}]' \
  --outputs '[{"format":"png"}]' --out portrait-cutout.png
```

| Argument | Meaning | Default |
| --- | --- | --- |
| `at` | A point on each subject to keep, such as `[{"x": 640, "y": 300}]` | every subject |
| `grow` | Pixels to move the edge out, or in when negative, from −100 to 100; diagonal edges move a little further. `-1` or `-2` removes a thin rim of background | `0` |
| `keep` | SVG path data around areas to keep, such as `"M10 10 H90 V60 H10 Z"`. When no subject is found, it is the whole cut-out | none |
| `remove` | SVG path data around areas to remove; it wins over `keep` | none |
| `softness` | Pixels over which the edge fades, from 0 to 200 | as found |
| `show` | `subject`, or `mask` for the mask as a picture | `subject` |

Points and paths are in pixels of the image the step receives. The
before/after picture is scaled down, so scale a position you read from it up
to the image's size.

To correct a mask by hand, save it as a picture:

```sh
workbench image edit portrait.jpg \
  --steps '[{"cut_out":{"show":"mask"}}]' \
  --outputs '[{"format":"png"}]' --out portrait-mask.png
```

Paint on it in any image editor (white keeps, black removes), then use the
`mask` step where `cut_out` was, after the same earlier steps:

```sh
workbench image edit portrait.jpg \
  --steps '[{"mask":{"file":"portrait-mask.png","channel":"luminance"}}]' \
  --outputs '[{"format":"png"}]' --out portrait-cutout.png --replace
```

`--replace` writes over the first cut-out.

Finding a subject needs macOS. On Windows and Linux `cut_out` is refused; make
the mask in another tool and use the `mask` step.

### Give a photo a look

Steps run in order, so one recipe can turn a snapshot into a finished photo.
This one levels the horizon, makes a duotone and adds film grain:

```sh
workbench image edit road.jpg \
  --steps '[
    {"straighten": {"degrees": -1.5}},
    {"levels": {"black": 12, "white": 240}},
    {"gradient_map": {"colours": ["#101840", "#ffb080"]}},
    {"grain": {"amount": 0.06, "size": 2}}
  ]' \
  --outputs '[{"format":"png"}]' --out road-duotone.png
```

The same steps work on a photo inside a [layered image](layered-images.md#images),
where the original file stays as it is.

`rotate` with `degrees` keeps the whole photo and leaves its new corners
transparent. `straighten` cuts them off and keeps the photo's ratio.

#### Change tones and colours

Tones go from 0 (black) to 255 (white).

| Step | Argument | Meaning | Default |
| --- | --- | --- | --- |
| `levels` | `black`, `white` | The tones that become the darkest and the lightest; `black` is below `white` | `0`, `255` |
| | `gamma` | Above 1 lightens the midtones, below 1 darkens them; 0.1 to 10 | `1` |
| | `output_black`, `output_white` | The tones those two become in the result. Raise the first for a faded look; swap them for a negative | `0`, `255` |
| `curves` | `rgb`, `red`, `green`, `blue` | 2 to 16 points a smooth curve passes through, each `[before, after]`, from the darkest `before` to the lightest, such as `[[0, 0], [64, 45], [190, 215], [255, 255]]` for more contrast. A channel goes through its own curve, then through `rgb` | unchanged |
| `gradient_map` | `colours` | 2 to 16 opaque colours for the tones from the shadows to the highlights, evenly spaced. Two make a duotone | required |

#### Blur, sharpen and add grain

| Step | Argument | Meaning | Default |
| --- | --- | --- | --- |
| `blur` | `radius` | Pixels, as in CSS `blur()`, up to 500. The photo's own edges stay solid | required |
| `sharpen` | `amount` | Strength, 0 to 5 | `1` |
| | `radius` | How far around each pixel it looks, 0.1 to 100 pixels. Larger values add contrast to bigger shapes | `1` |
| | `threshold` | Leaves differences smaller than this alone, 0 to 255, so noise in skies and skin is not sharpened | `0` |
| `grain` | `amount` | Strength, 0 to 1; `0.03` to `0.1` looks like film | required |
| | `size` | Width of the specks, 1 to 20 pixels | `1` |
| | `seed` | A whole number; another one gives another pattern | `0` |

These are measured in the photo's pixels, so `resize` first, then sharpen and
add grain. Grain is strongest in the midtones and leaves pure black and white
clean. The same recipe always gives the same grain.

#### Blend another image

`blend` lays another image, such as a paper texture or a light leak, over the
photo and saves both as one:

```sh
workbench image edit road.jpg \
  --steps '[{"blend":{"file":"paper.jpg","mode":"multiply","opacity":0.4}}]' \
  --outputs '[{"format":"jpeg"}]' --out road-paper.jpg
```

| Argument | Meaning | Default |
| --- | --- | --- |
| `file` | The image on top | required |
| `mode` | A CSS blend mode, as for [layers](layered-images.md#layers) | `normal` |
| `opacity` | From 0 to 1 | `1` |
| `fit` | `cover` fills the photo and cuts what is outside, `contain` shows the whole image in its middle, `stretch` changes its ratio | `cover` |

The result has 8 bits per channel, so on a 16-bit photo make other changes
first. To place the second image yourself, or keep both editable, use a
layered image.

## Change the canvas

To read the user's drawings and notes, run:

```sh
workbench annotation list --json
```

`annotation_list` reads a page of current drawings from the canvas used
last. Each item includes its annotation identity, artboard and target, plus
kind, text, anchor,
box in local CSS pixels and a readable element description when available.
Arrows point at their visible tip; comments use their pin. Text notes and
unreadable external pages have no element description. Reading leaves drawings
and selection intact and does not capture images or resume a preview.

The result has `open`, `annotations` and `nextCursor`. Use `cursor` and `limit`
(`--cursor` and `--limit` in the CLI) to continue until `nextCursor` is null.
The default is 50 drawings, maximum 100, with a 256 KiB encoded item budget.
Order is annotation identity, then artboard identity. Invalid limits are refused;
a cursor from another canvas is `invalid_cursor`. A disconnected canvas refuses
with `canvas_closed`; reload it and retry. Invalid canvas annotation data returns
`invalid_target` with reload guidance. With no open canvas the result is
`open: false`, an empty list and null continuation. Published context holds only
a preview; this reader reaches drawings beyond that preview.

```sh
workbench view set pages/contact.html --size mobile --json
```

`view_set` replaces the selected artboard of the canvas used last, keeps
the other artboards, and returns the canvas record after acknowledgement.
The sidebar and the lens switcher go to what it shows: the target's page,
and its `lens`, which is the design when the target names none.
It does not reveal or focus the editor tab. A closed or disconnected canvas
fails with `canvas_closed`; open or reload it and retry. If selection changes
or the call times out, read `view_show` before retrying. The command uses the
canvas's media color scheme; choose a page scenario for dark or light content.
An artboard's `target` names its `scenario` unless it shows the page's first
one, which is what the page shows when none is named.

On a [layered image page](layered-images.md#select-layers-on-the-canvas),
`view_show` gives the artboard an `image` with the `file` the image tools
take and the layers `selected` on it, and `view_set` takes `layers`, a list
of layer ids to select (`--layer`, once for each, in the CLI):

```sh
workbench view set covers/night-drive.design.json --layer badge --layer title
```

The page is shown with exactly those layers selected. `layers` holds up to
100 ids, each once. It is refused with `invalid_target` for a page that is
not a layered image, and when the artboard has no layer with one of the ids.

A layered image with
[several artboards](layered-images.md#show-a-file-with-several-artboards)
is shown one artboard to a canvas artboard. Name the one you want with the
target's `scenario`, the page of the file, and `artboard`:

```sh
workbench view set covers/launch.design.json --scenario launch --artboard wide --layer wide-photo
```

`view_show` then gives that artboard's `image` the `artboard` too, which the
image tools take with the `file`. It is the artboard's id in the file, as
`target.artboard` is, and not the `id` of the canvas artboard that shows it.

The sidebar follows the artboard to its page, and the page's other artboards
open beside it, with the one you named still selected and its layers still
selected. When the canvas already shows the artboard you name, `view_set`
selects it where it is and replaces nothing. A file larger than 4,096 on a
side is shown at its size; to name it again from `view_show`'s target, leave
`width` and `height` out.

Page tools accept an optional MCP `timeout` in milliseconds up to 120,000.
It includes time in the queue, opening the page and running its operations.
Cancelling an interaction stops later steps. Input already sent to the browser
can still take effect. CLI page operations default to
60 seconds and accept `--timeout`. Refusals name the next step.
