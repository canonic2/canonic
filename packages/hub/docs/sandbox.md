# Write guard

The write guard is an opt-in macOS sandbox. It lets a workspace's programs and
everything they start write only to the workspace's own folders and paths you
declare. Reads, network access and system services such as the Keychain stay
open. It protects against mistakes, such as a tool writing into another workspace,
the source repository or your home folder. It is not a sandbox for hostile code.

Start by [turning it on](#turn-it-on) for your project or one target.
If a tool reports “Operation not permitted,” check
[what stays writable](#what-stays-writable) and [the host limits](#limits).

## Turn it on

A top-level `sandbox` applies to every process service, named command, `hub process
exec` and `hub shell` in the workspace:

```yaml
version: 2
sandbox:
  mode: write_guard
  writable:
    - ~/.cache
services:
  web:
    kind: process
    command: [pnpm, dev]
```

A service or named command can have its own `sandbox`. Its `writable` paths are
added to the top-level ones, and a command can be confined on its own when the
project configuration has no top-level sandbox:

```yaml
commands:
  agent:
    command: [claude, --print, "Summarize the failing tests"]
    sandbox:
      mode: write_guard
      writable:
        - ~/.claude*
        - ~/.local/share/claude
        - ~/.local/state/claude
        - ~/Library/Caches
        - /private/tmp
```

```sh
hub process run agent -w feature
```

Named commands run without a terminal or input. An interactive program runs
with `hub -w feature -- claude`, which uses only the top-level
`sandbox`.

Compose groups run in their Docker engine and cannot be sandboxed.

## What stays writable

Every sandboxed program may write to:

- the workspace's checkout;
- the workspace's `config`, `data` and `cache` folders and its temporary folder
  (`${hub.paths.*}`), but not Hub's own plans, records and logs beside them;
- for Git worktrees and Gate combined worktrees, the worktree's own Git metadata and the
  shared repository's objects, references and reflogs, so commits, fetches and
  branch changes work;
- your own macOS temporary folder under `/private/var/folders`;
- `/dev`, for terminals and `/dev/null`;
- each `writable` path.

A `writable` path is absolute (`/opt/acme`), relative to your home folder
(`~/.cache`) or starts with `${hub.checkout}` or a `${hub.paths.*}` token.
A trailing `*` allows every path that starts with it, so `~/.claude*` covers
both `~/.claude/` and `~/.claude.json`. Other patterns, relative paths and `..`
are refused. Paths that do not exist yet are allowed, so a tool can create them.

Any other write fails with "Operation not permitted". `hub status` shows
`write guard` beside each sandboxed service.

Workspaces keep your own home and XDG folders, so tools read their logins and
settings as usual. A tool that also writes there, such as one that refreshes a
login token under `~/.config` or fills a download cache under `~/.cache`, needs
that folder in `writable`.

## Limits

- **macOS only.** Other hosts refuse sandboxed configurations, as they refuse every
  runtime.
- **No sandbox inside a sandbox.** macOS refuses to apply a second sandbox:
  - If Hub's manager was started from a sandboxed program, such as an agent's
    sandboxed shell, sandboxed starts fail with `sandbox_unavailable`. Stop that
    manager and start it from an ordinary terminal.
  - Programs that sandbox their own commands cannot do so inside the write
    guard. Turn off Claude Code's own sandbox (`/sandbox`) for an agent that runs
    under the write guard.
- **Setuid programs.** macOS refuses to start setuid programs inside a
  sandbox. `/bin/ps` and `/usr/bin/top`, which package installers call, run
  outside the sandbox instead; other setuid programs, such as `sudo`, fail.
- **Shared Git config and hooks are read-only.** A sandboxed program cannot
  plant a hook that later runs in your main checkout. The same rule makes Git
  commands that change the shared configuration or worktree list fail, such as
  `git push -u`, `git remote add` and `git worktree add`. Run those outside
  the guard.
- **No process containment.** A program can still leave its service's process
  group, as without the guard. See [process services](processes.md).
- **Undocumented macOS interface.** The guard uses Seatbelt, which Apple
  deprecated as a public interface but still ships. A macOS update can change
  its behavior.
