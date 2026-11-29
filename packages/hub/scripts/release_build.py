"""Build and verify one Hub candidate on a native release runner."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile


PACKAGE = Path(__file__).resolve().parents[1]
ROOT = PACKAGE.parents[1]
TARGETS = (
    "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin", "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc",
)
FIRST_PARTY = {
    "canonic-agent-kit", "canonic-hub", "canonic-hub-proxy-protocol", "canonic-mcp-kit",
    "canonic-process-kit", "canonic-tui-kit",
}

sys.path.insert(0, str(ROOT / "packages/shield/scripts"))
from shield_notices import dependencies, stage_notices


def run(*command, **options):
    return subprocess.run(command, cwd=PACKAGE, check=True, **options)


def output(*command):
    return run(*command, capture_output=True, encoding="utf-8").stdout.strip()


def digest(path):
    checksum = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            checksum.update(chunk)
    return checksum.hexdigest()


def hub_notice(crate):
    if (crate["name"], crate["version"], crate["license"], crate["repository"]) != (
        "pratt", "0.4.0", "MIT", "https://github.com/segeljakt/pratt/",
    ):
        return None
    vcs = Path(crate["manifest_path"]).with_name(".cargo_vcs_info.json")
    if json.loads(vcs.read_text(encoding="utf-8"))["git"]["sha1"] == "4a00d5eaf44aabc0856ae4e1d05fcd8eab646a94":
        return PACKAGE / "third-party/pratt-0.4.0.LICENSE"
    return None


def archive_candidate(staged, binary_name, record, artifacts):
    work = staged.parent
    name = staged.name
    (staged / "BUILD.json").write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")

    extracted = work / "extracted"
    if binary_name.endswith(".exe"):
        archive = artifacts / f"{name}.zip"
        with zipfile.ZipFile(archive, "x", compression=zipfile.ZIP_DEFLATED) as stream:
            for entry in sorted(staged.rglob("*")):
                if entry.is_file():
                    stream.write(entry, entry.relative_to(work))
        with zipfile.ZipFile(archive) as stream:
            stream.extractall(extracted)
    else:
        archive = artifacts / f"{name}.tar.gz"

        def public_entry(entry):
            entry.uid = entry.gid = 0
            entry.uname = entry.gname = ""
            return entry

        with tarfile.open(archive, "x:gz") as stream:
            stream.add(staged, arcname=name, filter=public_entry)
        extracted.mkdir()
        run("tar", "-xzf", str(archive), "-C", str(extracted))

    executable = extracted / name / binary_name
    if digest(executable) != record["binary_sha256"]:
        raise RuntimeError("Packaged Hub executable differs from the build")
    sha256 = digest(archive)
    (artifacts / f"{archive.name}.sha256").write_text(
        f"{sha256}  {archive.name}\n", encoding="ascii", newline="\n")
    candidate = {key: record[key] for key in ("version", "target")}
    candidate.update(commit=record["source_revision"], archive=archive.name, sha256=sha256)
    (artifacts / "candidate.json").write_text(json.dumps(candidate, indent=2) + "\n", encoding="utf-8")
    return executable


def build_candidate(version, target, artifacts):
    commit = os.environ.get("GITHUB_SHA", "")
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ValueError("Expected the full GitHub Actions commit SHA")
    metadata = json.loads(output("cargo", "metadata", "--locked", "--format-version", "1",
                                 "--filter-platform", target))
    package = next(package for package in metadata["packages"] if package["name"] == "canonic-hub")
    if package["version"] != version:
        raise ValueError(f"Expected the Hub version from Cargo.toml ({package['version']})")
    if f"host: {target}" not in output("rustc", "-vV").splitlines():
        raise RuntimeError(f"Select the native Rust toolchain for {target}")

    artifacts = artifacts.resolve()
    if artifacts.exists():
        raise ValueError(f"Release output already exists: {artifacts}")
    artifacts.parent.mkdir(parents=True, exist_ok=True)
    windows = target.endswith("-msvc")
    with tempfile.TemporaryDirectory(prefix="hub-release-", dir=artifacts.parent) as directory:
        work = Path(directory)
        cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).resolve()
        target_dir = work / "target"
        mappings = [(Path.home(), "/publisher"), (ROOT, "/canonic"),
                    (cargo_home, "/cargo"), (target_dir, "/build")]
        flags = [f"--remap-path-prefix={path}={neutral}" for path, neutral in mappings]
        if windows:
            flags.append("-Ctarget-feature=+crt-static")
        environment = dict(os.environ, CARGO_ENCODED_RUSTFLAGS="\x1f".join(flags))
        run("cargo", "build", "--release", "--locked", "--bin", "hub", "--target", target,
            "--target-dir", str(target_dir), env=environment)
        binary = target_dir / target / "release" / ("hub.exe" if windows else "hub")
        staged = work / f"hub-{version}-{target}"
        staged.mkdir()
        shutil.copy2(binary, staged / binary.name)
        shutil.copyfile(PACKAGE / "LICENSE", staged / "LICENSE")
        notices, _ = stage_notices(staged, dependencies(metadata), Path(output("rustc", "--print", "sysroot")),
                                   first_party_packages=FIRST_PARTY, notice_override=hub_notice)
        record = dict(product="hub", version=version, target=target, source_revision=commit,
                      binary_sha256=digest(binary), cargo_lock_sha256=digest(PACKAGE / "Cargo.lock"), **notices)
        if "CANONIC_LINUX_BUILDER_IMAGE" in os.environ:
            record["builder_image"] = os.environ["CANONIC_LINUX_BUILDER_IMAGE"]
        pending = work / "artifacts"
        pending.mkdir()
        executable = archive_candidate(staged, binary.name, record, pending)
        result = subprocess.run([str(executable), "--version"], cwd=work, check=True,
                                capture_output=True, encoding="utf-8", timeout=30)
        if result.stdout.strip() != f"hub {version}":
            raise RuntimeError("The extracted Hub executable has an unexpected version")
        pending.rename(artifacts)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version")
    parser.add_argument("target", choices=TARGETS)
    parser.add_argument("--output", required=True, type=Path)
    arguments = parser.parse_args()
    build_candidate(arguments.version, arguments.target, arguments.output)
