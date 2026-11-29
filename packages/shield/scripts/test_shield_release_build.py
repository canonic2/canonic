import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import release_build as build


class ShieldReleaseBuildTests(unittest.TestCase):
    def test_candidate_records_the_commit_and_digest_of_the_native_archive(self):
        def package(target, architecture, version, commit, work, archive):
            self.assertEqual((target, architecture), ("aarch64-apple-darwin", "arm64"))
            self.assertEqual(version, "1.2.3")
            self.assertEqual(commit, "a" * 40)
            archive.write_bytes(b"checked build")

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            manifest = 'name = "canonic-shield"\nversion = "1.2.3"\n'
            (root / "Cargo.toml").write_text("[package]\n" + manifest)
            (root / "Cargo.lock").write_text("[[package]]\n" + manifest)
            (root / "CHANGELOG.md").write_text("## 1.2.3\n- Full release notes\n")
            out = root / "out"
            with patch.object(build, "PACKAGE", root), patch.object(build, "output", return_value="a" * 40), \
                    patch.object(build.platform, "system", return_value="Darwin"), \
                    patch.object(build.platform, "machine", return_value="arm64"), \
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
