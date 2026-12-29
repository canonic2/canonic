"""Drive real shared TUI prompts for operator tests and settled-output snapshots.

Live cursor-addressed regions are verified by operator_terminal.py. This fixture
responds to cursor reports and sends one deliberate answer after each first frame.
"""
import fcntl
import json
import os
import pty
import re
import select
import signal
import socket
import struct
import subprocess
import sys
import termios
import time

# macOS discards terminal output nobody has read yet when the session owner exits.
# This owner runs Shield as its foreground child, reports the exit code, and stays
# until the fixture closes its end of the socket.
OWNER = """import os, subprocess, sys
control = int(sys.argv[1])
os.write(control, str(subprocess.Popen(sys.argv[2:]).wait()).encode())
os.read(control, 1)
"""

master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 120, 0, 0))
os.set_blocking(master, False)
control, owner_control = socket.socketpair()

def terminal():
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

path = "/usr/bin:/bin"
if len(sys.argv) > 5:
    path = sys.argv[5] + os.pathsep + path
owner = subprocess.Popen([sys.executable, "-c", OWNER, str(owner_control.fileno()), sys.argv[1]]
                         + json.loads(sys.argv[2]),
                         stdin=slave, stdout=slave, stderr=subprocess.PIPE,
                         env=dict(os.environ, PATH=path), pass_fds=[owner_control.fileno()],
                         preexec_fn=terminal)
os.close(slave)
owner_control.close()
operator = len(sys.argv) > 4 and sys.argv[4] == "operator"
answers = json.loads(sys.argv[3][1:]) if sys.argv[3].startswith("@") else sys.argv[3].splitlines()
settled = bytearray()
pending = bytearray()
live_text = bytearray()
live = False
awaiting = False
confirm_accept = False
sent = []
frame_answers = {"yes": b"2\r", "no": b"\r", "argv": b"1\r",
                 "allow": b"3\r", "history": b"2\r",
                 "review": b"1\r", "leave": b"\x1b",
                 "reject": b"2\r", "accept": b"1\r", "block": b"2\r",
                 "strict": b"2\r", "loose": b"3\r", "recommended": b"1\r",
                 "done": b"\r", "cloud": b"2\r", "off": b"2\r", "back": b"\x1b"}

def key_bytes(answer, view):
    if isinstance(answer, dict):
        return answer["keys"].encode()
    if answer == "back":
        return b"\x1b"
    compact = re.sub(rb"\s+", b"", view)
    if answer.isdigit() and b"tabnext" in compact and b"enterchoose" in compact:
        # Question Form's digits choose a single answer immediately; an extra
        # Enter would leak into the next host step.
        return answer.encode()
    if b"Agentintegrations" in compact or b"Selectagents" in compact:
        shortcuts = {"hub": b"1", "claude": b"2", "codex": b"3", "claude,codex": b"23"}
        if answer in shortcuts and b"Filtertypeaname" in compact:
            # A longer list, such as one with a retired publisher to remove,
            # uses the filter and Space to mark rows instead of digit shortcuts.
            return b"".join(name.encode() + b" " + b"\x7f" * len(name)
                            for name in answer.split(",")) + b"\r"
        return shortcuts.get(answer, b"") + b"\r"
    if b"Recordrequesthistory" in compact:
        return {"yes": b"1\r", "no": b"2\r"}.get(answer, b"\r")
    if b"Clear existing history".replace(b" ", b"") in compact:
        return {"yes": b"2\r", "no": b"1\r"}.get(answer, b"\r")
    if b"Reviewpendingproposals" in compact and answer == "history":
        return b"3\r"
    if (b"Rulematching" in compact and answer == "argv"
            or b"Workingdirectories" in compact and answer == "within"):
        return b"2\r"
    return frame_answers.get(answer, answer.encode() + b"\r")

def parse(chunk):
    global live, awaiting, confirm_accept
    pending.extend(chunk)
    while pending:
        if pending[0] == 27:
            token = re.match(rb"\x1b\[[0-?]*[ -/]*[@-~]", pending)
            if token is None:
                return
            code = token[0]
            del pending[:len(code)]
            if code == b"\x1b[6n":
                os.write(master, b"\x1b[2;1R")
                live_text.clear()
                awaiting = True
            elif code == b"\x1b[?2004h":
                live = True
            elif code == b"\x1b[?2004l":
                live = False
            elif code in (b"\x1b[?25l", b"\x1b[?25h") and live and live_text.strip():
                explicit = answers and isinstance(answers[0], dict) and answers[0].get("wait")
                matches = explicit and re.sub(rb"\s+", b"", explicit.encode()) in re.sub(rb"\s+", b"", live_text)
                if (awaiting and not explicit) or matches:
                    assert answers, ("unexpected prompt", live_text.decode(errors="replace"))
                    answer = answers.pop(0)
                    sent.append((answer, live_text.decode(errors="replace")[:100]))
                    os.write(master, key_bytes(answer, live_text))
                    confirm_accept = answer == "accept"
                    awaiting = False
                    live_text.clear()
                elif confirm_accept and b"Thischanges" in re.sub(rb"\s+", b"", live_text):
                    os.write(master, b"2\r")
                    confirm_accept = False
            continue
        byte = pending.pop(0)
        if live:
            live_text.append(byte)
        else:
            settled.append(byte)

def drain():
    if select.select([master], [], [], 0)[0]:
        try:
            chunk = os.read(master, 65536)
        except (BlockingIOError, OSError):
            return False
        parse(chunk)
        return bool(chunk)
    return False

try:
    deadline = time.monotonic() + 20
    while control not in select.select([master, control], [], [], 0.05)[0]:
        assert time.monotonic() < deadline, (settled.decode(errors="replace"), live_text.decode(errors="replace"), sent, answers)
        drain()
    code = control.recv(16)
    # Shield has exited, so everything it wrote is already queued.
    while drain():
        pass
    control.close()
    _, error = owner.communicate(timeout=5)
    assert code, ("no exit code", error.decode())
    if not operator:
        assert not answers, ("unused answers", answers, settled.decode(errors="replace"), error.decode())
    print(json.dumps(dict(code=int(code), terminal=settled.decode(errors="replace"),
                          stdout=settled.decode(errors="replace") if operator else "", stderr=error.decode())))
finally:
    if owner.poll() is None:
        # The unreaped owner still leads this fixture's own process group.
        os.killpg(owner.pid, signal.SIGKILL)
    os.close(master)
    owner.wait(timeout=5)
