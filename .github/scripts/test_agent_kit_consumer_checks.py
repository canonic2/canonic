import unittest

from agent_kit_consumer_checks import MANIFEST, packaging_only


class AgentKitConsumerChecksTests(unittest.TestCase):
    before = '[package]\nversion = "0.7.0"\npublish = false\n'
    packaged = (
        '[package]\nversion = "0.7.0"\npublish = ["crates-io"]\n'
        'repository = "https://example.com"\ninclude = ["src"]\n'
    )
    consumer_workflow = ".github/workflows/ci-hub.yml"

    def test_packaging_metadata_and_release_workflow_changes(self):
        self.assertTrue(
            packaging_only(
                {MANIFEST, self.consumer_workflow, ".github/workflows/cd-agent-kit.yml"},
                self.before,
                self.packaged,
            )
        )

    def test_workspace_preserves_member_and_dependency_changes(self):
        before = '[workspace]\nmembers = ["crates/agent-kit"]\n[workspace.package]\nversion = "0.13.0"\n'
        after = before + 'publish = ["crates-io"]\n'
        self.assertTrue(packaging_only({MANIFEST}, before, after))
        self.assertFalse(packaging_only({MANIFEST}, self.before, after))
        self.assertFalse(packaging_only({MANIFEST}, before, after.replace("agent-kit", "core")))
        self.assertFalse(
            packaging_only({MANIFEST}, before, after + '[workspace.dependencies]\nserde = "1"\n')
        )

    def test_agent_kit_lockfile_and_changelog_do_not_affect_consumers(self):
        self.assertTrue(
            packaging_only(
                {"packages/agent-kit/Cargo.lock", "packages/agent-kit/CHANGELOG.md"},
                None,
                None,
            )
        )

    def test_version_and_dependency_changes_run_consumer_checks(self):
        for manifest in (
            self.packaged.replace("0.7.0", "0.8.0"),
            self.packaged + '[dependencies]\nserde = "1"\n',
            None,
        ):
            with self.subTest(manifest=manifest):
                self.assertFalse(packaging_only({MANIFEST}, self.before, manifest))

    def test_mixed_changes_run_consumer_checks(self):
        for path in (
            "packages/agent-kit/crates/agent-kit/src/lib.rs",
            "packages/agent-kit/crates/agent-kit-core/Cargo.toml",
            "packages/tui-kit/Cargo.toml",
            "packages/hub/Cargo.lock",
            "packages/testrun/crates/testrun/src/lib.rs",
            ".github/workflows/ci-rust.yml",
        ):
            with self.subTest(path=path):
                self.assertFalse(
                    packaging_only({MANIFEST, path}, self.before, self.packaged)
                )

    def test_workflow_only_changes_run_consumer_checks(self):
        self.assertFalse(packaging_only({self.consumer_workflow}, None, None))
