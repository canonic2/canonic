"""Build and verify one Shield archive on a native release runner."""

import argparse
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile

from linux_release import digest, unpack
from release_metadata import TARGETS, archive_name, prepared_release
from shield_notices import dependencies, stage_notices


PACKAGE = Path(__file__).resolve().parents[1]
ROOT = PACKAGE.parents[1]
LINUX = PACKAGE / "scripts/linux_release.py"


def run(*arguments, **options):
    return subprocess.run(arguments, cwd=PACKAGE, check=True, **options)


def output(*arguments):
    return run(*arguments, capture_output=True, text=True, encoding="utf-8").stdout.strip()


def smoke(binary, version, project):
    def call(*arguments, input=None):
        return subprocess.run([str(binary), *arguments], cwd=project, check=True, input=input,
                              capture_output=True, encoding="utf-8", timeout=30).stdout

    if call("--version").strip() != f"shield {version}":
        raise RuntimeError("The extracted Shield executable has an unexpected version")
    request = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "release-smoke", "version": "1"},
    }}
    response = call("mcp", "serve", "--skills-only", input=json.dumps(request) + "\n")
    replies = [json.loads(line) for line in response.splitlines() if line.strip()]
    if not any(reply.get("id") == 1 and reply.get("result", {}).get("serverInfo", {}).get("name")
               for reply in replies):
        raise RuntimeError("The extracted Shield executable did not initialize its MCP server")


def native_package(target, architecture, version, commit, work, archive):
    windows = target.endswith("-msvc")
    name = "shield.exe" if windows else "shield"
    target_directory = work / "target"
    run("rustup", "target", "add", target, timeout=300)
    run("cargo", "fetch", "--locked", "--target", target, timeout=600)
    if windows:
        run("powershell.exe", "-NoProfile", "-NonInteractive", "-File", str(PACKAGE / "scripts/build-windows.ps1"),
            "-Architecture", architecture, env=dict(os.environ, CARGO_TARGET_DIR=str(target_directory)), timeout=7200)
    else:
        cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
        if not cargo_home.is_absolute():
            cargo_home = PACKAGE / cargo_home
        paths = [(Path.home(), "/publisher"), (ROOT, "/canonic"), (cargo_home.resolve(), "/cargo"),
                 (target_directory, "/build")]
        flags = "\x1f".join(f"--remap-path-prefix={path}={neutral}" for path, neutral in paths)
        run("cargo", "build", "--release", "--locked", "--bin", "shield", "--target", target,
            "--target-dir", str(target_directory), env=dict(os.environ, CARGO_ENCODED_RUSTFLAGS=flags), timeout=7200)
    binary = target_directory / target / "release" / name
    if not windows:
        if output("lipo", "-archs", str(binary)) != {"x64": "x86_64", "arm64": "arm64"}[architecture]:
            raise RuntimeError("The macOS executable does not match its release target")
        content = binary.read_bytes()
        if any(str(path).encode() in content for path, _ in paths):
            raise RuntimeError("The macOS executable contains an unremapped build path")

    stage = work / "stage"
    stage.mkdir()
    shutil.copy2(binary, stage / name)
    shutil.copyfile(PACKAGE / "LICENSE", stage / "LICENSE")
    graph = json.loads(output("cargo", "metadata", "--locked", "--offline", "--format-version", "1",
                              "--filter-platform", target))
    notices, _ = stage_notices(stage, dependencies(graph), Path(output("rustc", "--print", "sysroot")))
    manifest = dict(product="Shield", version=version, target=target, source_revision=commit,
                    compiler=output("rustc", "--version"), binary_sha256=digest(stage / name), **notices)
    (stage / "BUILD.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    (stage / "README.txt").write_text(
        "Extract the archive into a folder you own. Add the folder to PATH and run shield --version.\n"
        "Installation guide: https://canonic.sh/shield/docs/installation/\n"
        "Third-party license notices are in licenses/.\n", encoding="utf-8")

    extracted = work / "extracted"
    if windows:
        with zipfile.ZipFile(archive, "x", compression=zipfile.ZIP_DEFLATED) as stream:
            for path in sorted(stage.rglob("*")):
                if path.is_file():
                    stream.write(path, path.relative_to(stage))
    else:
        with tarfile.open(archive, "x:gz") as stream:
            def public_entry(info):
                info.uid = info.gid = 0
                info.uname = info.gname = ""
                return info

            stream.add(stage, arcname=archive.name.removesuffix(".tar.gz"), filter=public_entry)
    unpack(archive, extracted, zip_archive=windows)
    # The verifier unpacks ordinary files with restricted permissions.
    executable = extracted / name if windows else extracted / archive.name.removesuffix(".tar.gz") / name
    if not windows:
        executable.chmod(0o755)
    project = work / "project"
    project.mkdir()
    smoke(executable, version, project)
    archive.with_name(archive.name + ".sha256").write_text(f"{digest(archive)}  {archive.name}\n", encoding="ascii")


def ci_build(version, target, out):
    prepared_release(PACKAGE, "shield", version)
    commit = output("git", "rev-parse", "HEAD")
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise RuntimeError("Expected a checked-out Git commit")
    architecture = "arm64" if target.startswith("aarch64") else "x64"
    expected_system = "Linux" if target.endswith("-linux-gnu") else (
        "Darwin" if target.endswith("-darwin") else "Windows")
    actual_architecture = {"aarch64": "arm64", "arm64": "arm64", "amd64": "x64", "x86_64": "x64"}.get(
        platform.machine().lower())
    if (platform.system(), actual_architecture) != (expected_system, architecture):
        raise RuntimeError(f"Shield release target {target} requires a native runner")
    if out.exists():
        raise RuntimeError(f"Output already exists: {out}")
    out.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="shield-release-", dir=out.parent) as directory:
        work = Path(directory)
        artifacts = work / "artifacts"
        artifacts.mkdir()
        archive = artifacts / archive_name("shield", version, target)
        if expected_system == "Linux":
            for stage in ("builder", "verifier"):
                run(sys.executable, "-B", str(LINUX), "setup", stage, architecture)
            run(sys.executable, "-B", str(LINUX), "release", "shield", architecture,
                "--source", str(ROOT), "--output", str(artifacts), "--cache", str(Path.home() / ".cache/shield-release"))
        else:
            native_package(target, architecture, version, commit, work, archive)
        candidate = dict(version=version, target=target, commit=commit, archive=archive.name, sha256=digest(archive))
        (artifacts / "candidate.json").write_text(json.dumps(candidate, indent=2) + "\n", encoding="utf-8")
        artifacts.rename(out)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version")
    parser.add_argument("target", choices=TARGETS)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    ci_build(args.version, args.target, args.output.resolve())


if __name__ == "__main__":
    main()
