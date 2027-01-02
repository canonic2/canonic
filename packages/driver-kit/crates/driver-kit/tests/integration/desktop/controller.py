"""Synthetic controller helper. Logs each request and touches no desktop."""
import json
from pathlib import Path
import sys

scenario = sys.argv[2]
window = dict(id=dict(kind="window", id=7), title="Acme", pid=42, x=10, y=20, width=300, height=200)
with (Path(sys.argv[1]) / scenario).open("x") as log:
    for line in sys.stdin:
        request = json.loads(line)
        op = request["op"]
        print(json.dumps(request.get("action", op), sort_keys=True), file=log, flush=True)
        reply = {"ok": True}
        if op == "admit":
            access = request["access"]
            if scenario == "downgrade":
                access["input"] = "shared"
            reply = {"ok": access}
        elif op == "surfaces":
            # The third title fills a page by itself.
            ids = [7, 8, 9, 10] if scenario == "pages" else [7]
            reply = {"ok": [
                window | dict(id=dict(kind="window", id=n), title="A" * 300_000 if n == 9 else "Acme")
                for n in ids
            ]}
        elif op == "input" and scenario == "obscured":
            reply = {"error": "TARGET_OBSCURED"}
        elif op == "input" and scenario == "uncertain":
            reply = {"error": "INPUT_UNCERTAIN"}
        elif op == "input" and scenario == "lost":
            break
        elif op == "screenshot":
            reply = {"ok": "UE5H"}
        elif op == "finish_recording":
            reply = {"ok": dict(duration_ms=1500, bytes=9)}
        print(json.dumps(reply), flush=True)
        if op == "close":
            break
