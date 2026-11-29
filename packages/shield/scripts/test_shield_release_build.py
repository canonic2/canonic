import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import release_build as build


class ShieldReleaseBuildTests(unittest.TestCase):
    def test_native_archives_keep_shield_and_its_notices_in_the_portable_layout(self):
        for target, binary_name in (("x86_64-apple-darwin", "shield"), ("aarch64-pc-windows-msvc", "shield.exe")):
            with self.subTest(target=target), tempfile.TemporaryDirectory() as directory:
                work = Path(directory)
                archive = work / build.archive_name("shield", "1.2.3", target)
                binary = work / "target" / target / "release" / binary_name
                binary.parent.mkdir(parents=True)
                binary.write_bytes(b"test binary")
                binary.chmod(0o755)
                (work / "LICENSE").write_text("Shield license")
                copyright_file = work / "share/doc/rust/COPYRIGHT-library.html"
                copyright_file.parent.mkdir(parents=True)
                copyright_file.write_text("Rust notices")
                graph = {"packages": [{"id": "root", "name": "canonic-shield", "version": "1.2.3", "source": None}],
                         "resolve": {"root": "root", "nodes": [{"id": "root", "deps": []}]}}
                reports = {"lipo": "x86_64", "cargo": json.dumps(graph)}

                def tool_output(program, option, *_):
                    if program == "rustc":
                        return str(work) if option == "--print" else "rustc test version"
                    return reports[program]

                with patch.object(build, "PACKAGE", work), patch.object(build, "run"), \
                        patch.object(build, "output", side_effect=tool_output), patch.object(build, "smoke") as smoke:
                    architecture = "x64" if target.startswith("x86_64") else "arm64"
                    build.native_package(target, architecture, "1.2.3", "a" * 40, work, archive)
                executable, version, project = smoke.call_args.args
                self.assertEqual((version, project), ("1.2.3", work / "project"))
                self.assertEqual(executable.read_bytes(), b"test binary")
                manifest = json.loads((executable.parent / "BUILD.json").read_text())
                self.assertEqual(manifest["binary_sha256"], build.digest(executable))
                self.assertTrue((executable.parent / "licenses/rust-standard-library/COPYRIGHT-library.html").is_file())
                self.assertEqual(archive.with_name(archive.name + ".sha256").read_text().strip(),
                                 f"{build.digest(archive)}  {archive.name}")

    def test_candidate_records_the_commit_and_digest_of_the_native_archive(self):
        def package(target, architecture, version, commit, work, archive):
            self.assertEqual((target, architecture), ("aarch64-apple-darwin", "arm64"))
            self.assertEqual(version, "1.2.3")
            self.assertEqual(commit, "a" * 40)
            archive.write_bytes(b"checked build")
            return build.digest(archive)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            manifest = 'name = "canonic-shield"\nversion = "1.2.3"\n'
            (root / "Cargo.toml").write_text("[package]\n" + manifest)
            (root / "Cargo.lock").write_text("[[package]]\n" + manifest)
            (root / "CHANGELOG.md").write_text("## 1.2.3\n- Full release notes\n")
            out = root / "out"
            with patch.object(build, "PACKAGE", root), patch.object(
                build, "output", side_effect=lambda *args: "a" * 40 if args[0] == "git" else "host: aarch64-apple-darwin",
            ), \
                    patch.object(build.platform, "system", return_value="Darwin"), \
                    patch.object(build, "native_package", side_effect=package):
                build.ci_build("1.2.3", "aarch64-apple-darwin", out)
                with self.assertRaisesRegex(RuntimeError, "native runner"):
                    build.ci_build("1.2.3", "x86_64-apple-darwin", root / "wrong-arch")
            record = json.loads((out / "candidate.json").read_text())
            self.assertEqual(record["archive"], "shield-1.2.3-aarch64-apple-darwin.tar.gz")
            self.assertEqual(record["commit"], "a" * 40)
            self.assertEqual(record["sha256"], build.digest(out / record["archive"]))

    def test_smoke_requires_a_successful_mcp_initialize_from_the_extracted_binary(self):
        binary, project = Path("extracted/shield"), Path("empty-project")
        initialized = '{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"shield"}}}\n'
        refused = '{"jsonrpc":"2.0","id":1,"error":{"code":-32600}}\n'
        for response, expected_error in ((initialized, False), (refused, True)):
            with self.subTest(expected_error=expected_error), patch.object(
                build.subprocess, "run",
                side_effect=[SimpleNamespace(stdout="shield 1.2.3\n"), SimpleNamespace(stdout=response)],
            ) as execute:
                if expected_error:
                    with self.assertRaisesRegex(RuntimeError, "did not initialize"):
                        build.smoke(binary, "1.2.3", project)
                else:
                    build.smoke(binary, "1.2.3", project)
                args, kwargs = execute.call_args
                self.assertEqual(args[0], [str(binary), "mcp", "serve", "--skills-only"])
                self.assertEqual(kwargs["cwd"], project)
                self.assertEqual(json.loads(kwargs["input"])["method"], "initialize")
