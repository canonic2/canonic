# Changelog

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
