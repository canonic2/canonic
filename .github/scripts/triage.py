"""Issue triage for this repository: label sync, intake labels and needs-info follow-up.

Every effect goes through the `gh` CLI with the workflow's token. The functions
that decide what to do are pure, so the tests cover them without GitHub.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path
from urllib.parse import quote

CONFIG = Path(__file__).resolve().parent.parent / "labels.json"
# Marks this script's own needs-info comment, so a later run can find it.
MARKER = "<!-- triage:needs-info-nudge -->"


def load_config(path: Path = CONFIG) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def label_changes(wanted: list[dict], existing: list[dict]) -> tuple[list[dict], list[dict]]:
    """Labels to create and labels to update. Labels not in `wanted` are kept."""
    current = {label["name"].lower(): label for label in existing}
    create, update = [], []
    for label in wanted:
        found = current.get(label["name"].lower())
        if found is None:
            create.append(label)
        elif (found.get("color", "").lower(), found.get("description") or "") != (
            label["color"].lower(),
            label["description"],
        ):
            update.append(label)
    return create, update


def product_for_title(title: str, prefixes: dict[str, str]) -> str | None:
    """The product label for a `[Product] …` title, matched case-insensitively."""
    head = title.strip().lower()
    for prefix, label in prefixes.items():
        if head.startswith(prefix.lower()):
            return label
    return None


def intake_labels(title: str, labels: list[str], action: str, config: dict) -> list[str]:
    """Labels to add to an issue. Never removes a label a person chose."""
    have = {label.lower() for label in labels}
    add = []
    product = product_for_title(title, config["title_prefixes"])
    if product and not any(label.startswith("product: ") for label in have):
        add.append(product)
    triaged = {label.lower() for label in config["triaged_labels"]}
    if action == "opened" and "needs-triage" not in have and not have & triaged:
        add.append("needs-triage")
    return add


def needs_info_action(
    updated_at: datetime, nudged_at: datetime | None, now: datetime, nudge_days: int, close_days: int
) -> str | None:
    """`nudge`, `close` or None for an issue labeled needs-info.

    A nudge waits `nudge_days` without activity. Closing waits `close_days`
    after the nudge, and any activity after the nudge (other than the nudge
    itself) keeps the issue open.
    """
    if nudged_at is None:
        return "nudge" if now - updated_at >= timedelta(days=nudge_days) else None
    if updated_at - nudged_at > timedelta(minutes=5):
        return None
    return "close" if now - nudged_at >= timedelta(days=close_days) else None


def parse_time(value: str) -> datetime:
    return datetime.fromisoformat(value.replace("Z", "+00:00"))


def gh(*args: str) -> str:
    return subprocess.run(["gh", *args], check=True, capture_output=True, text=True).stdout


def repo() -> str:
    return os.environ["GH_REPO"]


def sync_labels(config: dict) -> None:
    existing = json.loads(gh("api", f"repos/{repo()}/labels", "--paginate", "--slurp"))
    existing = [label for page in existing for label in page]
    create, update = label_changes(config["labels"], existing)
    for label in create:
        gh("api", f"repos/{repo()}/labels", "--method", "POST",
           "-f", f"name={label['name']}", "-f", f"color={label['color']}",
           "-f", f"description={label['description']}")
        print(f"created {label['name']}")
    for label in update:
        gh("api", f"repos/{repo()}/labels/{quote(label['name'], safe='')}", "--method", "PATCH",
           "-f", f"color={label['color']}", "-f", f"description={label['description']}")
        print(f"updated {label['name']}")


def label_issue(config: dict) -> None:
    number = os.environ["ISSUE_NUMBER"]
    labels = [label["name"] for label in json.loads(os.environ.get("ISSUE_LABELS") or "[]")]
    add = intake_labels(os.environ.get("ISSUE_TITLE", ""), labels, os.environ["ISSUE_ACTION"], config)
    if add:
        gh("issue", "edit", number, "--add-label", ",".join(add))
        print(f"#{number}: added {', '.join(add)}")


def follow_up_needs_info(config: dict, now: datetime | None = None) -> None:
    settings = config["needs_info"]
    now = now or datetime.now(timezone.utc)
    issues = json.loads(gh("issue", "list", "--state", "open", "--label", settings["label"],
                           "--limit", "200", "--json", "number,updatedAt"))
    for issue in issues:
        number = str(issue["number"])
        comments = json.loads(gh("api", f"repos/{repo()}/issues/{number}/comments", "--paginate",
                                 "--slurp"))
        nudges = [parse_time(c["created_at"]) for page in comments for c in page if MARKER in c["body"]]
        action = needs_info_action(parse_time(issue["updatedAt"]), max(nudges, default=None), now,
                                   settings["nudge_after_days"], settings["close_after_days"])
        if action == "nudge":
            gh("issue", "comment", number, "--body",
               f"{MARKER}\nThis issue is waiting for more information. It will be closed in "
               f"{settings['close_after_days']} days unless someone adds it or replies.")
            print(f"#{number}: nudged")
        elif action == "close":
            gh("issue", "close", number, "--reason", "not planned", "--comment",
               "Closing for now: the requested information didn't arrive. Reopen with the details.")
            print(f"#{number}: closed")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["sync-labels", "label-issue", "needs-info"])
    command = parser.parse_args(argv).command
    config = load_config()
    {"sync-labels": sync_labels, "label-issue": label_issue, "needs-info": follow_up_needs_info}[command](config)
    return 0


if __name__ == "__main__":
    sys.exit(main())
