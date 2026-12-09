import hashlib
import io
import json
import stat
import unittest
from copy import deepcopy
from http.client import IncompleteRead
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.error import HTTPError
from unittest.mock import Mock, patch
from zipfile import ZipFile, ZipInfo

from import_testrun_candidates import Actions, Rejected, TARGETS, import_candidates, main, select_artifacts


ENV = {
    "CANDIDATE_REPOSITORY": "example-org/example-build",
    "CANDIDATE_REPOSITORY_ID": "42",
    "CANDIDATE_WORKFLOW_ID": "12",
    "CANDIDATE_WORKFLOW_PATH": ".github/workflows/example-build.yml",
    "CANDIDATE_WORKFLOW_SHA": "a" * 40,
    "CANDIDATE_LABEL_PREFIX": "example-label",
    "CANDIDATE_ASSIGNMENTS": json.dumps({
        platform: {"repository_id": 42, "run_id": 101, "attempt": 2, "job_id": index + 10, "runner_id": index}
        for index, platform in enumerate(TARGETS, 1)
    }),
}
INPUTS = {"version": "1.2.3", "candidate_run_id": "101", "candidate_run_attempt": "2"}
ATTEMPT = "/runs/101/attempts/2"
JOBS = ATTEMPT + "/jobs?per_page=2"


class Fixture:
    def __init__(self):
        repo = {"id": 42, "full_name": ENV["CANDIDATE_REPOSITORY"], "private": True}
        sha = ENV["CANDIDATE_WORKFLOW_SHA"]
        self.run = {
            "id": 101, "run_attempt": 2, "workflow_id": 12, "path": ENV["CANDIDATE_WORKFLOW_PATH"],
            "head_sha": sha, "head_branch": "main", "event": "workflow_dispatch",
            "repository": repo, "head_repository": dict(repo), "status": "completed", "conclusion": "success",
        }
        self.jobs = []
        self.pages = {}
        self.artifacts = {}
        self.downloads = []
        self.files = {}
        for index, (platform, target) in enumerate(TARGETS.items(), 1):
            self.jobs.append({
                "id": index + 10, "name": target, "run_id": 101, "head_sha": sha,
                "status": "completed", "conclusion": "success",
                "runner_id": index, "runner_name": f"example-runner-{platform}-" + "a" * 24,
                "labels": ["self-hosted", f"example-label-{platform}-101-2"],
                "started_at": "2026-01-01T00:00:00Z", "completed_at": "2026-01-01T00:01:00Z",
            })
            name = f"testrun-candidate-{target}-2"
            artifact = {
                "id": index, "name": name, "size_in_bytes": 32, "digest": "sha256:" + "c" * 64,
                "expired": False, "created_at": "2026-01-01T00:00:10Z",
                "workflow_run": {"id": 101, "head_sha": sha, "head_branch": "main",
                                 "repository_id": 42, "head_repository_id": 42},
            }
            self.pages[f"/runs/101/artifacts?name={name}&per_page=2"] = {
                "total_count": 1, "artifacts": [artifact],
            }
            self.artifacts[target] = artifact
            archive = f"testrun-1.2.3-{target}" + (".tar.gz" if platform == "linux" else ".zip")
            self.files[index] = [archive, archive + ".sha256", "candidate.json"]
            if platform == "linux":
                self.files[index].append(archive + ".linux.json")

    def metadata(self, path):
        if path == ATTEMPT:
            return self.run
        if path == JOBS:
            return {"total_count": len(self.jobs), "jobs": self.jobs}
        return self.pages[path]

    def download(self, artifact, archive):
        index = artifact["id"]
        self.downloads.append(index)
        with ZipFile(archive, "x") as package:
            for name in self.files[index]:
                package.writestr(name, b"fixture")


class CandidateTests(unittest.TestCase):
    def test_imports_only_the_two_exact_artifacts_with_normal_target_folders(self):
        fixture = Fixture()
        with TemporaryDirectory() as directory:
            output = Path(directory) / "release-output"
            output.mkdir()
            (output / "testrun-aarch64-apple-darwin").mkdir()
            import_candidates(fixture, ENV, INPUTS, output)
            self.assertEqual(fixture.downloads, [1, 2])
            for index, target in enumerate(TARGETS.values(), 1):
                self.assertEqual({file.name for file in (output / f"testrun-{target}").iterdir()},
                                 set(fixture.files[index]))
            self.assertTrue((output / "testrun-aarch64-apple-darwin").is_dir())

    def test_rejects_wrong_run_identity_and_unsuccessful_attempts(self):
        for field, value in {
            "id": 102, "run_attempt": 3, "workflow_id": 13, "path": ".github/workflows/other.yml",
            "head_sha": "b" * 40, "head_branch": "feature", "event": "push",
            "head_repository": {"id": 43}, "conclusion": "failure", "status": "in_progress",
        }.items():
            with self.subTest(field=field):
                fixture = Fixture()
                fixture.run[field] = value
                with self.assertRaisesRegex(Rejected, "approved source"):
                    select_artifacts(fixture, ENV, INPUTS)
                self.assertFalse(fixture.downloads)

    def test_rejects_skipped_jobs_and_wrong_runner_assignments(self):
        for field, value in {
            "runner_id": 0, "conclusion": "skipped",
            "labels": ["self-hosted", "example-label-linux-101-1"], "status": "queued",
        }.items():
            with self.subTest(field=field):
                fixture = Fixture()
                fixture.jobs[0][field] = value
                with self.assertRaisesRegex(Rejected, "approved runner"):
                    select_artifacts(fixture, ENV, INPUTS)
        fixture = Fixture()
        fixture.jobs[1]["runner_id"] = fixture.jobs[0]["runner_id"]
        with self.assertRaisesRegex(Rejected, "approved runner"):
            select_artifacts(fixture, ENV, INPUTS)
        fixture.jobs.append({"name": "unexpected hosted job"})
        with self.assertRaisesRegex(Rejected, "exactly two candidate jobs"):
            select_artifacts(fixture, ENV, INPUTS)

    def test_rejects_duplicate_expired_and_mismatched_artifacts(self):
        target = TARGETS["linux"]
        for updates in (
            {"expired": True}, {"name": f"testrun-candidate-{target}-1"},
            {"created_at": "2026-01-01T00:03:00Z"},
            {"workflow_run": {"id": 999, "head_sha": ENV["CANDIDATE_WORKFLOW_SHA"]}},
            {"digest": None},
        ):
            with self.subTest(updates=updates):
                fixture = Fixture()
                fixture.artifacts[target].update(updates)
                with self.assertRaisesRegex(Rejected, "reviewed candidate job"):
                    select_artifacts(fixture, ENV, INPUTS)
        fixture = Fixture()
        page = fixture.pages[f"/runs/101/artifacts?name=testrun-candidate-{target}-2&per_page=2"]
        page["artifacts"].append(deepcopy(page["artifacts"][0]))
        page["total_count"] = 2
        with self.assertRaisesRegex(Rejected, "exactly one artifact"):
            select_artifacts(fixture, ENV, INPUTS)

    def test_requires_controller_registration_for_the_exact_run_attempt_job_and_runner(self):
        for updates in (None, {"repository_id": 43}, {"run_id": 100}, {"attempt": 1},
                        {"job_id": 99}, {"runner_id": 99}):
            with self.subTest(updates=updates):
                assignments = json.loads(ENV["CANDIDATE_ASSIGNMENTS"])
                if updates is None:
                    del assignments["linux"]
                else:
                    assignments["linux"].update(updates)
                fixture = Fixture()
                env = {**ENV, "CANDIDATE_ASSIGNMENTS": json.dumps(assignments)}
                with self.assertRaisesRegex(Rejected, "controller registration"):
                    select_artifacts(fixture, env, INPUTS)
                self.assertFalse(fixture.downloads)

    def test_rejects_unsafe_zip_members_without_importing_either_target(self):
        link = ZipInfo("candidate.json")
        link.create_system = 3
        link.external_attr = (stat.S_IFLNK | 0o777) << 16
        for name in ("../candidate.json", link):
            with self.subTest(name=name), TemporaryDirectory() as directory:
                fixture = Fixture()
                fixture.files[2][-1] = name
                output = Path(directory) / "release-output"
                output.mkdir()
                with self.assertRaisesRegex(Rejected, "artifact file"):
                    import_candidates(fixture, ENV, INPUTS, output)
                self.assertEqual(list(output.iterdir()), [])

    def test_download_checks_digest_and_keeps_authorization_on_the_api(self):
        data = b"test artifact"
        location = "https://example.com/temporary-download"

        def redirect():
            return HTTPError("https://api.github.com", 302, "Found", {"Location": location}, None)

        with TemporaryDirectory() as directory:
            output = Path(directory) / "candidate.zip"
            actions = Actions("example-org/example-build", "fixture-token")
            actions.open = Mock(side_effect=[redirect(), io.BytesIO(data)])
            artifact = {"id": 4, "size_in_bytes": len(data), "digest": "sha256:" + hashlib.sha256(data).hexdigest()}
            actions.download(artifact, output)
            api_request, storage_request = actions.open.call_args_list
            self.assertEqual(api_request.args[0].get_header("Authorization"), "Bearer fixture-token")
            self.assertEqual(storage_request.args, (location,))
            self.assertEqual(output.read_bytes(), data)

            actions.open = Mock(side_effect=[redirect(), io.BytesIO(b"X" * len(data))])
            with self.assertRaisesRegex(Rejected, "recorded size and digest"):
                actions.download(artifact, output.with_name("mismatch.zip"))

    def test_transport_failure_reports_a_sanitized_error(self):
        with TemporaryDirectory() as directory:
            event = Path(directory) / "event.json"
            event.write_text(json.dumps({"inputs": INPUTS}))
            env = {**ENV, "CANDIDATE_ACTIONS_TOKEN": "fixture_token", "GITHUB_EVENT_PATH": str(event)}
            with patch.dict("os.environ", env), patch(
                "import_testrun_candidates.import_candidates", side_effect=IncompleteRead(b"incomplete", 1)
            ):
                with self.assertRaisesRegex(SystemExit, "^Candidate import failed\\. "):
                    main()


if __name__ == "__main__":
    unittest.main()
