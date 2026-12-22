"""Identify Agent Kit release changes that cannot affect path dependents."""

from pathlib import Path
import subprocess
import sys
import tomllib


MANIFEST = "packages/agent-kit/Cargo.toml"
RELEASE_FILES = {
    MANIFEST,
    "packages/agent-kit/Cargo.lock",
    "packages/agent-kit/CHANGELOG.md",
}
RELEASE_WORKFLOWS = {
    ".github/workflows/cd-agent-kit.yml",
    ".github/workflows/ci-agent-kit.yml",
    ".github/workflows/ci-agent-kit-consumers.yml",
    ".github/workflows/ci-hub.yml",
    ".github/workflows/ci-testrun.yml",
    ".github/scripts/agent_kit_consumer_checks.py",
    ".github/scripts/test_agent_kit_consumer_checks.py",
}


def without_packaging_metadata(text):
    manifest = tomllib.loads(text)
    package = manifest.get("package", manifest.get("workspace", {}).get("package", {}))
    for field in ("include", "publish", "repository"):
        package.pop(field, None)
    return manifest


def packaging_only(changed, previous_manifest, current_manifest):
    # Workflow-only changes still run the consumer suites. A dependency uses
    # its consumer's lockfile and does not depend on this crate's changelog.
    if not changed & RELEASE_FILES or changed - RELEASE_FILES - RELEASE_WORKFLOWS:
        return False
    if MANIFEST not in changed:
        return True
    if previous_manifest is None or current_manifest is None:
        return False
    return without_packaging_metadata(previous_manifest) == without_packaging_metadata(
        current_manifest
    )


def main(base):
    raw_paths = subprocess.check_output(
        ["git", "diff", "--name-only", "--no-renames", "-z", base, "HEAD", "--"]
    )
    changed = set(raw_paths.decode(errors="surrogateescape").split("\0")) - {""}
    previous = None
    current = None
    if MANIFEST in changed and Path(MANIFEST).is_file():
        before = subprocess.run(
            ["git", "show", f"{base}:{MANIFEST}"], capture_output=True, text=True
        )
        if before.returncode == 0:
            previous = before.stdout
            current = Path(MANIFEST).read_text(encoding="utf-8")
    print(f"packaging-only={str(packaging_only(changed, previous, current)).lower()}")


if __name__ == "__main__":
    main(sys.argv[1])
