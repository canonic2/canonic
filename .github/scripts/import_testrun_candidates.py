"""Import the two reviewed Actions artifacts into the normal release layout."""

import hashlib
import json
import os
import re
import shutil
import stat
from datetime import datetime
from http.client import HTTPException
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.error import HTTPError
from urllib.parse import urlencode, urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener
from zipfile import BadZipFile, ZipFile


TARGETS = {
    "linux": "x86_64-unknown-linux-gnu",
    "windows": "x86_64-pc-windows-msvc",
}
MAX_METADATA = 1024 * 1024
MAX_ARCHIVE = 512 * 1024 * 1024


class Rejected(ValueError):
    pass


def require(condition, message):
    if not condition:
        raise Rejected(message)


def checked(value, pattern):
    require(isinstance(value, str) and re.fullmatch(pattern, value),
            "Invalid candidate settings or dispatch inputs.")
    return value


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


class Actions:
    def __init__(self, repository, token):
        self.base = f"https://api.github.com/repos/{repository}/actions"
        self.headers = {
            "Authorization": f"Bearer {token}",
            "Accept": "application/vnd.github+json",
            "X-GitHub-Api-Version": "2022-11-28",
        }
        self.open = build_opener(NoRedirect()).open

    def metadata(self, path):
        with self.open(Request(self.base + path, headers=self.headers), timeout=15) as response:
            data = response.read(MAX_METADATA + 1)
        require(len(data) <= MAX_METADATA, "Candidate metadata exceeds the size limit.")
        return json.loads(data)

    def download(self, artifact, output):
        request = Request(f"{self.base}/artifacts/{artifact['id']}/zip", headers=self.headers)
        try:
            with self.open(request, timeout=15):
                raise Rejected("Expected a GitHub artifact download redirect.")
        except HTTPError as error:
            with error:
                if error.code != 302:
                    raise
                location = error.headers.get("Location")

        url = urlsplit(location or "")
        require(url.scheme == "https" and url.hostname and not url.username and not url.password,
                "Invalid GitHub artifact download URL.")
        digest = hashlib.sha256()
        remaining = artifact["size_in_bytes"]
        # Open a new request without sending the repository token to blob storage.
        with self.open(location, timeout=30) as response, output.open("xb") as file:
            while chunk := response.read(1024 * 1024):
                remaining -= len(chunk)
                require(remaining >= 0, "Candidate download exceeds its recorded size.")
                digest.update(chunk)
                file.write(chunk)
        require(remaining == 0 and artifact["digest"] == "sha256:" + digest.hexdigest(),
                "Candidate download does not match its recorded size and digest.")


def timestamp(record, field):
    return datetime.fromisoformat(record[field].replace("Z", "+00:00"))


def select_artifacts(actions, env, inputs):
    run_id = int(checked(inputs["candidate_run_id"], r"[1-9][0-9]{0,19}"))
    attempt = int(checked(inputs["candidate_run_attempt"], r"[1-9][0-9]{0,9}"))
    repo_id = int(checked(env["CANDIDATE_REPOSITORY_ID"], r"[1-9][0-9]{0,19}"))
    workflow_id = int(checked(env["CANDIDATE_WORKFLOW_ID"], r"[1-9][0-9]{0,19}"))
    path = checked(env["CANDIDATE_WORKFLOW_PATH"], r"\.github/workflows/[A-Za-z0-9_.-]+\.ya?ml")
    sha = checked(env["CANDIDATE_WORKFLOW_SHA"], r"[a-f0-9]{40}")
    label_prefix = checked(env["CANDIDATE_LABEL_PREFIX"], r"[a-z0-9-]+")
    registrations = json.loads(env["CANDIDATE_ASSIGNMENTS"])
    require(isinstance(registrations, dict) and registrations.keys() == TARGETS.keys(),
            "Expected both candidate controller registrations in the protected settings.")
    run_path = f"/runs/{run_id}"
    attempt_path = f"{run_path}/attempts/{attempt}"
    run = actions.metadata(attempt_path)
    require(
        run["id"] == run_id and run["run_attempt"] == attempt
        and run["workflow_id"] == workflow_id
        and run["path"] in (path, f"{path}@main", f"{path}@refs/heads/main")
        and run["head_sha"] == sha and run["head_branch"] == "main"
        and run["event"] == "workflow_dispatch"
        and run["status"] == "completed" and run["conclusion"] == "success"
        and all(run[key]["id"] == repo_id and run[key]["private"] is True
                and run[key]["full_name"] == env["CANDIDATE_REPOSITORY"]
                for key in ("repository", "head_repository")),
        "Candidate run attempt does not match the approved source or did not succeed.",
    )
    jobs = actions.metadata(f"{attempt_path}/jobs?per_page=2")
    require(jobs["total_count"] == len(jobs["jobs"]) == 2,
            "Expected exactly two candidate jobs in the reviewed attempt.")
    selected = {}
    runner_ids = set()
    artifact_ids = set()
    for platform, target in TARGETS.items():
        matching = [job for job in jobs["jobs"] if job["name"] == target]
        require(len(matching) == 1, f"Expected exactly one candidate job for {target}.")
        job = matching[0]
        runner_id = job["runner_id"]
        require(
            job["run_id"] == run_id and job["head_sha"] == sha
            and job["status"] == "completed" and job["conclusion"] == "success"
            and sorted(job["labels"]) == sorted(["self-hosted", f"{label_prefix}-{platform}-{run_id}-{attempt}"])
            and type(runner_id) is int and runner_id > 0 and runner_id not in runner_ids,
            f"Candidate job for {target} did not succeed on its approved runner.",
        )
        # Job labels and display names alone do not identify a controller-issued JIT runner.
        require(registrations[platform] == {
            "repository_id": repo_id, "run_id": run_id, "attempt": attempt,
            "job_id": job["id"], "runner_id": runner_id,
        }, f"Candidate job for {target} does not match its controller registration.")
        runner_ids.add(runner_id)
        name = f"testrun-candidate-{target}-{attempt}"
        query = urlencode({"name": name, "per_page": 2})
        page = actions.metadata(f"{run_path}/artifacts?{query}")
        require(page["total_count"] == len(page["artifacts"]) == 1,
                f"Expected exactly one artifact for {target} in the reviewed attempt.")
        artifact = page["artifacts"][0]
        origin = artifact["workflow_run"]
        artifact_id = artifact["id"]
        require(
            artifact["name"] == name and artifact["expired"] is False
            and type(artifact_id) is int and artifact_id > 0 and artifact_id not in artifact_ids
            and type(artifact["size_in_bytes"]) is int and 0 < artifact["size_in_bytes"] <= MAX_ARCHIVE
            and re.fullmatch(r"sha256:[a-f0-9]{64}", artifact["digest"] or "")
            and origin["id"] == run_id and origin["head_sha"] == sha and origin["head_branch"] == "main"
            and origin["repository_id"] == origin["head_repository_id"] == repo_id
            and timestamp(job, "started_at") <= timestamp(artifact, "created_at") <= timestamp(job, "completed_at"),
            f"Artifact for {target} does not match the reviewed candidate job.",
        )
        artifact_ids.add(artifact_id)
        selected[target] = artifact
    return selected


def unpack(archive, folder, version, target):
    linux = target.endswith("-linux-gnu")
    name = f"testrun-{version}-{target}" + (".tar.gz" if linux else ".zip")
    limits = {name: MAX_ARCHIVE, f"{name}.sha256": MAX_METADATA, "candidate.json": MAX_METADATA}
    if linux:
        limits[f"{name}.linux.json"] = MAX_METADATA
    with ZipFile(archive) as package:
        members = package.infolist()
        require(len(members) == len(limits) and {member.filename for member in members} == limits.keys(),
                f"Unexpected artifact files for {target}.")
        folder.mkdir()
        for member in members:
            require(member.orig_filename == member.filename
                    and stat.S_IFMT(member.external_attr >> 16) in (0, stat.S_IFREG)
                    and 0 < member.file_size <= limits[member.filename],
                    f"Invalid artifact file for {target}.")
            with package.open(member) as source, (folder / member.filename).open("xb") as output:
                shutil.copyfileobj(source, output)


def import_candidates(actions, env, inputs, output):
    version = checked(inputs["version"], r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
    artifacts = select_artifacts(actions, env, inputs)
    with TemporaryDirectory(dir=output.parent) as directory:
        temporary = Path(directory)
        for target, artifact in artifacts.items():
            folder = f"testrun-{target}"
            require(not os.path.lexists(output / folder), f"Candidate would overwrite {folder}.")
            archive = temporary / f"{target}.zip"
            actions.download(artifact, archive)
            unpack(archive, temporary / folder, version, target)
        for target in artifacts:
            folder = f"testrun-{target}"
            (temporary / folder).rename(output / folder)


def main():
    try:
        env = os.environ
        repository = checked(env["CANDIDATE_REPOSITORY"], r"[A-Za-z0-9-]+/[A-Za-z0-9_.-]+")
        token = checked(env["CANDIDATE_ACTIONS_TOKEN"], r"[A-Za-z0-9_]+")
        inputs = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_text())["inputs"]
        import_candidates(Actions(repository, token), env, inputs, Path("release-output"))
    except Rejected as error:
        raise SystemExit(str(error)) from None
    except (OSError, HTTPException, KeyError, TypeError, ValueError, AttributeError, BadZipFile, RuntimeError):
        # HTTP errors can contain secret repository names or signed download URLs.
        raise SystemExit("Candidate import failed. Check the protected settings, run attempt and artifacts.") from None
    print("Imported the reviewed Linux x64 and Windows x64 candidates.")


if __name__ == "__main__":
    main()
