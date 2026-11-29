"""Names and committed version checks shared by the CLI release builders."""

import re
import tomllib


TARGETS = (
    "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin", "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc",
)
VERSION = re.compile(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)")


def archive_name(product, version, target):
    suffix = ".zip" if target.endswith("-msvc") else ".tar.gz"
    return f"{product}-{version}-{target}{suffix}"


def release_notes(changelog, version):
    headings = list(re.finditer(r"^## (.+)$", changelog, re.MULTILINE))
    matches = [index for index, heading in enumerate(headings) if heading[1] == version]
    if len(matches) != 1:
        raise ValueError(f"Expected one '## {version}' entry in CHANGELOG.md")
    index = matches[0]
    end = headings[index + 1].start() if index + 1 < len(headings) else len(changelog)
    notes = changelog[headings[index].end():end].strip()
    if not notes:
        raise ValueError(f"CHANGELOG.md entry {version} is empty")
    return notes + "\n"


def prepared_release(package, product, version):
    if not VERSION.fullmatch(version):
        raise ValueError("Expected a stable version (MAJOR.MINOR.PATCH)")
    for manifest in ("Cargo.toml", "Cargo.lock"):
        packages = tomllib.loads((package / manifest).read_text(encoding="utf-8"))["package"]
        if isinstance(packages, dict):
            packages = [packages]
        if not any(item["name"] == f"canonic-{product}" and item["version"] == version for item in packages):
            raise ValueError(f"{manifest} does not declare {product} {version}")
    return release_notes((package / "CHANGELOG.md").read_text(encoding="utf-8"), version)
