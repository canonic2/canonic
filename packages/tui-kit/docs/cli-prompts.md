# Build consistent CLI prompts

Use `canonic_tui_kit::runtime::prompts` for ordinary CLI questions. It owns the
inline terminal, keyboard handling, presentation profile, sizing and cleanup.
Your product supplies choices and defaults, validates answers, prints complete
reviews and applies operations after confirmation. JSON, MCP, hooks and piped
invocations must stay on their noninteractive paths.

## Pick an API

| Task | API |
| --- | --- |
| One choice by index | `choose` or `select` |
| One stable choice ID with details | `choose_choices` |
| Several stable choice IDs | `choose_many` |
| A guided step with Back distinct from cancellation | `Host::pick` with `PickerPrompt` |
| A structured question with a typed alternative and validation | `Host::question` |
| Multiline text | `Host::edit` |
| A supplied permission review | `Host::review` |
| Single-line or hidden input over caller-owned storage | `read` |
| MCP setup action, agents and final confirmation | `setup` |

The convenience choice functions use the same `Host` and `PickerPrompt` as
guided flows. Choice and question answers leave a short settled line in
scrollback. Multiline editing records only that input was received. `read`
does not print its answer or keep history; use it for secrets and zeroize the
caller-owned buffer afterward. Structured questions are for nonsecret answers.

## Keep a guided choice when returning to a step

This function selects an environment. Keep `prompt` alive across steps if the
user can return: it retains the search query, highlighted row and marks.

```rust
use canonic_tui_kit::{
    picker::Choice,
    runtime::prompts::{Host, Outcome, PickerPrompt},
};
use std::io;

fn environment() -> io::Result<Outcome<Vec<String>>> {
    let mut prompt = PickerPrompt::single(
        "Environment",
        "Choose where to run the preview.",
        vec![Choice::new("local", "Local"), Choice::new("staging", "Staging")],
        Some("local"),
    )?.back(true);
    Host::open(12)?.pick(&mut prompt)
}
```

`Outcome::Submitted` carries confirmed stable IDs. `Back` means Escape left the
step; the product returns to the previous page, or cancels at the first page.
`Cancelled` means Ctrl-C/Ctrl-D or a cooperative host interruption. Neither
outcome submits a default. The `back` flag controls the footer label.

For multiple choices use `PickerPrompt::multiple` or `choose_many`. Space marks
the highlighted row even while filtering; Enter confirms the marked set. A
nonzero minimum keeps an empty selection open with a notice. A zero minimum
accepts empty and names that action in the footer. Escape clears a nonempty
filter before leaving the step. Numbers highlight or mark; only deliberate
Enter submits. Repeated Enter events and insufficient visible space cannot
confirm an answer.

`Host::question` supports multiple choices or a typed alternative, but refuses
their combination before opening a terminal. Its `Reply` carries either choice
IDs or typed text. Use Question Form directly when both are required together.

## Compose MCP setup

Use the `setup` pages in this order:

1. `action()` chooses **Install or repair** or **Remove owned registrations**
   when flags have not already selected an operation.
2. `agents(choices, marked, remove)` shows **Select agents** with at least one
   required mark. Supply registration status and disabled reasons in `Choice`.
   Removal starts with no marks; install defaults come from the product.
3. Ask **Tool permissions** using a multiple-choice prompt with minimum zero
   when the selected hosts support tool approvals. Removal and dry runs skip it.
4. Print the complete product review to normal output after the prompt closes.
5. `confirm_changes()` shows **Apply MCP setup?**, defaulting to **Cancel**.
   Use `confirm(context)` when the decision needs a specific explanation.
   In this interactive flow, **Apply reviewed changes** submits confirmation
   intent for the product to validate before publication.

Use `setup::review(text)` to format a terminal plan before confirmation.
Start with a one-line heading, then put each change on its own line. Indent
supporting information by four spaces. Keep literal configuration blocks
separate so their indentation stays intact. Keep the original plan for
structured output. Use `review_with` to preview a given width and profile.

Use `PickerPrompt::context_role` to give the explanation a specific meaning.
For example, use `Role::Warning` for a disclosure about sensitive values.
Keep the warning in the text as well. Marked choices show selection, and
only a completed action merits `Role::Success`.

The `action_prompt`, `agent_prompt` and `confirmation_prompt` constructors
return the same pages for consumers that attach checkpoints or retain page
state. Explicit agent and operation selections skip the relevant selection
pages; they select intent. Product-owned unattended modes remain outside this
terminal contract. A confirmed repair journal can resume through its product's existing
recovery boundary. Initialization may allow skipping agent configuration with
zero marks; that is separate from the setup agent page's minimum of one.

Keep supported agent lists, discovery, per-tool approval defaults, file formats,
ownership checks, plan preparation and publication in the product. Shield also
reviews native hooks, policy settings and publisher handover. These facts belong in
descriptors and complete reviews, not alternate picker implementations.

## Terminal lifecycle and custom screens

Prompt presentation uses `runtime::profile::detect`, including `NO_COLOR`,
RGB/indexed profiles and ASCII locales. The shared host measures content and
recomputes height as the window or filter changes. Unsupported terminals report
an error; there is no handwritten input fallback.
Picker height may grow to 16 rows; `Host::open` supplies the initial height.

An application already holding a terminal must release or hand off its lease
before opening a prompt. Use `TerminalSession::handoff` for this. Custom
chat/gallery screens can render components directly under their existing lease.
They still use the shared components' keyboard and presentation contracts.

`Host::with_checkpoint` attaches an existing native cooperative signal owner.
The callback receives the current `InlineSession`; it can pause/resume that
lease or return `io::ErrorKind::Interrupted` to cancel. It must restore any lease
it consumes on failure and must not acquire a second one. The shared host adds
no process signal handlers. On Unix, keyboard suspension releases modes and
retains component state; Ctrl-Alt-Z suspends, and plain Ctrl-Z does so where it
is not editor undo. Windows has no job control, so neither key suspends there.

## Paste and symbols on Windows

Windows consoles deliver a paste as separate key presses. `TerminalSession::poll`
and `InlineSession::poll` combine keys that arrive together into one
`Event::Paste`, so a line break pasted with other text doesn't confirm a prompt.
Four or more characters form a paste, and so does any line break that arrives
with other text. A paste that holds nothing but one line break looks the same as
Enter and acts like it. On an overloaded computer, a pasted line break can also
arrive too late to be recognized as part of its paste.

A program that types into your prompts, such as a console test, must send Enter,
Space and choice digits separately from text. Wait until the prompt has drawn the
previous keys before sending the next ones; a fixed pause can be too short on a
busy computer. Otherwise they become part of the pasted text. The same happens to
an Enter typed while your application is too busy to read input; the prompt stays
open and a second Enter confirms.

A long paste can take several polls to arrive. `poll` returns `None` in the
meantime, so your application can keep redrawing. While keys arrive, `poll` can
take up to about 50 milliseconds longer than its timeout.

Symbols and letters outside ASCII that are typed as Alt codes, such as `€` with
Alt+0128, arrive as ordinary character presses. ASCII characters and separate
accents such as `´` are ignored when typed that way, because they can't be told
apart from keys that an input method or a dead key already used.

If a checkpoint consumes the lease and returns an error, it also owns any final
settled line. The host cannot print that line after losing the lease.

Normal completion explicitly restores terminal modes. Operational and cleanup
errors remain observable together; Drop is a best-effort backstop. Check your
prompts in each terminal you support.

## Preview a picker without opening the terminal

Use `PickerPrompt::height` with the host width and presentation, then
`PickerPrompt::render` with a caller-owned frame, area and the same
presentation. This draws the choices and hints without reading keys or
submitting an answer. A test can use Ratatui's `TestBackend` for its frame.
With the gallery feature, `gallery::render_profiles` renders a supplied
view across the gallery's terminal widths and color profiles.
