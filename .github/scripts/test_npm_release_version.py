from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
import unittest
from unittest.mock import patch
from urllib.error import HTTPError

from npm_release_version import NAME, REGISTRY, main, registry_versions


class NpmReleaseVersionTests(unittest.TestCase):
    def run_selector(self, versions, **overrides):
        manifest = {
            "name": NAME,
            "version": "0.1.1",
            "publishConfig": {"access": "public", "registry": REGISTRY},
        } | overrides
        output = StringIO()
        with (
            patch("npm_release_version.Path.read_text", return_value=json.dumps(manifest)),
            patch("npm_release_version.subprocess.check_output", return_value='{"version": "0.1.0"}'),
            patch("npm_release_version.registry_versions", return_value=versions) as lookup,
            redirect_stdout(output),
            redirect_stderr(StringIO()),
        ):
            main("previous-commit")
        return output.getvalue(), lookup.call_count

    def test_automatic_release_requires_a_bootstrapped_package_and_a_new_version(self):
        for versions, expected in (
            (set(), ""),
            ({"0.1.0", "0.1.1"}, ""),
            ({"0.1.0"}, "0.1.1\n"),
        ):
            with self.subTest(versions=versions):
                self.assertEqual(self.run_selector(versions), (expected, 1))

    def test_private_wrong_registry_and_non_stable_pushes_skip_the_lookup(self):
        for overrides in (
            {"private": True},
            {"publishConfig": {"access": "restricted", "registry": REGISTRY}},
            {"publishConfig": {"access": "public", "registry": "https://example.com/"}},
            {"version": "0.1.0"},
            {"version": "0.1.1-rc.1"},
        ):
            with self.subTest(overrides=overrides):
                self.assertEqual(self.run_selector({"0.1.0"}, **overrides), ("", 0))

    def test_a_missing_package_is_different_from_a_registry_failure(self):
        with patch("npm_release_version.urlopen", side_effect=HTTPError(REGISTRY, 404, "", {}, None)):
            self.assertEqual(registry_versions(), set())
        with patch("npm_release_version.urlopen", side_effect=HTTPError(REGISTRY, 503, "", {}, None)):
            with self.assertRaises(HTTPError):
                registry_versions()
