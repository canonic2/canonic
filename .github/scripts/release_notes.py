"""Print a package version's CHANGELOG.md entry for its GitHub release."""

from pathlib import Path
import sys


def section_headings(lines):
    """Yield (index, title) for each `## ` heading outside fenced code blocks."""
    fence = None
    for i, line in enumerate(lines):
        marker = line.lstrip()[:3]
        if marker in ("```", "~~~"):
            fence = None if fence == marker else fence or marker
        elif fence is None and line.startswith("## "):
            yield i, line[3:].strip()


def changelog_entry(text, version):
    """Return the body under `## VERSION`, or None when the entry is missing or empty."""
    lines = text.splitlines()
    headings = list(section_headings(lines))
    start = next((i + 1 for i, title in headings if title == version), None)
    if start is None:
        return None
    end = next((i for i, _ in headings if i >= start), len(lines))
    body = "\n".join(lines[start:end]).strip()
    return body or None


def main(changelog, version):
    path = Path(changelog)
    entry = changelog_entry(path.read_text(encoding="utf-8"), version) if path.is_file() else None
    if entry is None:
        print(f"::error::Add a '## {version}' entry to {path} before releasing.", file=sys.stderr)
        return 1
    print(entry)
    return 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
