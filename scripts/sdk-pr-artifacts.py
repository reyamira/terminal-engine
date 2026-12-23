#!/usr/bin/env python3
"""Restore bounded SDK checkpoints selected by the PR evidence planner."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tempfile
import zipfile


MAX_BYTES = 512 * 1024 * 1024
FILES = {"checkpoint.json", "checkpoint.tar.gz"}


def api(path):
    return json.loads(subprocess.check_output(["gh", "api", path], timeout=15))


def restore(run_id, artifact_id, digest, destination):
    # The planner establishes workflow, job/step, attempt and source identity.
    # Recheck the immutable download identity here before reading its contents.
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
    repo = os.environ["GITHUB_REPOSITORY"]
    pull = event.get("pull_request", {})
    head = pull.get("head", {}).get("repo", {})
    if (os.environ.get("GITHUB_EVENT_NAME") != "pull_request"
            or head.get("full_name") != repo or head.get("fork") is not False
            or event.get("repository", {}).get("fork") is not False):
        raise ValueError("SDK checkpoints are limited to same-repository nonfork PRs")
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise ValueError("Missing GitHub artifact digest")
    artifact = api(f"repos/{repo}/actions/artifacts/{artifact_id}")
    name = re.fullmatch(r"sdk-pr-resume-([0-9]+)-([0-9]+)", artifact.get("name", ""))
    if (artifact.get("id") != artifact_id or artifact.get("expired") is not False
            or artifact.get("workflow_run", {}).get("id") != run_id
            or artifact.get("digest") != digest or not name or int(name[1]) != run_id
            or not 0 < artifact.get("size_in_bytes", 0) <= MAX_BYTES):
        raise ValueError("Artifact identity, digest or size does not match the planner")
    if destination.exists():
        raise ValueError("Refusing to replace an SDK checkpoint directory")
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".sdk-checkpoint-", dir=destination.parent) as temporary:
        temporary = Path(temporary)
        archive = temporary / "artifact.zip"
        with archive.open("wb") as output:
            subprocess.run(["gh", "api", f"repos/{repo}/actions/artifacts/{artifact_id}/zip"],
                           stdout=output, check=True, timeout=120)
        if archive.stat().st_size > MAX_BYTES:
            raise ValueError("SDK checkpoint download exceeds the size limit")
        with archive.open("rb") as source:
            actual = hashlib.file_digest(source, "sha256").hexdigest()
        if f"sha256:{actual}" != digest:
            raise ValueError("SDK checkpoint download digest mismatch")
        stage = temporary / "payload"
        stage.mkdir()
        with zipfile.ZipFile(archive) as zipped:
            entries = zipped.infolist()
            if (len(entries) != len(FILES) or {entry.filename for entry in entries} != FILES
                    or sum(entry.file_size for entry in entries) > MAX_BYTES):
                raise ValueError("Unexpected SDK checkpoint files or expanded size")
            for entry in entries:
                mode = entry.external_attr >> 16
                if (entry.is_dir() or stat.S_ISLNK(mode)
                        or stat.S_IFMT(mode) not in (0, stat.S_IFREG)
                        or entry.flag_bits & 1):
                    raise ValueError("SDK checkpoint must contain only regular unencrypted files")
                with zipped.open(entry) as source, (stage / entry.filename).open("xb") as output:
                    shutil.copyfileobj(source, output)
        stage.rename(destination)
    print("Restored PR SDK checkpoint; the SDK gate will validate and replay each client.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", required=True, type=int)
    parser.add_argument("--artifact", required=True, type=int)
    parser.add_argument("--digest", required=True)
    parser.add_argument("--destination", required=True, type=Path)
    args = parser.parse_args()
    try:
        restore(args.run, args.artifact, args.digest, args.destination)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError,
            zipfile.BadZipFile, RuntimeError) as error:
        # A checkpoint accelerates work; it must never be required for correctness.
        print(f"SDK checkpoint unavailable ({error}); running fresh SDK checks.")


if __name__ == "__main__":
    main()
