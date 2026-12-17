#!/usr/bin/python3
"""Codex CLI stand-in with a hook inventory and startup review.

No hook is trusted in advance. A session starts, recorded in `codex-session`,
only when the launch itself approves every hook the way this version supports:
`--dangerously-bypass-hook-trust` from 0.177.4 in a terminal, or
`-c hooks.state=...` anywhere.
"""

import hashlib
import json
import os
from pathlib import Path
import re
import sys

BYPASS = "--dangerously-bypass-hook-trust"
RELAY = "app-server" in sys.argv
configured = Path.home() / "codex-version"
VERSION = configured.read_text() if configured.exists() else "0.177.4"
SUPPORTS_BYPASS = tuple(map(int, VERSION.split("."))) >= (0, 177, 4)


def project(cwd):
    """Codex reads a linked Git worktree's hooks from its main checkout.

    A Gate worktree has no `.git` file, so Codex reads the hooks it holds. The
    marker gives a Git worktree that behavior where Gate isn't installed.
    """
    root = Path(cwd).resolve()
    link = root / ".git"
    if link.is_file() and not (Path.home() / "codex-reads-checkout-hooks").exists():
        # gitdir: <main>/.git/worktrees/<name>
        return Path(link.read_text().split(": ", 1)[1].strip()).resolve().parents[2]
    return root


def folder_trusted():
    config = Path.home() / ".codex/config.toml"
    return "projects=" in " ".join(sys.argv) or (
        config.exists() and "trust_level" in config.read_text()
    )


def inventory(cwd):
    source = project(cwd) / ".codex/hooks.json"
    if not folder_trusted() or not source.exists():
        return []
    rows = []
    for event, groups in json.loads(source.read_text())["hooks"].items():
        name = re.sub(r"(?<!^)(?=[A-Z])", "_", event).lower()
        for index, group in enumerate(groups):
            content = json.dumps(group, sort_keys=True).encode()
            rows.append(
                {
                    "key": f"{source}:{name}:{index}:0",
                    "enabled": True,
                    "currentHash": "sha256:" + hashlib.sha256(content).hexdigest(),
                    "trustStatus": "untrusted",
                }
            )
    return rows


def unapproved():
    if BYPASS in sys.argv and not RELAY:
        return []
    approved = dict(
        re.findall(r'"([^"]+)" = \{ trusted_hash = "([^"]+)" \}', " ".join(sys.argv))
    )
    return [
        hook["key"]
        for hook in inventory(os.getcwd())
        if approved.get(hook["key"]) != hook["currentHash"]
    ]


def report(state):
    print(f"\x1b]7501;{state}:app=codex\x1b\\", end="", flush=True)


if BYPASS in sys.argv and not SUPPORTS_BYPASS:
    sys.exit(f"error: unexpected argument '{BYPASS}' found")

if RELAY:
    for line in sys.stdin:
        request = json.loads(line)
        if request["method"] == "initialize":
            result = {"userAgent": f"canonic-hub/{VERSION} (Mac OS; x86_64)"}
        elif request["method"] == "hooks/list":
            result = {
                "data": [
                    {"cwd": cwd, "errors": [], "hooks": inventory(cwd)}
                    for cwd in request["params"]["cwds"]
                ]
            }
        elif request["method"] == "thread/start":
            # A relayed turn would skip unapproved hooks without asking.
            skipped = unapproved()
            Path("codex-session").write_text(f"skipped {skipped}" if skipped else "relayed")
            sys.exit(0)
        else:
            continue
        print(json.dumps({"id": request["id"], "result": result}), flush=True)
    sys.exit(0)

if not folder_trusted():
    covered = "covered" if BYPASS in sys.argv else "uncovered"
    Path("codex-session").write_text(f"folder question, hooks {covered}")
    report("state=blocked:kind=permission:id=startup/trust")
elif unapproved():
    Path("codex-session").write_text("native hook review")
    print("Hooks need review", flush=True)
    report("state=blocked:kind=permission:id=startup/hooks")
else:
    Path("codex-session").write_text(sys.argv[-1])
    report("state=idle")
for line in sys.stdin:
    pass
