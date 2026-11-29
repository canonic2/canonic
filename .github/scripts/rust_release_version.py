"""Select a stable Cargo version to publish after a push to main."""

import json
from pathlib import Path
import subprocess
import sys
import tomllib
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from release_version import stable_version_bump


def stable_bump(previous, current):
    if current.get("publish") != ["crates-io"]:
        return None
    return stable_version_bump(previous["version"], current["version"])


def registry_versions(name):
    request = Request(
        f"https://index.crates.io/ca/no/{name}",
        headers={"User-Agent": "canonic-package-release", "Cache-Control": "no-cache"},
    )
    try:
        with urlopen(request, timeout=15) as response:
            return {json.loads(line)["vers"] for line in response if line.strip()}
    except HTTPError as error:
        if error.code == 404:
            return set()
        raise


def main(package, previous_commit):
    manifest = Path("packages", package, "Cargo.toml")
    previous = subprocess.check_output(
        ["git", "show", f"{previous_commit}:{manifest.as_posix()}"],
        text=True,
    )
    current = tomllib.loads(manifest.read_text(encoding="utf-8"))["package"]
    version = stable_bump(tomllib.loads(previous)["package"], current)
    if version is None:
        print("No stable version bump to publish.", file=sys.stderr)
        return

    name = f"canonic-{package}"
    if current["name"] != name:
        raise ValueError(f"Expected {name} in {manifest}")
    versions = registry_versions(name)
    if not versions:
        print(f"Bootstrap {name} on crates.io before automatic releases.", file=sys.stderr)
    elif version in versions:
        print(f"{name} {version} already exists on crates.io.", file=sys.stderr)
    else:
        print(version)


if __name__ == "__main__":
    main(*sys.argv[1:])
