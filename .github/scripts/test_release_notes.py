from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from release_notes import changelog_entry, main

CHANGELOG = """# Changelog

## 0.10.0

- Workers hand over live connections.

### Fixes

- Endpoints close on drop.

## 0.9.0

- Owned process trees.
"""


class ChangelogEntryTests(unittest.TestCase):
    def test_returns_the_whole_entry_including_subsections(self):
        self.assertEqual(
            changelog_entry(CHANGELOG, "0.10.0"),
            "- Workers hand over live connections.\n\n### Fixes\n\n- Endpoints close on drop.",
        )

    def test_the_last_entry_runs_to_the_end_of_the_file(self):
        self.assertEqual(changelog_entry(CHANGELOG, "0.9.0"), "- Owned process trees.")

    def test_missing_prefix_matching_and_empty_entries_are_refused(self):
        for text, version in (
            (CHANGELOG, "0.11.0"),
            (CHANGELOG, "0.1"),
            ("# Changelog\n\n## 0.2.0\n\n## 0.1.0\n\n- First.\n", "0.2.0"),
        ):
            with self.subTest(version=version):
                self.assertIsNone(changelog_entry(text, version))

    def test_headings_inside_fenced_code_are_ignored(self):
        entry = "- Configure it:\n\n```md\n## 0.9.0\n```"
        text = f"# Changelog\n\n## 0.10.0\n\n{entry}\n\n## 0.8.0\n\n- Older.\n"
        self.assertEqual(changelog_entry(text, "0.10.0"), entry)
        self.assertIsNone(changelog_entry(text, "0.9.0"))


class MainTests(unittest.TestCase):
    def run_main(self, changelog, version):
        out, err = StringIO(), StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            status = main(changelog, version)
        return status, out.getvalue(), err.getvalue()

    def test_prints_the_entry_for_a_prepared_version(self):
        with TemporaryDirectory() as folder:
            path = Path(folder, "CHANGELOG.md")
            path.write_text(CHANGELOG, encoding="utf-8")
            status, out, _ = self.run_main(path, "0.9.0")
        self.assertEqual((status, out), (0, "- Owned process trees.\n"))

    def test_a_missing_changelog_or_entry_names_the_fix(self):
        with TemporaryDirectory() as folder:
            path = Path(folder, "CHANGELOG.md")
            status, out, err = self.run_main(path, "0.1.0")
            self.assertEqual((status, out), (1, ""))
            self.assertIn("Add a '## 0.1.0' entry", err)
            path.write_text(CHANGELOG, encoding="utf-8")
            status, _, err = self.run_main(path, "0.11.0")
        self.assertEqual(status, 1)
        self.assertIn("Add a '## 0.11.0' entry", err)


if __name__ == "__main__":
    unittest.main()
