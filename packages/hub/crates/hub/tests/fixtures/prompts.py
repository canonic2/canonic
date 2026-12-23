"""Owned PTYs call the real Hub prompt adapters without product mutations."""
import fcntl
import os
import pty
import re
import select
import struct
import subprocess
import sys
import termios
import time

for mode, title, answer in [
    ("path-default", b"Checkoutpath", b"\r"),
    ("path-cancel", b"Checkoutpath", b"\x1b"),
    ("delete-chosen", b"Remove2workspaces?", b"\x1b[B\r"),
    ("delete-default", b"Remove2workspaces?", b"\r"),
    ("delete-escape", b"Remove2workspaces?", b"\x1b"),
    ("delete-interrupt", b"Remove2workspaces?", b"\x03"),
    ("path-interrupt", b"Checkoutpath", b"\x03"),
    ("unsupported", b"", b""),
    ("tiny-initial", b"", b""),
]:
    master, slave = pty.openpty()
    rows, columns = (2, 8) if mode == "tiny-initial" else (24, 140)
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
    original = termios.tcgetattr(slave)
    child = subprocess.Popen(
        [sys.argv[1], "--exact", "interface::output::tests::shared_terminal_prompts_preserve_confirmation_and_cancellation", "--nocapture"],
        stdin=slave, stdout=slave, stderr=slave, start_new_session=True,
        env=dict(os.environ, HUB_PROMPT_PROBE=mode, TERM="dumb" if mode == "unsupported" else "xterm-256color", NO_COLOR="1"),
    )
    output = bytearray()
    deadline = time.monotonic() + 10
    sent = mode in ("unsupported", "tiny-initial")
    try:
        while child.poll() is None:
            assert time.monotonic() < deadline, (mode, output.decode(errors="replace"))
            if not select.select([master], [], [], 0.05)[0]:
                continue
            chunk = os.read(master, 65536)
            output.extend(chunk)
            for _ in range(chunk.count(b"\x1b[6n")):
                os.write(master, b"\x1b[2;1R")
            visible = re.sub(rb"\s+", b"", re.sub(rb"\x1b\[[0-9;?]*[A-Za-z]", b"", output))
            if not sent and title.replace(b" ", b"") in visible:
                os.write(master, answer)
                sent = True
        assert child.wait(timeout=5) == 0, (mode, output.decode(errors="replace"))
        assert sent, mode
        if mode in ("unsupported", "tiny-initial"):
            assert b"\x1b[6n" not in output, mode
        else:
            assert b"\x1b[6n" in output, mode
        termios.tcflush(slave, termios.TCIFLUSH)
        os.write(master, b"restored\r")
        assert select.select([slave], [], [], 1)[0], mode
        assert os.read(slave, 1024) == b"restored\n", mode
        assert termios.tcgetattr(slave) == original, mode
    finally:
        if child.poll() is None:
            child.kill()
        child.wait(timeout=5)
        os.close(master)
        os.close(slave)
