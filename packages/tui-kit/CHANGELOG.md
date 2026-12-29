# Changelog

## 0.9.0

- Add `runtime::prompts::setup::review` to format a setup plan for the terminal before its confirmation, with an emphasized heading, one bullet per change and wrapped, indented details. `review_with` renders the same review at a given width and color profile. No-color profiles return the sanitized text without styling.
- Add `runtime::prompts::setup::confirm_changes` to confirm a printed setup plan with a standard explanation and **Cancel** as the default.
- Add `PickerPrompt::context_role` to give a prompt's explanation a semantic `output::Role`, such as `Role::Warning`.
- Guided picker prompts use distinct colors for the question, selected choices and keyboard shortcuts, add space around the choices when the terminal has room, and wrap explanations at word boundaries over up to six lines. Short terminals show a shortened explanation instead of hiding it, and narrow terminals keep the main key hints. Pickers embedded in an application keep their compact layout.
- Shorten the explanations in the shared MCP setup action and agent prompts.

## 0.8.0

- Add `output::Role` (`Heading`, `Accent`, `Muted`, `Success`, `Warning`, `Error`) with `Role::paint` and `output::row_width` for semantic terminal styling and ANSI-aware width measurement, and update `output::Document::render_with` to style headings, table headers, and field labels while keeping `Document::render` plain.
- Make `runtime::prompts::PickerPrompt::height` and `PickerPrompt::render` public for rendering guided pickers into a caller-owned frame without opening a terminal, and expose `gallery::render_profiles` under the `gallery` feature to render views across all supported terminal profiles.
- Unify focus, text, surface, and diff styling across components for Dark and Light themes across TrueColor, ANSI 256, ANSI 16, and NoColor modes, including bold default-foreground headings and theme-aware ANSI 256 diff palettes.
- Standardize choice row geometry across pickers, question forms, and permission reviews with a dedicated focus cursor (`›` / `>`) separate from selection marks (`◉`/`○` or `[x]`/`[ ]`/`[-]`), full-width row selection highlights, aligned or stacked details, and emphasized key hints.
- Add `tui-gallery --export-presets DIR` and new picker review/style scenarios (`review-change`, `color-fallbacks`, `styles`) to export versioned multi-profile rendered grid fixtures, and include `"version": 1` and `"wide"` two-cell character positions in `tui-gallery --export` JSON output.

## 0.7.0

- Add `composer::run_editor_program` to launch an editor executable with explicit arguments directly without a POSIX shell, appending the temporary draft file path as the final argument.
- On Windows consoles, `TerminalSession::poll` and `InlineSession::poll` combine bursts of pasted key events into a single `Event::Paste` so pasted line breaks do not confirm prompts, and deliver non-ASCII symbols typed via Alt codes (such as `€` with Alt+0128) as ordinary character presses instead of dropping them.
- Bind keyboard suspension (Ctrl-Z and Ctrl-Alt-Z) only on Unix where job control exists, leaving those keys as ordinary input on Windows (where AltGr chords share Ctrl+Alt).
- Keep the inline gallery interactive on Windows consoles when `TERM` is unset, while continuing to disable live regions for `TERM=dumb`.

## 0.6.4

- `tui-gallery --export DIR` writes every runnable scenario as styled JSON frames, one file per component, without opening a terminal. `--columns` and `--rows` set the frame size (100 × 32 by default), and `--colors auto` exports as truecolor so the files don't depend on the exporting terminal. Exported frames show the component alone, without the gallery's header, notes and key hints, and repeat exports are identical.

## 0.6.3

- The highlighted row in a choice picker shows its detail text in the default foreground instead of the muted style, so it stays readable over the selection tint. Details on other rows and on disabled choices keep the muted style.

## 0.6.2

- The gallery and tests build for macOS 15 or later, through `MACOSX_DEPLOYMENT_TARGET` in the package's Cargo configuration. The library's own API and requirements are unchanged.
- Update locked dependencies, including `unicode-segmentation` 1.14, `memchr` 2.8.4 and `getrandom` 0.4.4.
- Restructure the README and guides as a user manual, with a getting-started guide, and move source development notes to `DEVELOPMENT.md`.
- Document handing an existing terminal lease directly to a guided prompt, and make the PTY review-expiry test wait for the review selection reliably.

## 0.6.1

- On Unix, a guided prompt or the gallery suspended with Ctrl-Z raises `SIGSTOP` on the thread that owns the terminal, and restores raw mode only once the process is back in the foreground. Before, another thread could take the process-directed stop while the terminal owner went on to restore raw mode.
- Unix builds always depend on `signal-hook` 0.4, not only the `gallery` feature.
- The gallery's job-control module builds without strict Clippy warnings on Windows.
