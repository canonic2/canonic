"""Collect Shield's dependency notices from the locked Cargo graph."""

import json
from pathlib import Path
import re
import shutil


PACKAGE = Path(__file__).resolve().parents[1]
FIRST_PARTY = {"canonic-shield", "canonic-mcp-kit", "canonic-registry-kit", "canonic-tui-kit"}


def dependencies(data):
    packages = {item["id"]: item for item in data["packages"]}
    nodes = {node["id"]: node for node in data["resolve"]["nodes"]}
    seen, pending = set(), [data["resolve"]["root"]]
    while pending:
        identity = pending.pop()
        if identity in seen:
            continue
        seen.add(identity)
        if len(seen) > 2048:
            raise RuntimeError("Unexpected dependency graph size")
        pending.extend(dep["pkg"] for dep in nodes[identity]["deps"] if any(kind["kind"] != "dev" for kind in dep["dep_kinds"]))
    return [packages[identity] for identity in sorted(seen)]


def shared_upstream_license(item, crates):
    # These versions omitted the workspace's MIT license from their crate archives.
    if item["license"] != "MIT":
        return None
    name, version, repository = item["name"], item["version"], item["repository"]
    if (name in {"uuid-simd", "vsimd"} and version == "0.8.0"
            and repository == "https://github.com/Nugine/simd"):
        vcs = Path(item["manifest_path"]).with_name(".cargo_vcs_info.json")
        commit = json.loads(vcs.read_text(encoding="utf-8"))["git"]["sha1"]
        if commit == "d74c030d9dc4f3cae02146d1f497ff62726ef09a":
            return PACKAGE / "third-party/simd-0.8.0.LICENSE"
    if (name in {"jsonschema-regex", "jsonschema-value"} and version == "0.63.2"
            and repository == "https://github.com/Stranger6667/jsonschema"):
        for sibling in crates:
            if sibling["name"] == "jsonschema" and all(
                    sibling[field] == item[field] for field in ("version", "source", "repository", "license")):
                return Path(sibling["manifest_path"]).parent / "LICENSE"
    if name == "windows-permissions" and version == "0.2.4":
        return PACKAGE / "third-party/windows-permissions-0.2.4/NOTICE.txt"
    return None


def stage_notices(stage, crates, rust_sysroot, *, first_party_packages=FIRST_PARTY, notice_override=None):
    count, total = 0, 0

    def notice(source, relative):
        nonlocal count, total
        if source.is_symlink() or not source.is_file():
            raise RuntimeError("A notice must be an ordinary file")
        size = source.stat().st_size
        count, total = count + 1, total + size
        if size > 8_388_608 or count > 4096 or total > 67_108_864:
            raise RuntimeError("Notice size bound exceeded")
        target = stage / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)
        return relative.as_posix()

    rows, first_party, missing_notices = [], [], []
    for item in crates:
        if item["name"] in first_party_packages and not item["source"]:
            first_party.append(f"{item['name']} {item['version']}")
            continue
        if not (item["source"] or "").startswith("registry+"):
            raise RuntimeError(f"Unreviewed dependency source: {item['name']}")
        root = Path(item["manifest_path"]).parent.resolve()
        files = {file for file in root.rglob("*") if file.is_file() and re.search(r"licen[sc]e|copying|copyright|notice", file.name, re.I)}
        if item.get("license_file"):
            files.add(root / item["license_file"])
        notices = []
        for file in sorted(files):
            relative = file.resolve().relative_to(root)
            notices.append(notice(file, Path("licenses") / f"{item['name']}-{item['version']}" / relative))
        if not notices:
            upstream = shared_upstream_license(item, crates)
            if upstream is None and notice_override is not None:
                upstream = notice_override(item)
            if upstream is None:
                missing_notices.append(f"{item['name']} {item['version']}")
                continue
            basename = "NOTICE.txt" if item["name"] == "windows-permissions" else "LICENSE"
            notices.append(notice(upstream, Path("licenses") / f"{item['name']}-{item['version']}" / basename))
        rows.append(dict(name=item["name"], version=item["version"], license=item["license"], notices=notices))
    if missing_notices:
        raise RuntimeError(f"Missing notices: {', '.join(missing_notices)}")
    rust_notice = rust_sysroot / "share/doc/rust/COPYRIGHT-library.html"
    notice(rust_notice, Path("licenses/rust-standard-library/COPYRIGHT-library.html"))
    return dict(first_party=first_party, dependencies=rows), count
