"""Exercise `mcp setup` terminal confirmation against disposable agent files."""
import errno
import fcntl
import json
import os
import pathlib
import pty
import re
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time

binary = str(pathlib.Path(sys.argv[1]).resolve())
product = sys.argv[2]
with tempfile.TemporaryDirectory(prefix="acme-mcp-setup-") as directory:
    root = pathlib.Path(directory).resolve()
    project = root / "project"
    project.mkdir()
    (project / "hub.yml").write_text("# Project boundary; setup does not load recipes\n")
    home = root / "home"
    home.mkdir()
    cli_dir = root / "cli"
    cli_dir.mkdir()
    env = dict(os.environ, HOME=str(home), TERM="xterm-256color", NO_COLOR="1",
               PATH=str(cli_dir),
               XDG_CONFIG_HOME=str(home / ".config"),
               CODEX_HOME=str(home / ".codex"), KIMI_CODE_HOME=str(home / ".kimi-code"),
               COPILOT_HOME=str(home / ".copilot"),
               CLINE_MCP_SETTINGS_PATH=str(home / "cline.json"))
    target = project / ".qwen/settings.json"

    def run(remove=False, apply=False, guided=False, agent="qwen", detected=False, toggle=False, reset=False, unchanged_ok=False):
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 120, 0, 0))

        def terminal():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        args = [binary, "mcp", "setup"]
        if not guided:
            args += ["--agent", agent]
        if remove:
            args.append("--remove")
        if reset:
            args.append("--reset-tool-permissions")
        # Drive selection with and without detected defaults. Filtering must
        # preserve Space as a toggle and Enter as confirmation.
        steps = []
        if guided:
            if not remove and not reset:
                steps.append((b"MCPintegrationaction", b"Installorrepair", b"\r"))
            if detected and not remove:
                keys = b"qwen \r" if toggle else b"\r"
                steps.append((b"Selectagents", b"spaceselect", keys))
                if toggle:
                    # Filtering and Space remove the detected mark; Enter must
                    # stay put with an empty set. Space then marks it again.
                    steps.append((b"pressspacetomarkatleast1", b"", b" \r"))
            else:
                steps += [
                    (b"Selectagents", b"spaceselect", b"\r"),
                    (b"pressspacetomarkatleast1", b"", b"qwen \r"),
                ]
        child = subprocess.Popen(args, cwd=project, env=env, stdin=slave,
                                 stdout=slave, stderr=slave, preexec_fn=terminal)
        os.close(slave)
        output = bytearray()
        answered = False
        seen = 0
        deadline = time.monotonic() + 20
        try:
            while child.poll() is None:
                assert time.monotonic() < deadline, output.decode(errors="replace")
                if not select.select([master], [], [], 0.1)[0]:
                    continue
                try:
                    chunk = os.read(master, 65536)
                except OSError as error:
                    if error.errno == errno.EIO:
                        break
                    raise
                output.extend(chunk)
                for _ in range(chunk.count(b"\x1b[6n")):
                    os.write(master, b"\x1b[2;1R")
                visible = re.sub(rb"\x1b\[[0-9;?]*[A-Za-z]", b"", output)
                compact = re.sub(rb"\s+", b"", visible)
                if steps:
                    title, ready, keys = steps[0]
                    # Each step reads only output rendered after the previous input.
                    if title in compact[seen:] and ready in compact[seen:]:
                        seen = len(compact)
                        os.write(master, keys)
                        steps.pop(0)
                    continue
                if not answered and b"ApplyMCPsetup?" in compact:
                    # Cursor reports and prompt rendering can be split across reads.
                    # Wait for the choices to be rendered before deliberate input.
                    if b"Applyreviewedchanges" in compact:
                        os.write(master, b"\x1b[B\r" if apply else b"\x1b")
                        answered = True
            code = child.wait(timeout=5)
            unchanged = unchanged_ok and not steps and b"Alreadyconfigured" in compact
            assert answered or unchanged, output.decode(errors="replace")
            expected_code = 0 if apply or unchanged else 130
            assert code == expected_code, output.decode(errors="replace")
            if reset:
                assert b"MCPintegrationaction" not in compact, output.decode(errors="replace")
        finally:
            if child.poll() is None:
                child.kill()
            child.wait(timeout=5)
            os.close(master)

    run()
    assert not target.exists(), "Cancellation must not create registration"
    run(apply=True)
    installed = target.read_text()
    entry = json.loads(installed)["mcpServers"][product]
    # Project files name the command for PATH lookup and no working folder:
    # the agent starts the server in its own folder, so the entry keeps
    # working when the project moves.
    assert entry["command"] == product, entry
    assert "cwd" not in entry, entry
    assert entry["args"] == (["serve"] if product == "testrun" else ["mcp", "serve"])
    run(apply=True, unchanged_ok=True)
    assert target.read_text() == installed, "Repeat setup must be stable"
    # Reset already selects install/repair: go directly to agent selection.
    run(guided=True, reset=True, unchanged_ok=True)
    assert target.read_text() == installed, "Cancelling a reset must preserve registration"
    run(apply=True, guided=True, reset=True, unchanged_ok=True)
    assert target.read_text() == installed, "Guided reset must complete without offering removal"
    run(remove=True, apply=True)
    assert product not in json.loads(target.read_text())["mcpServers"]
    # Starting from no registration, only marking qwen can bring it back.
    run(apply=True, guided=True)
    guided = json.loads(target.read_text())["mcpServers"].get(product)
    assert guided == entry, "Guided selection must install the marked agent"
    run(remove=True, apply=True)
    assert product not in json.loads(target.read_text())["mcpServers"]
    run(apply=True, agent="codex")
    codex = (project / ".codex/config.toml").read_text()
    assert 'approval_mode' not in codex, codex
    # Detected CLIs are metadata-only fixtures, never runnable processes.
    qwen_cli = cli_dir / "qwen"
    qwen_cli.write_text("not a runnable program")
    qwen_cli.chmod(0o755)
    run(apply=True, guided=True, detected=True)
    assert json.loads(target.read_text())["mcpServers"][product] == entry
    run(apply=True, guided=True, detected=True, toggle=True, unchanged_ok=True)
    # Removal must still open empty even with a detected, registered CLI.
    run(remove=True, apply=True, guided=True, detected=True)
    assert product not in json.loads(target.read_text())["mcpServers"]
