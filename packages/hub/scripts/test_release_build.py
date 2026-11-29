import json
import os
from pathlib import Path
import tempfile
import unittest

from release_build import PACKAGE, archive_candidate, digest, hub_notice


class ReleaseArchiveTests(unittest.TestCase):
    def assert_archive(self, filename, target, suffix):
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            staged = work / f"hub-0.65.0-{target}"
            staged.mkdir()
            binary = staged / filename
            binary.write_bytes(b"fixture executable")
            binary.chmod(0o755)
            (staged / "LICENSE").write_bytes((PACKAGE / "LICENSE").read_bytes())
            notices = staged / "licenses/example/LICENSE"
            notices.parent.mkdir(parents=True)
            notices.write_text("An example dependency notice", encoding="utf-8")
            artifacts = work / "artifacts"
            artifacts.mkdir()
            record = {"version": "0.65.0", "target": target, "binary_sha256": digest(binary),
                      "source_revision": "b" * 40}

            executable = archive_candidate(staged, filename, record, artifacts)

            self.assertEqual(executable.read_bytes(), binary.read_bytes())
            self.assertEqual(json.loads(executable.with_name("BUILD.json").read_text()), record)
            self.assertEqual(executable.with_name("LICENSE").read_bytes(), (PACKAGE / "LICENSE").read_bytes())
            self.assertEqual((executable.parent / "licenses/example/LICENSE").read_bytes(), notices.read_bytes())
            archive = artifacts / f"hub-0.65.0-{target}{suffix}"
            self.assertEqual(archive.with_name(f"{archive.name}.sha256").read_text(),
                             f"{digest(archive)}  {archive.name}\n")
            self.assertEqual(json.loads((artifacts / "candidate.json").read_text()), {
                "version": record["version"], "target": target, "commit": record["source_revision"],
                "archive": archive.name, "sha256": digest(archive),
            })
            if suffix == ".tar.gz":
                self.assertTrue(os.access(executable, os.X_OK))

    @unittest.skipIf(os.name == "nt", "checks Unix executable permissions")
    def test_tar_keeps_executable_permissions(self):
        self.assert_archive("hub", "x86_64-apple-darwin", ".tar.gz")

    def test_zip_contains_windows_executable_and_metadata(self):
        self.assert_archive("hub.exe", "aarch64-pc-windows-msvc", ".zip")

    def test_notice_matches_the_published_pratt_source(self):
        crate = {"name": "pratt", "version": "0.4.0", "license": "MIT",
                 "repository": "https://github.com/segeljakt/pratt/"}
        with tempfile.TemporaryDirectory() as directory:
            crate["manifest_path"] = str(Path(directory) / "Cargo.toml")
            vcs = Path(directory) / ".cargo_vcs_info.json"
            vcs.write_text('{"git":{"sha1":"4a00d5eaf44aabc0856ae4e1d05fcd8eab646a94"}}')
            self.assertTrue(hub_notice(crate).is_file())
            vcs.write_text('{"git":{"sha1":"another-revision"}}')
            self.assertIsNone(hub_notice(crate))
