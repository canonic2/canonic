"""Select the Lattice version to publish after a push to main."""

import json
from pathlib import Path
import subprocess
import sys
from urllib.error import HTTPError
from urllib.parse import quote
from urllib.request import Request, urlopen

from release_version import stable_version_bump


NAME = "@canonic2/lattice"
REGISTRY = "https://registry.npmjs.org/"
MANIFEST = Path("packages/lattice/package.json")


def registry_versions():
    request = Request(
        REGISTRY + quote(NAME, safe="@"),
        headers={
            "Accept": "application/vnd.npm.install-v1+json",
            "Cache-Control": "no-cache",
            "User-Agent": "canonic-package-release",
        },
    )
    try:
        with urlopen(request, timeout=15) as response:
            return set(json.load(response)["versions"])
    except HTTPError as error:
        if error.code == 404:
            return set()
        raise


def main(previous_commit):
    current = json.loads(MANIFEST.read_text(encoding="utf-8"))
    if current["name"] != NAME:
        raise ValueError(f"Expected {NAME} in {MANIFEST}")
    config = current.get("publishConfig", {})
    if (
        current.get("private")
        or config.get("access") != "public"
        or config.get("registry") != REGISTRY
    ):
        print(f"{NAME} must be configured for public npm publishing.", file=sys.stderr)
        return

    previous = subprocess.check_output(
        ["git", "show", f"{previous_commit}:{MANIFEST.as_posix()}"], text=True
    )
    version = stable_version_bump(json.loads(previous)["version"], current["version"])
    if version is None:
        print("No stable version bump to publish.", file=sys.stderr)
        return

    versions = registry_versions()
    if not versions:
        print(f"Bootstrap {NAME} on npm before automatic releases.", file=sys.stderr)
    elif version in versions:
        print(f"{NAME} {version} already exists on npm.", file=sys.stderr)
    else:
        print(version)


if __name__ == "__main__":
    main(sys.argv[1])
