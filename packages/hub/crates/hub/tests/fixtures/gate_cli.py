#!/usr/bin/env python3
"""Hub's external Gate protocol fixture. Real Git owns only disposable entries.

This does not implement or verify Gate ownership policy. It lets Hub tests own
every response and failure without importing Gate or accessing a user profile.
"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

args = sys.argv[1:]
if args == ["--version"]:
    print("gate 0.14.0")
    sys.exit(0)
state_path = Path(__file__).with_suffix(".json")
state = json.loads(state_path.read_text())
source = Path(state["source"])
git_source = Path(state["git_source"])
with state_path.with_suffix(".jsonl").open("a") as output:
    output.write(json.dumps({"args": args, "cwd": os.getcwd()}) + "\n")
if args == ["worktree", "add", "--help"]:
    if state.get("nested_worktrees_unsupported"):
        print("New worktree folder outside the main worktree")
    else:
        print("New worktree folder outside the main worktree, or .gate/worktrees/<name> inside it")
    sys.exit(0)
assert args.pop(0) == "--json", args

def save():
    state_path.write_text(json.dumps(state))

def result(data):
    print(json.dumps({"version": 1, "ok": True, "data": data}))

def refuse(message, category="fixture_refusal", context=None):
    print(json.dumps({"version": 1, "ok": False, "error": {
        "code": "gate_error", "message": message,
        "context": {"category": category, "fixture": True, **(context or {})}}}))
    sys.exit(1)

def git(root, *arguments):
    process = subprocess.run(["git", "-c", "core.hooksPath=/dev/null", "-c", "maintenance.auto=false", "-c", "gc.auto=0", *arguments], cwd=root, capture_output=True, text=True)
    if process.returncode:
        refuse(process.stderr)
    return process.stdout.strip()

if state.get("malformed"):
    print("invalid json")
    sys.exit(0)

if args[:2] == ["worktree", "add"]:
    destination = Path(args[2])
    branch = args[args.index("--branch") + 1]
    selectors = [args[index + 1] for index, word in enumerate(args) if word == "--repo-from"]
    if state.get("require_selection") and not selectors:
        refuse("choose the remote branch or HEAD explicitly", "remote_branch_unselected", {
            "repository": "a", "remote_branches": ["origin/review"],
            "preparation": {"state": "none", "source": str(source), "destination": str(destination)}})
    if "a=policy-block" in selectors:
        refuse("selected committed policy declares incompatible repository IDs", "worktree_repository_set_mismatch", {
            "source_repositories": ["a"], "worktree_repositories": ["b"],
            "policy_candidates": [{"repository": "a", "base_oid": "fixture-commit"}],
            "preparation": {"state": "none", "source": str(source), "destination": str(destination)}})
    if "a=conflict" in selectors:
        inspect = {"tool": "worktree_list", "command": "gate worktree list", "prerequisites": "Inspect the retained preparation."}
        refuse("Inspect the retained preparation. gate worktree list: worktree overlap differs", "composition_conflict", {
            "paths": ["README.md"], "repositories": ["a", "b"], "base_oids": {"a": "one", "b": "two"},
            "next_actions": [inspect], "recovery_command": None,
            "preparation": {"state": "none", "source": str(source), "destination": str(destination), "next_actions": [inspect]}})
    previous = state.get("worktree")
    if previous:
        if previous["location"] != str(destination) or previous["branch"] != branch:
            refuse("worktree request changed")
        previous["ready"] = True
        save()
        result(previous)
        sys.exit(0)
    entry = state_path.parent / "entries" / "review"
    entry.parent.mkdir(exist_ok=True)
    existed = bool(git(git_source, "for-each-ref", "--format=%(refname)", "refs/heads/" + branch))
    selectors = [args[index + 1] for index, word in enumerate(args) if word == "--repo-from"]
    revision = next((value.split("=", 1)[1] for value in selectors if value.startswith("a=")), "HEAD")
    command = ["worktree", "add"]
    if not existed:
        command += ["-b", branch]
    command += [str(entry), branch if existed else revision]
    git(git_source, *command)
    destination.mkdir(parents=True)
    for name in ["tracked", ".gitignore"]:
        shutil.copyfile(entry / name, destination / name)
    shutil.copyfile(source / "gate.yml", destination / "gate.yml")
    shutil.copyfile(source / "hub.yml", destination / "hub.yml")
    head = git(entry, "rev-parse", "HEAD")
    report = {"location": str(destination), "source": str(source), "branch": branch,
        "ready": True, "repositories": ["a"], "repository_details": {"a": {
            "source_entry": str(git_source), "worktree_entry": str(entry),
            "branch_created": not existed, "base_oid": head, "head_oid": head,
            "branch": branch, "observation": "verified"}}}
    if state.get("omit_branch_provenance"):
        del report["repository_details"]["a"]["branch_created"]
    state["worktree"] = report
    if state.pop("fail_after_add", False):
        report["ready"] = False
        save()
        refuse("fixture stopped after native creation", "interrupted")
    save()
    result(report)
elif args == ["worktree", "list"]:
    if state.get("list_refused"):
        refuse("fixture refused the worktree list", "list_refused")
    report = state.get("worktree")
    worktrees = state.get("worktrees_override", [report] if report and not state.get("removed") else [])
    result({"source": str(source), "worktrees": worktrees,
        **({} if state.get("no_preparation_support") else {"preparation_observation": state.get("preparation_observation", "verified")})})
elif args in (["worktree", "status"], ["worktree", "status", "--runtime"]):
    runtime = "--runtime" in args
    if runtime and state.get("runtime_status_unsupported"):
        print("error: unexpected argument '--runtime' found", file=sys.stderr)
        sys.exit(2)
    if runtime and state.get("runtime_status_refused"):
        refuse("fixture refused runtime status")
    report = state.get("worktree")
    if not report or report["location"] != os.getcwd() or state.get("removed"):
        if source == Path.cwd():
            refuse("not a Gate worktree")
        refuse("worktree not registered")
    if runtime:
        report = {field: report[field] for field in
                  ("location", "source", "branch", "ready", "repositories", "repository_details")}
        report["repository_details"] = {
            repo: {field: entry[field] for field in ("source_entry", "worktree_entry") if field in entry}
            for repo, entry in report["repository_details"].items()}
    result(report)
elif args[:2] == ["worktree", "remove"]:
    report = state.get("worktree")
    if not report or report["location"] != args[2]:
        refuse("unknown worktree")
    heads = {name: detail["head_oid"] for name, detail in report["repository_details"].items()}
    assert os.environ.get("GATE_WORKTREE_REMOVE_NO_WAIT") == "1"
    if state.get("overlap"):
        state_path.with_name(f"scan-{os.getpid()}").touch()
        deadline = time.monotonic() + 10
        while len(list(state_path.parent.glob("scan-*"))) < 2:
            if time.monotonic() >= deadline:
                refuse("the second removal preview never entered Gate")
            time.sleep(0.01)
    busy = state_path.with_suffix(".busy")
    if busy.exists() and busy.read_text() in ("all", "once", "confirm" if "--confirm" in args else "preview"):
        if busy.read_text() == "once":
            busy.unlink()
        refuse("worktree is busy", "source_busy", {"retryable": True, "lease_acquired": False, "nonblocking": True})
    discard = "--discard-changes" in args
    if state.get("removed") and state.get("removed_discard", False) != discard:
        refuse(state.get("discard_mismatch_message", "discard selection differs from retained removal"))
    changes = state.get("discard_changes_override", {"count": 1, "examples": [{"path": "draft.txt", "status": "??"}]}) if discard else None
    digest = hashlib.sha256(json.dumps([report["location"], heads, discard, state.get("discard_revision", 0)]).encode()).hexdigest()
    if "--confirm" in args:
        if args[args.index("--confirm") + 1] != digest:
            refuse("worktree inventory changed")
        # One confirmed call fails: before any effect, as the worktree changes, or after removal.
        failure = state.pop("confirm_failure", None)
        if failure == "changed":
            state["discard_revision"] = state.get("discard_revision", 0) + 1
        if failure in ("refused", "changed"):
            save()
            refuse("fixture refused the confirmed removal")
        if not state.get("removed"):
            for detail in report["repository_details"].values():
                git(git_source, "worktree", "remove", detail["worktree_entry"])
            if Path(report["location"]).exists():
                shutil.rmtree(report["location"])
            state["removed"] = True
            state["removed_discard"] = discard
            save()
        if failure == "after_removal":
            save()
            refuse("fixture failed after removing the worktree")
    removed = state.get("removed", False)
    result({"location": report["location"], "source": report["source"], "branch": report["branch"],
        "ready": False, "repositories": report["repositories"], "repository_details": report["repository_details"],
        "digest": digest, "heads": heads, "removed": removed,
        "confirmation_required": not removed,
        **({} if state.get("no_discard_support") else {"discard_changes": discard, "changes": changes})})
elif args == ["explain", "--stdin"]:
    paths = [item.decode() for item in sys.stdin.buffer.read().split(b"\0") if item]
    results = state.get("explain_override", [{"path": item.rstrip("/"), "owners": [] if item.rstrip("/") == ".env" else ["a"],
        "ignored": item.rstrip("/") in ["deps", ".env"]} for item in paths])
    result({"paths": results})
elif args[:2] == ["remote", "show"]:
    if state.get("remote_refuse"):
        refuse("remote is not bound in Gate", "remote_unbound")
    repository, remote = args[3], args[4]
    entries = state.get("status_override", {}).get("repositories", [])
    entry = next((row["git_entry"] for row in entries if row.get("repo") == repository), str(git_source))
    url = git(Path(entry), "config", "--get", f"remote.{remote}.url").strip()
    result({"repo": repository, "remote": remote, "url": url})
elif args in (["status"], ["status", "--all-repos"], ["status", "--all-repos", "--entries-only"]):
    result(state.get("status_override", {"entries_only": "--entries-only" in args, "repositories": [{"repo": "a", "changes": [], "git_entry": state["git_source"]}]}))
else:
    refuse("unsupported fixture command: " + repr(args))
