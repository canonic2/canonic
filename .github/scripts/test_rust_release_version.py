from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import unittest
from unittest.mock import patch

from rust_release_version import main, stable_bump


class StableBumpTests(unittest.TestCase):
    def test_public_stable_bump_can_trigger_a_release(self):
        self.assertEqual(
            stable_bump({"version": "0.9.0"}, {"version": "0.10.0", "publish": ["crates-io"]}),
            "0.10.0",
        )

    def test_promoting_a_prerelease_can_trigger_a_release(self):
        self.assertEqual(
            stable_bump({"version": "0.9.0-rc.1"}, {"version": "0.9.0", "publish": ["crates-io"]}),
            "0.9.0",
        )

    def test_only_forward_stable_versions_with_explicit_publication_are_selected(self):
        for version, publish in (
            ("0.8.0", ["crates-io"]),
            ("0.9.0", ["crates-io"]),
            ("0.9.1-rc.1", ["crates-io"]),
            ("0.9.1", False),
        ):
            with self.subTest(version=version, publish=publish):
                self.assertIsNone(
                    stable_bump({"version": "0.9.0"}, {"version": version, "publish": publish})
                )

    def test_automatic_release_requires_a_bootstrapped_crate_and_a_new_version(self):
        previous = '[package]\nversion = "0.9.0"'
        current = (
            '[package]\nname = "canonic-process-kit"\n'
            'version = "0.9.1"\npublish = ["crates-io"]'
        )
        for versions, expected in (
            (set(), ""),
            ({"0.9.0", "0.9.1"}, ""),
            ({"0.9.0"}, "0.9.1\n"),
        ):
            with self.subTest(versions=versions):
                output = StringIO()
                with (
                    patch("rust_release_version.subprocess.check_output", return_value=previous),
                    patch("rust_release_version.Path.read_text", return_value=current),
                    patch("rust_release_version.registry_versions", return_value=versions),
                    redirect_stdout(output),
                    redirect_stderr(StringIO()),
                ):
                    main("process-kit", "previous-commit")
                self.assertEqual(output.getvalue(), expected)


if __name__ == "__main__":
    unittest.main()
