"""A retained foreground session proves prompt suspension without touching user terminals."""
import fcntl
import os
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import termios
import time

master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 100, 0, 0))
original = termios.tcgetattr(slave)

def terminal():
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

worker = """import os,subprocess,sys,time
child=subprocess.Popen(sys.argv[1:])
print('PROMPT_PID='+str(child.pid),flush=True)
_,status=os.waitpid(child.pid,os.WUNTRACED)
assert os.WIFSTOPPED(status)
print('PROMPT_STOPPED',flush=True)
code=child.wait()
print('PROMPT_EXIT='+str(code),flush=True)
time.sleep(60)
"""
owner = subprocess.Popen([sys.executable, "-c", worker, sys.argv[1], "--exact",
    "interface::output::tests::shared_terminal_suspension_retains_the_draft_and_restores_modes", "--nocapture"],
    stdin=slave, stdout=slave, stderr=slave, preexec_fn=terminal,
    env=dict(os.environ, HUB_PROMPT_SUSPEND_PROBE="1", TERM="xterm-256color", NO_COLOR="1"))
seen = bytearray()

def visible():
    return re.sub(rb"\s+", b"", re.sub(rb"\x1b\[[0-9;?]*[A-Za-z]", b"", seen))

def pump():
    if select.select([master], [], [], 0.05)[0]:
        chunk = os.read(master, 65536)
        seen.extend(chunk)
        for _ in range(chunk.count(b"\x1b[6n")):
            os.write(master, b"\x1b[2;1R")

def wait(condition):
    deadline = time.monotonic() + 10
    while not condition():
        assert owner.poll() is None and time.monotonic() < deadline, seen.decode(errors="replace")
        pump()

def restored_input():
    termios.tcflush(slave, termios.TCIFLUSH)
    os.write(master, b"restored\r")
    assert select.select([slave], [], [], 1)[0]
    assert os.read(slave, 1024) == b"restored\n"
    assert termios.tcgetattr(slave) == original

try:
    wait(lambda: b"Checkoutpath" in visible())
    pid = int(re.search(rb"PROMPT_PID=(\d+)", seen)[1])
    os.write(master, b"kept")
    wait(lambda: b"kept" in visible())
    # The shared prompt handles Ctrl-Z as input; external signals stay host-owned.
    os.write(master, b"\x1a")
    wait(lambda: b"PROMPT_STOPPED" in seen)
    restored_input()
    count = visible().count(b"kept")
    os.kill(pid, signal.SIGCONT)
    wait(lambda: visible().count(b"kept") > count)
    os.write(master, b"\r")
    wait(lambda: b"PROMPT_EXIT=" in seen)
    assert b"PROMPT_EXIT=0" in seen, seen.decode(errors="replace")
    restored_input()
finally:
    if owner.poll() is None:
        os.killpg(owner.pid, signal.SIGKILL)
    os.close(master)
    os.close(slave)
    owner.wait(timeout=5)
