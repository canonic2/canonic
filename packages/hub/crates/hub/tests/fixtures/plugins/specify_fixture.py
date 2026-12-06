#!/usr/bin/env python3
"""Deterministic JSON peer for owned workflow/recovery tests; no model calls."""

import json
import os
from pathlib import Path
import sys
import time

root = Path(os.environ["SPECIFY_INIT_DIR"])
path = root / ".specify" / "test-runs.json"
state = json.loads(path.read_text()) if path.exists() else {"runs": {}, "calls": []}
_, verb, selected, *_ = sys.argv[1:]
if verb == "run" and selected == "wait":
    (root / ".specify" / "native-waiting").write_text("started")
    deadline = time.monotonic() + 15
    while not (root / ".specify" / "release-native").exists():
        if time.monotonic() >= deadline:
            raise RuntimeError("workflow fixture was not released")
        time.sleep(0.01)
state["calls"].append([verb, selected])
inputs = {}
args = sys.argv[1:]
for index, argument in enumerate(args):
    if argument == "--input":
        key, value = args[index + 1].split("=", 1)
        inputs[key] = value
if verb == "run":
    run_id = "run-" + selected
    outcome = {
        "run_id": run_id,
        "workflow_id": selected,
        "status": "failed" if selected == "fail" else "paused",
        "gate": {"prompt": "Review this change", "options": ["approve", "reject"]},
    }
    state["runs"][run_id] = outcome
    state["feature"] = os.environ["SPECIFY_FEATURE_DIRECTORY"]
    state["inputs"] = inputs
elif verb == "resume":
    outcome = state["runs"][selected]
    outcome["status"] = "completed" if inputs.get("verdict") == "approve" else "paused"
    if outcome["status"] == "completed":
        outcome.pop("gate", None)
else:
    outcome = state["runs"][selected]
path.write_text(json.dumps(state))
if verb == "run" and selected == "lost-output":
    print("interrupted outcome stream")
else:
    print(json.dumps(outcome))
sys.exit(1 if outcome["status"] in ("failed", "aborted") else 0)
