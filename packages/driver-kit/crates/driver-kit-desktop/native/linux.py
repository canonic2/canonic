"""Local AT-SPI owner. Start with --virtual for a private X server and D-Bus."""
import fcntl
import json
import os
import select
import subprocess
import sys
from pathlib import Path

if sys.argv[1:] == ["--virtual"]:
    # Do this before importing GTK or initializing an accessibility connection.
    env = {key: os.environ[key] for key in ("HOME", "USER", "LANG", "XDG_RUNTIME_DIR")
           if key in os.environ}
    env.update(PATH="/usr/bin:/bin", GDK_BACKEND="x11", QT_QPA_PLATFORM="xcb",
               QT_LINUX_ACCESSIBILITY_ALWAYS_ON="1")
    os.execve("/usr/bin/xvfb-run", ["xvfb-run", "-a", "/usr/bin/dbus-run-session",
              "--", sys.executable, os.path.abspath(__file__), "--private"], env)

import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi

VIRTUAL = sys.argv[1:] == ["--private"]
ROLES = {"push button": "button", "entry": "textbox", "text": "textbox", "image": "img",
         "radio button": "radio", "check box": "checkbox", "frame": "window",
         "combo box": "combobox", "page tab": "tab", "list item": "listitem"}


class Refusal(Exception):
    pass


def children(node):
    count = node.get_child_count()
    if not 0 <= count <= 4096:
        raise Refusal("INCONCLUSIVE")
    for i in range(count):
        child = node.get_child_at_index(i)
        if child is None:
            raise Refusal("INCONCLUSIVE")
        yield child


class Owner:
    def __init__(self):
        self.child = None
        self.lease = None
        self.pid_fd = None
        self.previous = None
        self.breached = False

    def open(self, message):
        plan = message["plan"]
        strategy = plan["strategy"]
        self.path = Path(plan["path"]).resolve(strict=True)
        self.mode = plan["mode"]
        if self.lease is not None or plan["assurance"] != "monitored":
            raise Refusal("CAPABILITY_UNAVAILABLE")
        try:
            self.lease = open(message["lease"], "a")
            fcntl.flock(self.lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as exc:
            raise Refusal("TARGET_BUSY") from exc
        except OSError as exc:
            raise Refusal("LEASE_UNAVAILABLE") from exc
        if VIRTUAL and strategy["kind"] == "virtual_display":
            self.child = subprocess.Popen([self.path], stdin=subprocess.DEVNULL,
                                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            self.pid = self.child.pid
        elif not VIRTUAL and strategy["kind"] == "attach" and self.mode in ("background", "hidden"):
            self.pid = strategy["pid"]
        else:
            raise Refusal("CAPABILITY_UNAVAILABLE")
        self.pid_fd = os.pidfd_open(self.pid)
        self.poller = select.poll()
        self.poller.register(self.pid_fd, select.POLLIN)
        return self.state()

    def windows(self):
        for app in children(Atspi.get_desktop(0)):
            if app.get_process_id() == self.pid:
                return list(children(app))
        raise Refusal("INCONCLUSIVE")

    def state(self):
        if self.poller.poll(0) or Path(f"/proc/{self.pid}/exe").resolve() != self.path:
            raise Refusal("TARGET_EXITED")
        # State is relative to the operator's display. Never reuse the host bus
        # for a virtual session or forward global events to it.
        active = visible = False
        if not VIRTUAL and not self.breached:
            try:
                windows = self.windows()
                if not windows:
                    raise Refusal("INCONCLUSIVE")
                for window in windows:
                    states = window.get_state_set()
                    active |= states.contains(Atspi.StateType.ACTIVE)
                    visible |= states.contains(Atspi.StateType.SHOWING)
            except Exception:
                self.breached = True
        self.breached |= active or (visible and self.mode == "hidden")
        if self.breached:
            raise Refusal("PRESENTATION_VIOLATION")
        return dict(pid=self.pid, active=active, visible=visible,
                    dock=False if VIRTUAL else None, breached=False)

    def tree(self):
        nodes = []

        def visit(node, parent, depth):
            if depth > 48 or len(nodes) >= 4096 or node.get_process_id() != self.pid:
                raise Refusal("INCONCLUSIVE")
            states = node.get_state_set()
            native = node.get_role_name()
            secure = node.get_role() == Atspi.Role.PASSWORD_TEXT
            value = None
            if not secure and "Text" in node.get_interfaces():
                if Atspi.Text.get_character_count(node) > 65536:
                    raise Refusal("INCONCLUSIVE")
                value = Atspi.Text.get_text(node, 0, -1)
            index = len(nodes)
            nodes.append((node, dict(parent=parent, role=ROLES.get(native, native.replace(" ", "")),
                                     native_role=native, name="" if secure else node.get_name() or "",
                                     identifier=node.get_accessible_id() or "", protected=secure,
                                     value=value, enabled=states.contains(Atspi.StateType.ENABLED))))
            if not secure:
                for child in children(node):
                    visit(child, index, depth + 1)

        for window in self.windows():
            visit(window, None, 0)
        return nodes

    def request(self, message):
        op = message["op"]
        if op == "open":
            return self.open(message)
        if op not in ("observe", "act"):
            raise Refusal("CAPABILITY_UNAVAILABLE")
        self.state()
        current = self.tree()
        if op == "observe":
            self.previous = current
            return dict(state=self.state(), complete=True, controls=[item for _, item in current])
        prior, self.previous = self.previous, None
        if prior != current or not 0 <= message["index"] < len(current):
            raise Refusal("STALE_ELEMENT")
        node, info = current[message["index"]]
        if info["protected"] or not info["enabled"]:
            raise Refusal("PERMISSION_DENIED")
        action = message["action"]
        self.state()
        if action["kind"] == "set_value":
            if "EditableText" not in node.get_interfaces():
                raise Refusal("CAPABILITY_UNAVAILABLE")
            delivered = node.get_editable_text_iface().set_text_contents(action["value"])
        else:
            if "Action" not in node.get_interfaces():
                raise Refusal("CAPABILITY_UNAVAILABLE")
            actions = node.get_action_iface()
            accepted = {"press": ["press", "click", "activate"], "select": ["select"],
                        "increment": ["increment"], "decrement": ["decrement"],
                        "show_menu": ["show menu"]}[action["kind"]]
            match = next((i for i in range(actions.get_n_actions())
                          if actions.get_action_name(i).lower() in accepted), None)
            if match is None:
                raise Refusal("CAPABILITY_UNAVAILABLE")
            delivered = actions.do_action(match)
        if not delivered:
            raise Refusal("INPUT_UNCERTAIN")
        try:
            return self.state()
        except Exception as exc:
            raise Refusal("INPUT_UNCERTAIN") from exc

    def close(self):
        if self.pid_fd is not None:
            os.close(self.pid_fd)
            self.pid_fd = None
        if self.child and self.child.poll() is None:
            self.child.terminate()
            try:
                self.child.wait(timeout=4)
            except subprocess.TimeoutExpired:
                self.child.kill()
                self.child.wait()


def main():
    owner = Owner()
    try:
        while True:
            watch = owner.pid_fd is not None and not VIRTUAL and not owner.breached
            if watch and not select.select([sys.stdin], [], [], 0.15)[0]:
                try:
                    owner.state()
                except Exception:
                    owner.breached = True
                continue
            line = sys.stdin.readline()
            if not line:
                break
            message = json.loads(line)
            if message["op"] == "close":
                owner.close()
                print(json.dumps({"ok": True}), flush=True)
                return
            try:
                reply = {"ok": owner.request(message)}
            except Refusal as exc:
                reply = {"error": str(exc)}
            except Exception:
                reply = {"error": "INPUT_UNCERTAIN" if message["op"] == "act" else "INCONCLUSIVE"}
            print(json.dumps(reply), flush=True)
    finally:
        owner.close()


if __name__ == "__main__":
    main()
