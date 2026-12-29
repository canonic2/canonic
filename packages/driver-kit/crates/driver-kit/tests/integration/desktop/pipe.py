"""Synthetic isolated owner. No application access."""
import fcntl
import json
import os
from pathlib import Path
import sys
import time

state = dict(pid=os.getpid(), active=False, visible=False, dock=False, breached=False)
scenario = sys.argv[2]
with (Path(sys.argv[1]) / scenario).open("x") as log:
    for line in sys.stdin:
        request = json.loads(line)
        op = request["op"]
        print(op, file=log, flush=True)
        reply = state
        if op == "admit":
            reply = request["plan"]
            if scenario == "downgrade":
                reply["assurance"] = "monitored"
        elif op == "open":
            lease = open(request["lease"], "a")
            try:
                fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                print(json.dumps({"error": "TARGET_BUSY"}), flush=True)
                continue
        elif op == "observe":
            control = dict(role="button", native_role="Button", name="Acme",
                           identifier="test", enabled=True, protected=False)
            reply = dict(state=state, complete=True, controls=[control])
        elif op == "act":
            if scenario == "uncertain":
                print(json.dumps({"error": "INPUT_UNCERTAIN"}), flush=True)
                continue
            break
        elif op == "close":
            reply = True
        print(json.dumps({"ok": reply}), flush=True)
    if scenario == "disconnect":
        root = Path(sys.argv[1])
        (root / "closing").touch()
        deadline = time.monotonic() + 10
        while not (root / "release").exists() and time.monotonic() < deadline:
            time.sleep(0.01)
