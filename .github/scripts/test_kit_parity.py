"""Check the public Rust kit contracts without building or executing package code."""

from pathlib import Path
import re
import tomllib
import unittest

from triage import load_config, product_for_title


ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"
KITS = sorted(path for path in (ROOT / "packages").glob("*-kit") if path.is_dir())


def toml(path):
    return tomllib.loads(path.read_text(encoding="utf-8"))


def workflow(name):
    return (WORKFLOWS / f"{name}.yml").read_text(encoding="utf-8")


def member_manifests(kit):
    root = toml(kit / "Cargo.toml")
    if "workspace" not in root:
        return [root]
    return [toml(kit / member / "Cargo.toml") for member in root["workspace"]["members"]]


def release_crates(kit):
    # Inspect only the literal brace lists in the kit's case arm. Never run
    # shell from the proposed release workflow during pull request checks.
    release = workflow("package-release")
    cases = release.split('case "$PACKAGE" in', 1)[1].split("esac", 1)[0]
    arm = re.search(rf"(?m)^ +{re.escape(kit)}\)([^;]+);;", cases)
    yield f"canonic-{kit}"
    if arm is None:
        return
    for line in arm[1].strip().splitlines():
        match = re.fullmatch(r"crates\+=\(([\w-]+)\{([\w,-]+)\}\)", line.strip())
        if not match:
            raise ValueError(f"Unrecognized release list for {kit}: {line}")
        prefix, suffixes = match.groups()
        for suffix in suffixes.split(","):
            yield prefix + suffix


class KitParity(unittest.TestCase):
    def test_tools_and_checks(self):
        self.assertTrue(KITS)
        versions = set()
        for kit in KITS:
            with self.subTest(kit=kit.name):
                toolchain = toml(kit / "rust-toolchain.toml")["toolchain"]
                self.assertRegex(toolchain["channel"], r"^nightly-\d{4}-\d{2}-\d{2}$")
                self.assertLessEqual({"clippy", "rustfmt", "llvm-tools"}, set(toolchain["components"]))
                self.assertEqual(toml(kit / ".cargo/config.toml")["build"]["warnings"], "deny")
                self.assertTrue(toml(kit / "clippy.toml")["allow-unwrap-in-tests"])
                policies = toml(kit / "deny.toml")
                self.assertLessEqual({"advisories", "licenses", "sources", "bans"}, policies.keys())
                profile = toml(kit / ".config/nextest.toml")["profile"]["default"]
                self.assertIs(profile["fail-fast"], False)
                self.assertEqual(profile["slow-timeout"], {"period": "30s", "terminate-after": 4})
                manifest = toml(kit / "Cargo.toml")
                defaults = manifest.get("workspace", manifest)
                versions.add((toolchain["channel"], defaults["package"]["rust-version"]))
                self.assertEqual(defaults["package"]["edition"], "2024")
                lints = defaults["lints"]
                for lint in ("broken_intra_doc_links", "private_intra_doc_links"):
                    self.assertEqual(lints["rustdoc"][lint], "deny")
                self.assertIn(lints["clippy"]["mod_module_files"], ("warn", "deny"))
                if kit.name == "driver-kit":
                    self.assertEqual(lints["rust"]["unsafe_op_in_unsafe_fn"], "deny")
                    self.assertEqual(lints["clippy"]["all"]["level"], "warn")
                    self.assertEqual(lints["clippy"]["too_many_lines"], "warn")
                else:
                    self.assertEqual(lints["clippy"]["pedantic"]["level"], "warn")
                    self.assertEqual(lints["clippy"]["unwrap_used"], "warn")
                for file in ("README.md", "DEVELOPMENT.md", "CHANGELOG.md"):
                    self.assertTrue((kit / file).is_file(), file)
        self.assertEqual(len(versions), 1, versions)

    def test_issue_labels(self):
        prefixes = load_config()["title_prefixes"]
        for kit in KITS:
            with self.subTest(kit=kit.name):
                title = kit.name.replace("-", " ").title()
                self.assertEqual(product_for_title(f"[{title}] Bug", prefixes), "product: libs")

    def test_stacked_pull_requests(self):
        for path in WORKFLOWS.glob("*.yml"):
            source = path.read_text(encoding="utf-8")
            if "\n  pull_request:\n" in source:
                with self.subTest(workflow=path.name):
                    event = source.split("\n  pull_request:\n")[1].split("\n\n")[0]
                    self.assertNotRegex(event, r"(?m)^    branches(?:-ignore)?:")

    def test_locked_dependency_paths(self):
        owners = {
            member["package"]["name"]: f"packages/{kit.name}/**"
            for kit in KITS for member in member_manifests(kit)
        }
        consumers = [ROOT / "packages" / name for name in ("hub", "shield", "testrun")]
        for package in KITS + consumers:
            with self.subTest(package=package.name):
                ci = workflow(f"ci-{package.name}")
                self.assertIn("  pull_request:\n    paths:\n", ci)
                paths = ci.split("    paths:\n", 1)[1].split("\n  workflow_dispatch:", 1)[0]
                expected = {f"packages/{package.name}/**"}
                # Only entries without a registry or Git source come from this checkout.
                for entry in toml(package / "Cargo.lock")["package"]:
                    if "source" not in entry and entry["name"] in owners:
                        expected.add(owners[entry["name"]])
                if package in KITS:
                    for name in (f"ci-{package.name}", f"cd-{package.name}", "ci-rust",
                                 "ci-windows", "cd-preflight", "package-release"):
                        expected.add(f".github/workflows/{name}.yml")
                    expected.update({"LICENSE", ".github/scripts/*release_notes.py"})
                actual = set(re.findall(r"^      - '([^']+)'$", paths, re.MULTILINE))
                self.assertEqual(expected - actual, set(), "Missing pull request paths")

    def test_shared_workflows(self):
        dependabot = (ROOT / ".github/dependabot.yml").read_text(encoding="utf-8")
        cargo = dependabot.split("package-ecosystem: cargo")[1].split("schedule:")[0]
        audited = workflow("ci-rust-advisories").split("for package in ")[1].split("; do")[0].split()
        for directory in KITS:
            kit = directory.name
            with self.subTest(kit=kit):
                self.assertIn(f"      - /packages/{kit}\n", cargo)
                self.assertIn(kit, audited)
                ci = workflow(f"ci-{kit}")
                self.assertIn("\n  workflow_dispatch:\n", ci)
                for job in ("ci-rust", "ci-windows"):
                    self.assertIn(f"    name: Test\n    uses: ./.github/workflows/{job}.yml\n"
                                  f"    with:\n      package: {kit}\n", ci)
                windows = ci.split("uses: ./.github/workflows/ci-windows.yml")[1].split("\n\n")[0]
                self.assertIn("      library: true", windows)
                if kit == "driver-kit":
                    self.assertIn("      workspace: true", windows)
                    self.assertIn("      lint-workspace: true", windows)
                    for target in ("browser::profiles::windows", "terminal::tests", "package(canonic-driver-kit)"):
                        self.assertIn(target, windows)
                else:
                    self.assertIn("      tests: all()", windows)
                cd = workflow(f"cd-{kit}")
                self.assertIn("on:\n  workflow_dispatch:", cd)
                self.assertIn("    uses: ./.github/workflows/package-release.yml\n", cd)
                self.assertIn(f"      package: {kit}\n", cd)
                for field in ("version", "commit", "publish"):
                    self.assertIn(f"      {field}: ${{{{ inputs.{field} }}}}\n", cd)
                self.assertIn(f'{kit}) title="', workflow("package-release"))

    def test_release_members(self):
        for kit in KITS:
            with self.subTest(kit=kit.name):
                manifest = toml(kit / "Cargo.toml")
                defaults = manifest.get("workspace", manifest)
                self.assertEqual(defaults["package"]["publish"], ["crates-io"])
                crates = []
                for member in member_manifests(kit):
                    package = member["package"]
                    if "workspace" in manifest:
                        for key in ("version", "publish", "edition", "rust-version"):
                            self.assertEqual(package[key], {"workspace": True}, package["name"])
                    crates.append(package["name"])
                self.assertCountEqual(crates, release_crates(kit.name))
