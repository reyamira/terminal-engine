#!/usr/bin/env python3
"""Check that release orchestration, handoff and hosted evidence fail closed. No builds or network."""

import contextlib
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import select
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import Mock, patch
import zipfile

sys.dont_write_bytecode = True
import hosted_release as hosted
import local_handoff as handoff
import local_release
from native_distributions import find_package
import products
import release
import verify_local_release as verifier

COMMIT = "c" * 40


def quiet(test):
    output = contextlib.redirect_stdout(io.StringIO())
    output.__enter__()
    test.addCleanup(output.__exit__, None, None, None)


def temporary(test):
    directory = tempfile.TemporaryDirectory()
    test.addCleanup(directory.cleanup)
    return Path(directory.name).resolve()


def patched(test, target, name, *args, **kwargs):
    patcher = patch.object(target, name, *args, **kwargs)
    test.addCleanup(patcher.stop)
    return patcher.start()


def hosted_run(**changes):
    return {"id": 7, "run_attempt": 2, "path": ".github/workflows/ci.yml", "event": "workflow_dispatch",
            "head_branch": "main", "head_sha": COMMIT, "display_title": f"platform / {COMMIT}",
            "repository": {"full_name": verifier.REPOSITORY},
            "head_repository": {"full_name": verifier.REPOSITORY},
            "status": "completed", "conclusion": "success"} | changes


def job(name, number=1, **changes):
    return {"id": number, "name": name, "run_id": 7, "run_attempt": 1, "head_sha": COMMIT,
            "status": "completed", "conclusion": "success"} | changes


def hosted_jobs():
    return [job(choices[0], number) for number, choices in enumerate(verifier.PLATFORM_JOBS, 1)]


def pages(jobs):
    return [{"total_count": len(jobs), "jobs": jobs}]


class HostedEvidence(unittest.TestCase):
    def test_accepts_the_latest_attempt_of_every_platform(self):
        jobs = hosted_jobs()
        jobs[1]["conclusion"] = "failure"
        jobs.append(job(jobs[1]["name"], 99, run_attempt=2))
        record = verifier.platform_evidence(hosted_run(), pages(jobs), COMMIT)
        self.assertEqual(record["jobs"][jobs[1]["name"]], 99)
        self.assertEqual((record["commit"], record["run_id"]), (COMMIT, 7))

    def test_intel_is_optional_but_historical_claims_require_real_success(self):
        intel, = hosted.OPTIONAL_PLATFORM_JOBS[0]
        jobs = hosted_jobs()
        record = verifier.platform_evidence(hosted_run(), pages(jobs), COMMIT)
        self.assertNotIn(intel, record["jobs"])
        jobs.append(job(intel, 99))
        record = verifier.platform_evidence(hosted_run(), pages(jobs), COMMIT)
        self.assertEqual(record["jobs"][intel], 99)
        for changes in (dict(conclusion="skipped"), dict(conclusion="failure"),
                        dict(run_id=8), dict(head_sha="d" * 40), dict(run_attempt=3),
                        dict(run_attempt=0), dict(id=0)):
            with self.subTest(changes), self.assertRaises(ValueError):
                verifier.platform_evidence(hosted_run(), pages([*jobs[:-1], jobs[-1] | changes]), COMMIT)
        apple = next(choices for choices in verifier.PLATFORM_JOBS if len(choices) > 1)
        with self.assertRaises(ValueError):
            verifier.platform_evidence(hosted_run(), pages([item for item in jobs if item["name"] not in apple]), COMMIT)

    def test_rejects_untrusted_runs(self):
        for changes in (dict(head_sha="d" * 40), dict(head_branch="topic"), dict(event="push"),
                        dict(path=".github/workflows/other.yml"), dict(display_title=f"linux / {COMMIT}"),
                        dict(display_title="platform / " + "d" * 40), dict(head_repository=None),
                        dict(repository={"full_name": "fork/repo"}), dict(status="in_progress"),
                        dict(conclusion="failure"), dict(id=0), dict(id=True),
                        dict(run_attempt=0), dict(run_attempt=True)):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                verifier.platform_evidence(hosted_run(**changes), pages(hosted_jobs()), COMMIT)

    def test_successful_run_does_not_hide_missing_coverage(self):
        jobs = hosted_jobs()
        apple = next(choices for choices in verifier.PLATFORM_JOBS if len(choices) > 1)
        cases = {
            "skipped": pages([*jobs[:-1], job(jobs[-1]["name"], conclusion="skipped")]),
            "missing": pages(jobs[:-1]),
            "latest attempt failed": pages([*jobs, job(jobs[1]["name"], 99, run_attempt=2, conclusion="failure")]),
            "duplicate": pages([*jobs, job(jobs[1]["name"], 99)]),
            "both providers": pages([*jobs, job(apple[1], 99)]),
            "foreign commit": pages([*jobs[:-1], job(jobs[-1]["name"], head_sha="d" * 40)]),
            "truncated pages": [{"total_count": len(jobs) + 1, "jobs": jobs}],
        }
        for name, listing in cases.items():
            with self.subTest(name), self.assertRaises(ValueError):
                verifier.platform_evidence(hosted_run(), listing, COMMIT)

    def test_signing_requires_local_claims_and_matching_hosted_source(self):
        hosted = verifier.platform_evidence(hosted_run(), pages(hosted_jobs()), COMMIT)
        claims = list(release.LOCAL_STAGES)
        evidence = {"local_linux": claims, "hosted_platforms": hosted}
        verifier.check_evidence(evidence, {"local_checks": claims}, COMMIT)
        for bad, manifest, commit in (
            (evidence, {}, COMMIT),
            (evidence | {"local_linux": list(release.STAGES)}, {"local_checks": list(release.STAGES)}, COMMIT),
            (evidence, {"local_checks": claims}, "d" * 40),
        ):
            with self.subTest(manifest=manifest, commit=commit), self.assertRaises(ValueError):
                verifier.check_evidence(bad, manifest, commit)
        for changes in ({"run_id": 0}, {"run_attempt": 0},
                        {"jobs": hosted["jobs"] | {"invented platform": 99}},
                        {"jobs": hosted["jobs"] | {next(iter(hosted["jobs"])): 0}},
                        {"jobs": dict.fromkeys(hosted["jobs"], 99)}):
            with self.subTest(changes), self.assertRaises(ValueError):
                verifier.check_evidence(evidence | {"hosted_platforms": hosted | changes},
                                        {"local_checks": claims}, COMMIT)


    def test_import_rejects_bytes_or_evidence_before_writing_output(self):
        root = temporary(self)
        archive = root / "bundle.tar.gz"
        archive.write_bytes(b"not extracted")
        digest = verifier.sha256(archive)
        for name, expected, run in (("digest", "0" * 64, hosted_run()),
                                    ("evidence", digest, hosted_run(conclusion="failure"))):
            with self.subTest(name), self.assertRaises(ValueError):
                verifier.import_bundle(archive, expected, COMMIT, root / "out", "1", "maintainer",
                                       run, pages(hosted_jobs()))
            self.assertFalse((root / "out").exists())

    def test_public_archive_cannot_escape_or_link(self):
        for name, kind in (("native/../../escape", tarfile.REGTYPE), ("/absolute", tarfile.REGTYPE),
                           ("private/secret", tarfile.REGTYPE), ("native/link", tarfile.SYMTYPE)):
            item = tarfile.TarInfo(name)
            item.type, item.linkname = kind, "target"
            with self.subTest(name), self.assertRaises(ValueError):
                list(verifier.members([item], public=True))


class HostedRecovery(unittest.TestCase):
    """A partial rerun copies kept jobs into the new attempt; artifacts keep the attempt that uploaded them."""

    def setUp(self):
        quiet(self)
        self.directory = temporary(self)
        self.record = hosted_run(run_attempt=1, display_title=f"release / {COMMIT}")
        self.jobs, self.artifacts = [], []
        for choices in hosted.RELEASE_JOBS:
            self.execute(choices[0], 1)
        self.upload(hosted.PACKAGE, 1)
        patched(self, release, "git", return_value=COMMIT.encode())
        patched(self, release, "github_json", self.github)

    def github(self, endpoint, *_options):
        if "/jobs?" in endpoint:
            return pages(self.jobs)
        if "/artifacts?" in endpoint:
            return [{"total_count": len(self.artifacts), "artifacts": self.artifacts}]
        return self.record

    def execute(self, name, attempt, conclusion="success"):
        self.jobs.append(job(name, len(self.jobs) + 1, run_attempt=attempt, conclusion=conclusion,
                             started_at=f"start {attempt}", completed_at=f"end {attempt}"))

    def rerun(self, *names):
        """Repeat these jobs in a new attempt and copy the others, as GitHub does."""
        self.record["run_attempt"] += 1
        attempt = self.record["run_attempt"]
        for kept in [item for item in self.jobs if item["run_attempt"] == attempt - 1 and item["name"] not in names]:
            self.jobs.append(kept | {"id": len(self.jobs) + 1, "run_attempt": attempt})
        for name in names:
            self.execute(name, attempt)

    def upload(self, producer, attempt, content=b"", **changes):
        artifact = {"id": 100 + len(self.artifacts), "name": f"{producer[1]}{attempt}", "expired": False,
                    "digest": "sha256:" + hashlib.sha256(content).hexdigest(), "size_in_bytes": len(content) or 1,
                    "workflow_run": {"id": 7, "head_sha": COMMIT}} | changes
        self.artifacts.append(artifact)
        return artifact

    def select(self, producer):
        return hosted.job_artifact(self.record, self.jobs, self.artifacts, producer)["name"]

    def evidence(self, package=100):
        output = self.directory / "output"
        output.unlink(missing_ok=True)
        with patch.dict(os.environ, GITHUB_OUTPUT=str(output)):
            release.release_evidence(7, package)
        return output.read_text()

    def test_signing_retry_keeps_the_package_of_the_first_attempt(self):
        self.execute(hosted.ATTESTATION[0], 1, conclusion="failure")
        self.rerun(hosted.ATTESTATION[0])
        self.upload(hosted.ATTESTATION, 2)
        self.assertEqual(self.select(hosted.PACKAGE), hosted.PACKAGE[1] + "1")
        self.assertEqual(self.select(hosted.ATTESTATION), hosted.ATTESTATION[1] + "2")
        # A later attempt that repeats neither job copies both again.
        self.rerun("archives")
        self.assertEqual(self.select(hosted.ATTESTATION), hosted.ATTESTATION[1] + "2")

    def test_repeated_build_never_selects_an_older_package(self):
        self.rerun(hosted.PACKAGE[0])
        with self.assertRaises(ValueError):
            self.select(hosted.PACKAGE)
        self.upload(hosted.PACKAGE, 2)
        self.assertEqual(self.select(hosted.PACKAGE), hosted.PACKAGE[1] + "2")
        self.rerun()
        self.execute(hosted.PACKAGE[0], 4, conclusion="failure")
        self.record["run_attempt"] = 4
        with self.assertRaises(ValueError):
            self.select(hosted.PACKAGE)

    def test_rejects_untrusted_artifact_records(self):
        for changes in (dict(expired=True), dict(digest=None), dict(size_in_bytes=0),
                        dict(size_in_bytes=hosted.PACKAGE[2] + 1), dict(workflow_run={"id": 8, "head_sha": COMMIT}),
                        dict(workflow_run={"id": 7, "head_sha": "d" * 40}), dict(name="another")):
            self.artifacts = []
            self.upload(hosted.PACKAGE, 1, **changes)
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.select(hosted.PACKAGE)
        self.artifacts = []
        self.upload(hosted.PACKAGE, 1)
        self.upload(hosted.PACKAGE, 1)
        with self.assertRaises(ValueError):
            self.select(hosted.PACKAGE)

    def test_release_signing_requires_optional_intel_only_when_selected(self):
        intel, = hosted.OPTIONAL_PLATFORM_JOBS[0]
        self.assertEqual(self.evidence(), "package_id=100\n")
        self.execute(intel, 1, conclusion="failure")
        with self.assertRaises(ValueError):
            self.evidence()
        self.rerun(intel)
        self.assertEqual(self.evidence(), "package_id=100\n")

    def test_evidence_recovers_from_a_failed_platform_but_needs_every_job(self):
        # The run that signs is still in progress.
        self.record |= {"status": "in_progress", "conclusion": None}
        self.assertEqual(self.evidence(), "package_id=100\n")
        for item in self.jobs:
            for conclusion in ("failure", "skipped", "cancelled"):
                with self.subTest(item["name"], conclusion=conclusion), patch.dict(item, conclusion=conclusion), \
                        self.assertRaises(ValueError):
                    self.evidence()
            self.assertFalse((self.directory / "output").exists())
        self.jobs[1]["conclusion"] = "failure"
        self.rerun(self.jobs[1]["name"])
        self.assertEqual(self.evidence(), "package_id=100\n")
        with self.assertRaises(release.ReleaseError):
            self.evidence(package=101)

    def test_export_requires_a_successful_release_run_before_any_download(self):
        patched(self, release, "packages", return_value=("1.0.0", {}))
        download = patched(self, hosted, "download")
        for producer in (hosted.ATTESTATION, hosted.BROWSER):
            self.execute(producer[0], 1)
            self.upload(producer, 1)
        for changes in (dict(conclusion="failure"), dict(status="in_progress"), dict(head_sha="d" * 40),
                        dict(display_title=f"full / {COMMIT}")):
            for export in (release.native_artifacts, release.browser_artifacts):
                with self.subTest(changes=changes), patch.dict(self.record, changes), self.assertRaises(ValueError):
                    export(7, self.directory / "out")
        download.assert_not_called()

    def archive(self, *members):
        stream = io.BytesIO()
        with zipfile.ZipFile(stream, "w") as bundle:
            for name, mode in members:
                item = zipfile.ZipInfo(name)
                item.external_attr = mode << 16
                bundle.writestr(item, b"data")
        return stream.getvalue()

    def test_download_checks_bytes_before_extraction(self):
        served = b""
        patched(self, hosted.subprocess, "run", lambda *_arguments, stdout, **_options: os.write(stdout.fileno(), served))
        good = served = self.archive(("file", 0o100644))
        destination = self.directory / "payload"
        producer = ("job", "artifact-", 1024)
        artifact = self.upload(producer, 1, good)
        hosted.download(artifact, destination, producer)
        self.assertEqual((destination / "file").read_bytes(), b"data")
        cases = {"truncated": (good, good[:-1]), "changed": (good, good.replace(b"data", b"evil")),
                 "parent": (self.archive(("../file", 0o100644)),) * 2,
                 "nested": (self.archive(("a/file", 0o100644)),) * 2,
                 "link": (self.archive(("link", 0o120777)),) * 2,
                 "too many": (self.archive(*((str(number), 0) for number in range(hosted.MAX_FILES + 1))),) * 2}
        for name, (recorded, served) in cases.items():
            with self.subTest(name), self.assertRaises(ValueError):
                hosted.download(self.upload(producer, 1, recorded), self.directory / "bad", producer)
            self.assertFalse((self.directory / "bad").exists())

    def test_only_the_released_version_accepts_the_historical_package(self):
        old = self.directory / "terminal-engine-native-1.7.0.tgz"
        old.touch()
        self.assertEqual(find_package(self.directory, "typescript", "1.7.0"), old)
        (self.directory / "terminal-engine-native-1.8.0.tgz").touch()
        with self.assertRaises(ValueError):
            find_package(self.directory, "typescript", "1.8.0")
        (self.directory / products.package_name("typescript", "1.7.0")).touch()
        with self.assertRaises(ValueError):
            find_package(self.directory, "typescript", "1.7.0")


class Handoff(unittest.TestCase):
    def setUp(self):
        quiet(self)
        self.directory = temporary(self)
        files = {}
        for stage in ("native", "browser"):
            (self.directory / stage).mkdir()
            artifact = self.directory / stage / f"{stage}.bin"
            artifact.write_bytes(stage.encode())
            files[stage] = {artifact.name: handoff.digest(artifact)}
        (self.directory / "handoff").mkdir()
        self.receipt = {"commit": COMMIT, "version": "1.0.0", "artifacts": files,
                        "check": {"completed": list(release.LOCAL_STAGES)}}
        self.bundle = handoff.bundle(self.directory, self.receipt)
        self.manifest = handoff.public_manifest(self.receipt, handoff.public_files(self.directory, self.receipt))

    def draft(self, **changes):
        return handoff.staging_identity(COMMIT) | {"id": 3} | changes

    def github(self, releases, assets=()):
        calls = []

        def gh(*arguments, output=None):
            calls.append(arguments)
            path = str(arguments[1]) if arguments[0] == "api" else ""
            if "matching-refs" in path:
                return b"[]"
            if "releases?" in path:
                return json.dumps([releases]).encode()
            if "/assets" in path:
                return json.dumps(list(assets)).encode()
            raise AssertionError(f"Unexpected GitHub mutation: {arguments}")

        patched(self, handoff, "gh", gh)
        return calls

    def test_bundle_rejects_appended_or_changed_bytes(self):
        handoff.validate_bundle(self.bundle, self.manifest)
        original = self.bundle.read_bytes()
        self.bundle.write_bytes(original + b"private")
        with self.assertRaises(release.ReleaseError):
            handoff.bundle(self.directory, self.receipt)
        self.bundle.unlink()
        (self.directory / "native/native.bin").write_bytes(b"other")
        with self.assertRaises(release.ReleaseError):
            handoff.bundle(self.directory, self.receipt)
        self.assertFalse(self.bundle.exists())

    def test_stage_never_changes_a_public_release(self):
        self.github([self.draft(draft=False)])
        with self.assertRaises(release.ReleaseError):
            handoff.stage(self.directory, self.receipt, self.bundle)

    def test_stage_never_clobbers_a_different_asset(self):
        asset = {"id": 4, "name": self.bundle.name, "state": "uploaded",
                 "size": self.bundle.stat().st_size, "digest": "sha256:" + "0" * 64}
        self.github([self.draft()], [asset])
        with self.assertRaises(release.ReleaseError):
            handoff.stage(self.directory, self.receipt, self.bundle)

    def interrupted(self, state="starter", uploader="maintainer", recorded=True):
        """Leave the asset of an interrupted upload in the draft. Return the live assets and the mutations."""
        assets = [{"id": 4, "name": self.bundle.name, "state": "starter", "size": 0, "uploader": {"login": uploader}}]
        mutations = []
        uploaded = {"id": 5, "name": self.bundle.name, "state": "uploaded", "size": self.bundle.stat().st_size,
                    "digest": "sha256:" + handoff.digest(self.bundle)}

        def gh(*arguments, output=None):
            if arguments[:2] == ("release", "upload"):
                mutations.append("upload")
                assets.append(uploaded)
                return b""
            path = arguments[1]
            if "DELETE" in arguments:
                mutations.append(path.rsplit("/", 1)[-1])
                assets.clear()
                return b""
            if path == "user":
                return b'{"login": "maintainer"}'
            if path.endswith("releases/assets/4"):
                # The upload can finish between listing the assets and this check.
                if state == "uploaded":
                    assets[:] = [uploaded | {"id": 4}]
                return json.dumps(assets[0]).encode()
            reply = [] if "matching-refs" in path else assets if "/assets" in path else [[self.draft()]]
            return json.dumps(reply).encode()

        patched(self, handoff, "gh", gh)
        intent = self.directory / "handoff/upload.json"
        intent.unlink(missing_ok=True)
        if recorded:
            release.save(intent, {"schema": 1, "commit": COMMIT, "release_id": 3, "asset_name": self.bundle.name,
                                  "bundle_sha256": handoff.digest(self.bundle), "uploader": "maintainer"})
        return mutations

    def test_stage_replaces_only_its_own_interrupted_upload(self):
        mutations = self.interrupted()
        handoff.stage(self.directory, self.receipt, self.bundle)
        self.assertEqual(mutations, ["4", "upload"])
        self.assertEqual(release.load(self.directory / "handoff/stage.json")["asset_id"], 5)
        (self.directory / "handoff/stage.json").unlink()
        for foreign in (dict(uploader="someone"), dict(recorded=False)):
            with self.subTest(foreign=foreign):
                mutations = self.interrupted(**foreign)
                with self.assertRaises(release.ReleaseError):
                    handoff.stage(self.directory, self.receipt, self.bundle)
                self.assertEqual(mutations, [])

    def test_stage_keeps_an_upload_that_finished_late(self):
        mutations = self.interrupted(state="uploaded")
        handoff.stage(self.directory, self.receipt, self.bundle)
        self.assertEqual(mutations, [])
        self.assertEqual(release.load(self.directory / "handoff/stage.json")["asset_id"], 4)

    def test_cleanup_requires_a_verified_fetch(self):
        release.save(self.directory / "handoff/stage.json",
                     {"commit": COMMIT, "bundle_sha256": handoff.digest(self.bundle), "release_id": 3})
        calls = self.github([self.draft()])
        with self.assertRaises(release.ReleaseError):
            handoff.cleanup(self.directory, self.receipt, self.bundle)
        self.assertEqual(calls, [])

    def test_fetch_downloads_only_from_the_exact_successful_signing_run(self):
        good = {"path": handoff.WORKFLOW, "event": "workflow_dispatch", "head_branch": "main", "head_sha": COMMIT,
                "head_repository": {"full_name": handoff.REPOSITORY}, "status": "completed", "conclusion": "success"}
        download = patched(self, handoff, "gh")
        for changes in (dict(head_sha="d" * 40), dict(path=".github/workflows/ci.yml"), dict(conclusion="failure")):
            with self.subTest(changes=changes), patch.object(handoff, "api", return_value=good | changes), \
                    self.assertRaises(release.ReleaseError):
                handoff.fetch(self.directory, self.receipt, self.bundle, 9, self.directory / "signed")
        download.assert_not_called()


class Transactions(unittest.TestCase):
    def setUp(self):
        self.directory = temporary(self)
        self.receipt = {"schema": 1, "kind": "local-release", "commit": COMMIT, "version": "1.0.0",
                        "baseline": "0.9.0", "native_inputs": {}, "completed": ["check"], "artifacts": {}}
        # Keep the transaction logic real; package content validation has its own inputs.
        patched(self, local_release, "stage_artifacts", lambda root, stage, _receipt:
                {name: local_release.inventory(root / name) for name in local_release.DIRECTORIES[stage]})
        patched(self, local_release, "source")
        patched(self, local_release, "native_inputs", return_value={})

    def produce(self, stage):
        partial = self.directory / ".partial" / stage
        for name in local_release.DIRECTORIES[stage]:
            (partial / name).mkdir(parents=True)
            (partial / name / "file").write_bytes(name.encode())
        return partial

    def test_interrupted_promotion_resumes(self):
        partial = self.produce("native")
        local_release.record_producer(partial, "native", self.receipt)
        (partial / "producer.json").rename(partial / "stage.json")
        (partial / "native").rename(self.directory / "native")
        local_release.recover(self.directory, self.receipt, building=["browser"])
        self.assertEqual(self.receipt["completed"], ["check", "native"])
        self.assertTrue((self.directory / "private/file").is_file())
        self.assertFalse(partial.exists())

    def test_changed_producer_output_is_never_promoted(self):
        partial = self.produce("browser")
        local_release.record_producer(partial, "browser", self.receipt)
        (partial / "browser/file").write_bytes(b"tampered")
        with self.assertRaises(release.ReleaseError):
            local_release.recover(self.directory, self.receipt, building=["native"])
        self.assertFalse((self.directory / "browser").exists())
        self.assertEqual(self.receipt["completed"], ["check"])

    def test_only_checkpointed_output_survives_a_restart(self):
        partial = self.produce("browser")
        self.assertIn("browser", local_release.discard_incomplete(self.directory, self.receipt))
        self.assertFalse(partial.exists())
        (self.directory / "browser").mkdir()
        with self.assertRaises(release.ReleaseError):
            local_release.discard_incomplete(self.directory, self.receipt)

    def test_registry_only_receipt_cannot_complete_a_local_release(self):
        record = {"schema": 1, "fingerprint": "f" * 64, "commit": COMMIT, "version": "1.0.0",
                  "baseline": "0.9.0", "completed": list(release.STAGES)}
        with self.assertRaisesRegex(release.ReleaseError, "Incomplete"):
            local_release.check_receipt(record, "1.0.0", "0.9.0", COMMIT)

    def test_accepting_this_release_as_latest_baseline_still_allows_a_verified_handoff(self):
        patched(self, release, "packages", return_value=("1.0.0", {}))
        patched(self, local_release, "check_receipt")
        patched(self, local_release, "source", return_value=COMMIT)
        built = {role: {"version": version, "commit": "a" * 40, "sha256": digest * 64}
                 for role, version, digest in (("first", "0.8.0", "1"), ("latest", "0.9.0", "2"))}
        for name in ("native", "private", "browser"):
            (self.directory / name).mkdir()
            (self.directory / name / "file").write_bytes(name.encode())
        baseline = self.directory / "private/baseline.tar.gz"
        baseline.write_bytes(b"candidate")
        self.receipt |= {"native_inputs": built, "completed": list(local_release.STAGES), "artifacts": {
            name: local_release.inventory(self.directory / name) for name in ("native", "private", "browser")}}
        release.save(self.directory / "receipt.json", self.receipt)
        candidate = {"version": "1.0.0", "commit": COMMIT, "sha256": hashlib.sha256(b"candidate").hexdigest()}
        index = patched(self, local_release, "native_inputs", return_value=built | {"latest": candidate})

        def read(accepted=True):
            return local_release.read_receipt(self.directory, complete=True, accepted=accepted)

        self.assertEqual(read(), self.receipt)
        with self.assertRaises(release.ReleaseError):
            read(accepted=False)
        for changes in (dict(latest=candidate | {"sha256": "0" * 64}), dict(latest=candidate | {"commit": "d" * 40}),
                        dict(latest=candidate, first=built["latest"])):
            index.return_value = built | changes
            with self.subTest(changes=changes), self.assertRaises(release.ReleaseError):
                read()
        index.return_value = built | {"latest": candidate}
        baseline.write_bytes(b"different")
        with self.assertRaises(release.ReleaseError):
            read()


class ProcessGroups(unittest.TestCase):
    def setUp(self):
        quiet(self)
        patched(self, release, "STOP_GRACE", 0.2)
        self.removed = patched(self, local_release, "remove_container")
        self.directory = temporary(self)

    def start(self, script, exited=False):
        """Start a group whose child reports its PID through a pipe. Return it and the child's pidfd."""
        ready = self.directory / "ready"
        ready.unlink(missing_ok=True)
        os.mkfifo(ready)
        process, alive = release.start_group(["bash", "-c", script.replace("READY", str(ready))], dict(os.environ))
        self.addCleanup(os.close, alive)
        child = os.pidfd_open(int(ready.read_text()))
        self.addCleanup(os.close, child)
        if exited:
            self.assertEqual(release.wait_group(process), 0)
        return process, alive, child

    def assertStopped(self, child):
        self.assertTrue(select.select([child], [], [], 5)[0], "The child still runs")

    def test_stubborn_child_is_killed_with_or_without_its_launcher(self):
        child = "(trap '' TERM; CLOSE echo $BASHPID > READY; while :; do sleep 60; done) &"
        # Python subprocess children do not inherit the pipe. Close it to match them.
        close = 'for fd in /proc/$BASHPID/fd/*; do fd=${fd##*/}; ((fd < 3)) || eval "exec $fd>&-"; done;'
        for script, exited in ((child.replace("CLOSE", ""), True), (child.replace("CLOSE", "") + " wait", False),
                               (child.replace("CLOSE", close), True)):
            with self.subTest(script=script):
                process, alive, running = self.start(script, exited)
                local_release.stop_producers([("native", process, alive, self.directory)])
                self.assertStopped(running)
                self.assertIsNotNone(process.returncode)

    def test_only_an_unfinished_native_group_removes_its_container(self):
        process, alive = release.start_group(["true"], dict(os.environ))
        self.addCleanup(os.close, alive)
        self.assertEqual(release.wait_group(process), 0)
        local_release.stop_producers([("native", process, alive, self.directory)])
        self.assertEqual(process.returncode, 0)
        self.removed.assert_not_called()
        # The launcher has exited, but its child still runs.
        process, alive, child = self.start("(echo $BASHPID > READY; exec sleep 60) &", exited=True)
        local_release.stop_producers([("native", process, alive, self.directory)])
        self.assertStopped(child)
        self.removed.assert_called_once_with(self.directory)

    def test_wait_reports_failures_and_signals(self):
        for script, expected in (("exit 3", 3), ("kill -KILL $$", -9)):
            process, alive = release.start_group(["bash", "-c", script], dict(os.environ))
            self.addCleanup(os.close, alive)
            self.assertEqual(release.wait_group(process), expected)
            release.stop_groups([(process, alive)])
            self.assertEqual(release.wait_group(process), expected)


class Driver(unittest.TestCase):
    def setUp(self):
        quiet(self)
        self.state = temporary(self)
        self.inputs = "a" * 64
        self.commands = []
        self.failure = None
        patched(self, release, "STATE", self.state)
        patched(self, release, "packages", return_value=("1.0.0", {}))
        patched(self, release, "tool_identity", return_value={})
        patched(self, release, "fingerprint", lambda _baseline, _tools: (self.inputs, COMMIT))
        patched(self, release, "run", self.run_command)
        patched(self, release, "git", return_value=b"")
        patched(self, release, "checked_archives", return_value={"engine": {"path": "x", "sha256": "1"}})
        patched(self, release, "private_artifacts")
        patched(self, release.subprocess, "run", return_value=Mock(returncode=0))

    def run_command(self, *command, env=None, **_options):
        self.commands.append((command, env))
        if self.failure:
            self.failure(command)

    def completed(self):
        path = self.state / "checks" / ("a" * 64) / "receipt.json"
        return release.load(path)["completed"] if path.exists() else []

    def test_resume_reruns_only_unproven_stages(self):
        def fail(command):
            if "--features-only" in command:
                raise OSError("interrupted")

        self.failure = fail
        with self.assertRaises(OSError):
            release.check("0.9.0")
        self.assertEqual(self.completed(), ["fmt", "licenses", "api"])
        self.failure, self.commands = None, []
        release.check("0.9.0")
        self.assertEqual(len(self.commands), 2)
        self.assertEqual(self.completed(), list(release.STAGES))

    def test_stage_is_not_recorded_when_inputs_change_under_it(self):
        self.failure = lambda _command: setattr(self, "inputs", "b" * 64)
        with self.assertRaises(release.ReleaseError):
            release.check("0.9.0")
        self.assertEqual(self.completed(), [])

    def linux_commands(self, **commands):
        """Replace the builds with small real processes that keep each stage's environment."""
        patched(self, release, "LINUX_STAGES", {
            stage: (("bash", "-c", commands.get(stage, ":")), settings)
            for stage, (_command, settings) in release.LINUX_STAGES.items()})

    def test_linux_checks_use_hosted_settings_not_prebuilt_vt(self):
        started = patched(self, release, "start_group", wraps=release.start_group)
        self.linux_commands()
        with patch.dict(release.os.environ, TE_CI_VT="/tmp/vt", CARGO_TARGET_DIR="/tmp/mine"):
            release.check("0.9.0", jobs="8", linux=True)
        self.assertEqual(self.completed(), list(release.LOCAL_STAGES))
        targets = set()
        for call in started.call_args_list:
            env = call.args[1]
            self.assertNotIn("TE_CI_VT", env)
            self.assertEqual((env["RUSTUP_TOOLCHAIN"], env["CARGO_BUILD_JOBS"]), (release.LINUX_RUST, "4"))
            targets.add(env["CARGO_TARGET_DIR"])
        self.assertEqual(len(targets - {"/tmp/mine"}), len(release.LINUX_STAGES))

    def test_linux_lanes_overlap(self):
        pipe = self.state / "pipe"
        os.mkfifo(pipe)
        # Each side blocks until the other opens the pipe, so serial stages cannot pass.
        self.linux_commands(contracts=f"timeout 10 cat {pipe}", vulkan=f"timeout 10 bash -c 'echo > {pipe}'")
        release.check("0.9.0", jobs="2", linux=True)
        self.assertEqual(self.completed(), list(release.LOCAL_STAGES))

    def test_linux_failure_stops_the_other_lane_and_keeps_finished_checks(self):
        pipe, pid = self.state / "pipe", self.state / "pid"
        os.mkfifo(pipe)
        self.linux_commands(contracts=f"sleep 60 & echo $! > {pid}; echo > {pipe}; wait",
                            vulkan=f"cat {pipe}; exit 3")
        with self.assertRaises(subprocess.CalledProcessError):
            release.check("0.9.0", jobs="2", linux=True)
        self.assertEqual(self.completed(), [*release.STAGES, "source"])
        with contextlib.suppress(ProcessLookupError):  # It is already gone.
            child = os.pidfd_open(int(pid.read_text()))
            self.addCleanup(os.close, child)
            self.assertTrue(select.select([child], [], [], 5)[0], "The child still runs")

        self.commands = []
        started = patched(self, release, "start_group", wraps=release.start_group)
        self.linux_commands()
        release.check("0.9.0", jobs="2", linux=True)
        self.assertEqual((self.commands, started.call_count), ([], 2))
        self.assertEqual(self.completed(), list(release.LOCAL_STAGES))
        release.check("0.9.0", jobs="2", linux=True)
        self.assertEqual(started.call_count, 2)

    def test_ambiguous_upload_is_retried_only_on_request(self):
        patched(self, release, "clean_pushed_main", return_value=COMMIT)
        patched(self, release, "published", return_value=None)
        patched(self, release, "verify")
        release.check("0.9.0")

        def fail(command):
            if "publish" in command:
                raise OSError("connection lost")

        self.failure, self.commands = fail, []
        with self.assertRaises(OSError):
            release.publish("1.0.0", "0.9.0", resume=False)
        self.assertEqual(len(self.commands), 1)
        with self.assertRaisesRegex(release.ReleaseError, "--resume"):
            release.publish("1.0.0", "0.9.0", resume=False)
        self.assertEqual(len(self.commands), 1)
        with self.assertRaises(OSError):
            release.publish("1.0.0", "0.9.0", resume=True)
        self.assertEqual(len(self.commands), 2)


class Installer(unittest.TestCase):
    """Run the real consumer installer; only the attestation service is replaced."""

    def setUp(self):
        self.root = temporary(self)
        (self.root / "bin").mkdir()
        gh = self.root / "bin/gh"
        gh.write_text('#!/bin/sh\n[ -f "$VERIFIED" ] && cat "$VERIFIED"\n')
        gh.chmod(0o755)
        (self.root / "attestation.jsonl").write_text("{}\n")

    def package(self, library=b"library", commit=COMMIT):
        sdk = self.root / "package/sdk"
        (sdk / "lib").mkdir(parents=True, exist_ok=True)
        (sdk / "lib/libterminal_engine_interop.so.1").write_bytes(library)
        (sdk / "BUILD.json").write_text(json.dumps({
            "schema": 1, "name": "terminal-engine-c", "features": release.NATIVE_FEATURES,
            "source": {"commit": commit, "dirty": False, "profile": "release"},
            "target": {"os": "linux", "architecture": "x86_64", "minimum_glibc": "2.17",
                       "library_sha256": hashlib.sha256(b"library").hexdigest()}}))
        (sdk / "SHA256SUMS").write_text("".join(
            f"{release.digest_file(sdk / name)}  {name}\n"
            for name in ("BUILD.json", "lib/libterminal_engine_interop.so.1")))
        release.DIGEST_CACHE.clear()
        archive = self.root / "sdk.tar.gz"
        with tarfile.open(archive, "w:gz") as bundle:
            bundle.add(sdk, "sdk")
        return archive

    def install(self, archive, *flags, verified="[]"):
        """Run the installer; verified=None makes the attestation check itself fail."""
        record = self.root / "verified.json"
        record.unlink(missing_ok=True)
        if verified is not None:
            record.write_text(verified)
        environment = os.environ | {"PATH": f"{self.root / 'bin'}:{os.environ['PATH']}", "VERIFIED": str(record)}
        script = Path(__file__).with_name("install-native-sdk.sh")
        result = subprocess.run(["bash", script, *flags, COMMIT, archive, self.root / "attestation.jsonl",
                                 self.root / "installed"], env=environment, capture_output=True, timeout=30)
        # A failed installation must not leave a partial or staging directory.
        self.assertEqual({path.name for path in self.root.glob("installed*")},
                         {"installed"} if (self.root / "installed").exists() else set())
        return result.returncode

    def test_installs_only_a_verified_matching_package(self):
        for name, archive, verified in (("attestation", self.package(), None),
                                        ("library", self.package(library=b"other"), "[]"),
                                        ("source", self.package(commit="d" * 40), "[]")):
            with self.subTest(name):
                self.assertNotEqual(self.install(archive, verified=verified), 0)
                self.assertFalse((self.root / "installed").exists())
        archive = self.package()
        self.assertEqual(self.install(archive), 0)
        self.assertNotEqual(self.install(archive), 0, "an existing installation was replaced")

    def test_local_origin_requires_a_statement_for_these_bytes_and_commit(self):
        archive = self.package()
        digest = release.digest_file(archive)

        def statement(commit=COMMIT, subject=digest):
            return json.dumps([{"verificationResult": {"statement": {
                "predicateType": verifier.PREDICATE_TYPE, "subject": [{"digest": {"sha256": subject}}],
                "predicate": {"schema": 1, "origin": "local-linux", "verification": "hosted-static",
                              "source": {"repository": verifier.REPOSITORY, "commit": commit,
                                         "ref": "refs/heads/main"},
                              "approval": {"method": "workflow_dispatch", "actor": "maintainer",
                                           "asset_id": "1", "bundle_sha256": "a" * 64},
                              "files": {"native/sdk.tar.gz": digest}}}}}])

        for verified in ("[]", statement(commit="d" * 40), statement(subject="0" * 64)):
            with self.subTest(verified=verified[:80]):
                self.assertNotEqual(self.install(archive, "--allow-local-origin", verified=verified), 0)
        self.assertEqual(self.install(archive, "--allow-local-origin", verified=statement()), 0)


class Syntax(unittest.TestCase):
    def test_release_only_scripts_parse(self):
        """No CI job executes the local producers, so their syntax must hold at least."""
        root = Path(__file__).resolve().parent.parent
        for name in (path for area in products.AREAS if area.checks == {"release"} for path in area.paths):
            if not name.startswith("scripts/"):
                continue
            with self.subTest(name):
                if name.endswith(".py"):
                    compile((root / name).read_bytes(), name, "exec")
                elif name.endswith(".sh"):
                    subprocess.run(["bash", "-n", root / name], check=True)


def load_tests(loader, tests, _pattern):
    """Include the API gate's own contracts: no PR build runs that gate."""
    spec = importlib.util.spec_from_file_location("check_api_test", Path(__file__).with_name("check-api-test.py"))
    api_tests = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(api_tests)
    tests.addTests(loader.loadTestsFromModule(api_tests))
    return tests


if __name__ == "__main__":
    unittest.main()
