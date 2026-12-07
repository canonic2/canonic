# Changelog

## 0.6.1

- On Unix, a guided prompt or the gallery suspended with Ctrl-Z raises `SIGSTOP` on the thread that owns the terminal, and restores raw mode only once the process is back in the foreground. Before, another thread could take the process-directed stop while the terminal owner went on to restore raw mode.
- Unix builds always depend on `signal-hook` 0.4, not only the `gallery` feature.
- The gallery's job-control module builds without strict Clippy warnings on Windows.
