#!/usr/bin/env python3
"""Check that release orchestration, handoff and hosted evidence fail closed. No builds or network."""

import contextlib
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import Mock, patch
import zipfile
import urllib.error
import urllib.request

sys.dont_write_bytecode = True
import gihon
import gihon_history
import hosted_release as hosted
import local_handoff as handoff
import local_release
from native_distributions import find_package
import npm_release as npm
import products
import registry_packages
import release
import release_checks
import release_versions
import verify_local_release as verifier

COMMIT = "c" * 40


def local_statement(name, digest, commit=COMMIT, subject=None):
    """Return the verified output of `gh attestation verify` for one local-origin file."""
    return json.dumps([{"verificationResult": {"statement": {
        "predicateType": verifier.PREDICATE_TYPE, "subject": [{"digest": {"sha256": subject or digest}}],
        "predicate": {"schema": 1, "origin": "local-linux", "verification": "hosted-static",
                      "source": {"repository": verifier.REPOSITORY, "commit": commit, "ref": "refs/heads/main"},
                      "approval": {"method": "workflow_dispatch", "actor": "maintainer",
                                   "asset_id": "1", "bundle_sha256": "a" * 64},
                      "files": {name: digest}}}}}])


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
            "actor": {"login": "maintainer"}, "triggering_actor": {"login": "maintainer"},
            "status": "completed", "conclusion": "success"} | changes


def job(name, number=1, **changes):
    if name in hosted.HISTORICAL_WORKERS:
        name = f"A readable title / gihon-worker-{name}"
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
        worker = hosted.worker_id(jobs[1])
        self.assertEqual(record["jobs"][worker], 99)
        self.assertEqual(record["attempts"][worker], 2)
        self.assertEqual(record["identity"], hosted.WORKER_IDENTITY)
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
        apple = "native-macos-arm64"
        with self.assertRaises(ValueError):
            verifier.platform_evidence(hosted_run(),
                                      pages([item for item in jobs if hosted.worker_id(item) != apple]), COMMIT)

    def test_rejects_untrusted_runs(self):
        for changes in (dict(head_sha="d" * 40), dict(head_branch="topic"), dict(event="push"),
                        dict(path=".github/workflows/other.yml"), dict(display_title=f"linux / {COMMIT}"),
                        dict(display_title="platform / " + "d" * 40), dict(head_repository=None),
                        dict(repository={"full_name": "fork/repo"}), dict(status="in_progress"),
                        dict(conclusion="failure"), dict(id=0), dict(id=True),
                        dict(run_attempt=0), dict(run_attempt=True)):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                verifier.platform_evidence(hosted_run(**changes), pages(hosted_jobs()), COMMIT)

    def test_source_title_accepts_only_an_exact_commit_and_optional_request_uuid(self):
        for request in ("a" * 32, "01234567-89ab-4cde-8fab-0123456789ab"):
            run = hosted_run(display_title=f"platform / {COMMIT} / request {request}")
            self.assertEqual(hosted.require_source(run, COMMIT, ("platform",)), "platform")
        for suffix in (" / request ", " / request arbitrary", " / request " + "A" * 32,
                       " / request " + "a" * 32 + " / extra", " / extra"):
            with self.subTest(suffix=suffix), self.assertRaises(ValueError):
                hosted.require_source(hosted_run(display_title=f"platform / {COMMIT}{suffix}"),
                                      COMMIT, ("platform",))

    def test_platform_lookup_reuses_valid_request_titles_without_dispatch(self):
        import local_handoff_runs

        directory = temporary(self)
        invalid = [hosted_run(id=number, display_title=f"platform / {COMMIT}{suffix}")
                   for number, suffix in enumerate(
                       (" / request ", " / request invalid", " / request " + "a" * 32 + " / extra"), 10)]

        def github(endpoint, *_options):
            run_id = int(endpoint.split("/runs/", 1)[1].split("/", 1)[0])
            return pages([item | {"run_id": run_id} for item in hosted_jobs()])

        for suffix in ("", " / request " + "a" * 32, " / request 01234567-89ab-4cde-8fab-0123456789ab"):
            valid = hosted_run(display_title=f"platform / {COMMIT}{suffix}")
            with self.subTest(suffix=suffix), \
                    patch.object(local_handoff_runs, "trusted_context", return_value="maintainer"), \
                    patch.object(local_handoff_runs, "runs", return_value=[*invalid, valid]), \
                    patch.object(handoff, "api", side_effect=github), \
                    patch.object(local_handoff_runs, "dispatch") as dispatch:
                selected = local_handoff_runs.ensure_platform(directory, COMMIT, wait=False)
            self.assertEqual(selected["id"], valid["id"])
            dispatch.assert_not_called()

    def test_successful_run_does_not_hide_missing_coverage(self):
        jobs = hosted_jobs()
        apple = "native-macos-arm64"
        cases = {
            "skipped": pages([*jobs[:-1], job(jobs[-1]["name"], conclusion="skipped")]),
            "missing": pages(jobs[:-1]),
            "latest attempt failed": pages([*jobs, job(jobs[1]["name"], 99, run_attempt=2, conclusion="failure")]),
            "duplicate": pages([*jobs, job(jobs[1]["name"], 99)]),
            "both providers": pages([*jobs, job(apple, 99)]),
            "foreign commit": pages([*jobs[:-1], job(jobs[-1]["name"], head_sha="d" * 40)]),
            "truncated pages": [{"total_count": len(jobs) + 1, "jobs": jobs}],
        }
        for name, listing in cases.items():
            with self.subTest(name), self.assertRaises(ValueError):
                verifier.platform_evidence(hosted_run(), listing, COMMIT)

    def test_stable_workers_survive_title_changes_but_not_skipped_latest_attempts(self):
        jobs = hosted_jobs()
        for item in jobs:
            item["name"] = "Renamed parent / " + item["name"].replace("A readable title", "Renamed matrix child")
        record = verifier.platform_evidence(hosted_run(), pages(jobs), COMMIT)
        self.assertEqual(set(record["jobs"]), {choices[0] for choices in hosted.PLATFORM_JOBS})
        for conclusion in ("skipped", "failure", "cancelled"):
            latest = jobs[1] | {"id": 99, "run_attempt": 2, "conclusion": conclusion, "steps": []}
            with self.subTest(conclusion), self.assertRaises(ValueError):
                verifier.platform_evidence(hosted_run(), pages([*jobs, latest]), COMMIT)
        # Human titles cannot substitute for a missing stable worker in a migrated run.
        jobs[1]["name"] = hosted.HISTORICAL_WORKERS["native-linux-arm64"][0]
        with self.assertRaises(ValueError):
            verifier.platform_evidence(hosted_run(), pages(jobs), COMMIT)

    def test_historical_coverage_preserves_its_original_names(self):
        jobs = [job(hosted.HISTORICAL_WORKERS[choices[0]][0], number)
                for number, choices in enumerate(hosted.PLATFORM_JOBS, 1)]
        jobs.append(job(hosted.HISTORICAL_WORKERS["native-macos-x64"][0], 99))
        record = verifier.platform_evidence(hosted_run(), pages(jobs), COMMIT)
        self.assertNotIn("identity", record)
        self.assertEqual(record["jobs"], {item["name"]: item["id"] for item in jobs})
        evidence = {"local_linux": list(release.LOCAL_STAGES), "hosted_platforms": record}
        verifier.check_evidence(evidence, {"local_checks": list(release.LOCAL_STAGES)}, COMMIT)
        historical = {key: value for key, value in record.items() if key != "attempts"}
        verifier.check_evidence(evidence | {"hosted_platforms": historical},
                                {"local_checks": list(release.LOCAL_STAGES)}, COMMIT)
        jobs[-1]["conclusion"] = "skipped"
        with self.assertRaises(ValueError):
            verifier.platform_evidence(hosted_run(), pages(jobs), COMMIT)

    def test_platform_approval_binds_dispatch_and_rerun_actors(self):
        verifier.platform_evidence(hosted_run(), pages(hosted_jobs()), COMMIT, expected_actor="maintainer")
        for key in ("actor", "triggering_actor"):
            for value in (None, {"login": "another"}):
                with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                    verifier.platform_evidence(hosted_run(**{key: value}), pages(hosted_jobs()), COMMIT,
                                               expected_actor="maintainer")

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
                        {"jobs": dict.fromkeys(hosted["jobs"], 99)},
                        {"identity": "invented"}, {"attempts": {}},
                        {"attempts": dict.fromkeys(hosted["jobs"], 3)}):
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
    """A partial rerun copies kept jobs and their steps into the new attempt. A step names each uploaded artifact."""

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
        self.jobs.append(job(name, len(self.jobs) + 1, run_attempt=attempt, conclusion=conclusion, steps=[]))

    def rerun(self, *names):
        """Repeat these jobs in a new attempt and copy the others, as GitHub does."""
        self.record["run_attempt"] += 1
        attempt = self.record["run_attempt"]
        for kept in [item for item in self.jobs if item["run_attempt"] == attempt - 1
                     and item["name"] not in names and hosted.worker_id(item) not in names]:
            self.jobs.append(kept | {"id": len(self.jobs) + 1, "run_attempt": attempt})
        for name in names:
            self.execute(name, attempt)

    def upload(self, producer, attempt, content=b"", **changes):
        artifact = {"id": 100 + len(self.artifacts), "name": f"{producer[1]}{attempt}", "expired": False,
                    "digest": "sha256:" + hashlib.sha256(content).hexdigest(), "size_in_bytes": len(content) or 1,
                    "workflow_run": {"id": 7, "head_sha": COMMIT}} | changes
        self.artifacts.append(artifact)
        for item in self.jobs:
            if (hosted.worker_id(item), item["run_attempt"]) == (producer[0], attempt):
                item["steps"] = [*item["steps"], {"name": f"gihon-id-{artifact['id']}-ok", "conclusion": "success"}]
        return artifact

    def forget_uploads(self):
        self.artifacts = []
        for item in self.jobs:
            item["steps"] = []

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
                        dict(workflow_run={"id": 7, "head_sha": "d" * 40}), dict(name="another"),
                        dict(name=hosted.PACKAGE[1] + "2"), dict(name=hosted.PACKAGE[1])):
            self.forget_uploads()
            self.upload(hosted.PACKAGE, 1, **changes)
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.select(hosted.PACKAGE)
        self.forget_uploads()
        self.upload(hosted.PACKAGE, 1)
        self.upload(hosted.PACKAGE, 1)
        with self.assertRaises(ValueError):
            self.select(hosted.PACKAGE)

    def test_only_the_recorded_upload_id_selects_an_artifact(self):
        package = next(item for item in self.jobs if hosted.worker_id(item) == hosted.PACKAGE[0])
        recorded, = package["steps"]
        for steps in ([], [recorded, recorded], [recorded | {"conclusion": "failure"}],
                      [recorded | {"name": "gihon-id-999-ok"}], [recorded | {"name": "gihon-id--ok"}]):
            with self.subTest(steps=steps), patch.dict(package, steps=steps), self.assertRaises(ValueError):
                self.select(hosted.PACKAGE)
        # A later artifact with a matching name does not replace the recorded one.
        self.artifacts.append(self.artifacts[0] | {"id": 999})
        self.assertEqual(self.select(hosted.PACKAGE), hosted.PACKAGE[1] + "1")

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
        patched(self, handoff, "trusted_context", return_value="maintainer")

    def draft(self, **changes):
        return handoff.staging_identity(COMMIT) | {"id": 3, "author": {"login": "maintainer"}} | changes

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
                 "size": self.bundle.stat().st_size, "digest": "sha256:" + "0" * 64,
                 "uploader": {"login": "maintainer"}}
        self.github([self.draft()], [asset])
        with self.assertRaises(release.ReleaseError):
            handoff.stage(self.directory, self.receipt, self.bundle)

    def interrupted(self, state="starter", uploader="maintainer", recorded=True):
        """Leave the asset of an interrupted upload in the draft. Return the live assets and the mutations."""
        assets = [{"id": 4, "name": self.bundle.name, "state": "starter", "size": 0, "uploader": {"login": uploader}}]
        mutations = []
        uploaded = {"id": 5, "name": self.bundle.name, "state": "uploaded", "size": self.bundle.stat().st_size,
                    "digest": "sha256:" + handoff.digest(self.bundle), "uploader": {"login": "maintainer"}}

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


class LocalRelease(unittest.TestCase):
    def setUp(self):
        self.root = temporary(self)
        self.output = self.root / "release"
        self.receipt = {"schema": 2, "kind": "local-release", "commit": COMMIT, "version": "1.0.0",
                        "baseline": "0.9.0", "native_inputs": {}, "check": {}}
        # Package content validation has its own inputs.
        patched(self, local_release, "stage_artifacts", lambda root, stage, _receipt:
                {name: local_release.inventory(root / name) for name in local_release.DIRECTORIES[stage]})
        self.private = patched(self, release, "private_artifacts")

    def stage(self, name, script):
        """Run the real stage producer with SCRIPT as its lane. Return its status and its archive."""
        checkout = self.root / name
        (checkout / "scripts").mkdir(parents=True)
        (checkout / f"scripts/local-{name}.sh").write_text(script)
        archive = checkout / "output"
        result = subprocess.run(["bash", Path(__file__).with_name("local-release-stage.sh"), name,
                                 *local_release.DIRECTORIES[name]], cwd=checkout,
                                env=os.environ | {"GIHON_OUTPUT": str(archive)}, stderr=subprocess.DEVNULL)
        return result.returncode, archive

    def gihon(self):
        archives = {}
        for name, directories in local_release.DIRECTORIES.items():
            status, archives[name] = self.stage(name, "\n".join(
                f'mkdir "$1/{directory}"; echo {directory} > "$1/{directory}/file"' for directory in directories))
            self.assertEqual(status, 0)

        def recover(_pin, names, output):
            output.mkdir()
            for name in names:
                (output / name).write_bytes(archives[name].read_bytes())

        return Mock(recover=recover)

    def test_a_stage_must_create_exactly_its_directories(self):
        for number, script in enumerate(('mkdir "$1/browser" "$1/extra"', ":", 'mkdir "$1/browser"; exit 3')):
            with self.subTest(script), patch.dict(local_release.DIRECTORIES, {f"case{number}": ("browser",)}):
                status, archive = self.stage(f"case{number}", script)
                self.assertNotEqual(status, 0)
                self.assertFalse(archive.exists())

    def test_output_appears_only_after_validation(self):
        gihon = self.gihon()
        self.private.side_effect = ValueError("private path")
        with self.assertRaises(ValueError):
            local_release.publish(gihon, "a" * 64, self.output, self.receipt)
        self.assertFalse(self.output.exists())
        self.private.side_effect = None
        local_release.publish(gihon, "a" * 64, self.output, self.receipt)
        self.assertEqual((self.output / "private/file").read_text(), "private\n")
        self.assertEqual(release.load(self.output / "receipt.json")["artifacts"]["browser"],
                         local_release.inventory(self.output / "browser"))

    def test_accepting_this_release_as_latest_baseline_still_allows_a_verified_handoff(self):
        patched(self, release, "packages", return_value=("1.0.0", {}))
        patched(self, release, "native_python_prerequisites")
        patched(self, release, "check_receipt")
        patched(self, local_release, "source", return_value=COMMIT)
        built = {role: {"version": version, "commit": "a" * 40, "sha256": digest * 64}
                 for role, version, digest in (("first", "0.8.0", "1"), ("latest", "0.9.0", "2"))}
        for name in ("native", "private", "browser"):
            (self.output / name).mkdir(parents=True)
            (self.output / name / "file").write_bytes(name.encode())
        baseline = self.output / "private/baseline.tar.gz"
        baseline.write_bytes(b"candidate")
        self.receipt |= {"native_inputs": built, "artifacts": {
            name: local_release.inventory(self.output / name) for name in ("native", "private", "browser")}}
        release.save(self.output / "receipt.json", self.receipt)
        candidate = {"version": "1.0.0", "commit": COMMIT, "sha256": hashlib.sha256(b"candidate").hexdigest()}
        index = patched(self, local_release, "native_inputs", return_value=built | {"latest": candidate})

        def read(accepted=True):
            return local_release.validate_receipt(self.output, accepted=accepted)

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


class GihonCrate(unittest.TestCase):
    def setUp(self):
        self.root = temporary(self)

    def crate(self, files=None, symlink=False):
        archive = self.root / "source.crate"
        with tarfile.open(archive, "w:gz") as package:
            for name, data in ({"Cargo.lock": b"locked dependency bytes"} if files is None else files).items():
                member = tarfile.TarInfo(f"gihon-{gihon.GIHON_CRATE_VERSION}/{name}")
                member.size = len(data)
                package.addfile(member, io.BytesIO(data))
            if symlink:
                member = tarfile.TarInfo(f"gihon-{gihon.GIHON_CRATE_VERSION}/link")
                member.type, member.linkname = tarfile.SYMTYPE, "../../escaped"
                package.addfile(member)
        return archive, hashlib.sha256(archive.read_bytes()).hexdigest()

    def test_unverified_source_never_reaches_extraction_or_the_toolchain(self):
        def download(command, **options):
            Path(command[-1]).write_bytes(b"untrusted source")

        with (patch.object(gihon, "PREPARED", self.root / "prepared"),
              patch.dict(os.environ, {"CARGO_HOME": str(self.root / "cargo")}),
              patch.object(gihon.tarfile, "open", side_effect=AssertionError("unverified archive was opened")),
              patch.object(gihon.subprocess, "run", side_effect=download) as run):
            with self.assertRaisesRegex(ValueError, "crate SHA-256 mismatch"):
                gihon.prepare_crate()
        self.assertEqual(run.call_count, 1, "unverified source reached the compiler")

    def test_pinned_source_preserves_its_lockfile(self):
        archive, checksum = self.crate()
        with patch.object(gihon, "GIHON_CRATE_SHA256", checksum):
            source = gihon.unpack_crate(archive, self.root / "unpacked")
        self.assertEqual((source / "Cargo.lock").read_bytes(), b"locked dependency bytes")

    def test_archive_must_stay_inside_its_source_tree_and_supply_a_lockfile(self):
        for files, symlink, message in (
                ({"../../escaped": b"outside"}, False, "Unsafe Gihon crate member"),
                ({"..\\..\\escaped": b"outside"}, False, "Unsafe Gihon crate member"),
                ({"C:escaped": b"outside"}, False, "Unsafe Gihon crate member"),
                (None, True, "Unsafe Gihon crate member"),
                ({}, False, "does not contain Cargo.lock")):
            with self.subTest(files=files, symlink=symlink):
                archive, checksum = self.crate(files, symlink)
                with patch.object(gihon, "GIHON_CRATE_SHA256", checksum):
                    with self.assertRaisesRegex(ValueError, message):
                        gihon.unpack_crate(archive, self.root / "unpacked")
                self.assertFalse((self.root / "escaped").exists())

    def test_consumer_settings_cannot_change_the_static_bootstrap_build(self):
        settings = {"PATH": "/tools", "CARGO_HOME": "/cache/cargo",
                    "RUSTFLAGS": "-C target-feature=-crt-static", "RUSTUP_TOOLCHAIN": "nightly",
                    "RUSTC": "other-rustc", "RUSTDOC": "other-rustdoc", "RUSTC_WRAPPER": "wrapper",
                    "RUSTC_WORKSPACE_WRAPPER": "workspace-wrapper", "RUSTC_BOOTSTRAP": "1",
                    "CARGO_INCREMENTAL": "1", "CARGO_ENCODED_RUSTFLAGS": "-Copt-level=0",
                    "CARGO_TARGET_DIR": "consumer-target", "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER": "other-cc",
                    "CARGO_PROFILE_RELEASE_OPT_LEVEL": "0", "CARGO_BUILD_RUSTFLAGS": "-Cprefer-dynamic"}
        with patch.dict(os.environ, settings, clear=True):
            for target in ("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu",
                           "x86_64-apple-darwin", "aarch64-apple-darwin", "x86_64-pc-windows-msvc"):
                with self.subTest(target=target):
                    expected = {"PATH": "/tools", "CARGO_HOME": "/cache/cargo"}
                    if target.endswith("-linux-gnu"):
                        expected["RUSTFLAGS"] = "-C target-feature=+crt-static"
                    self.assertEqual(gihon.build_environment(target), expected)

    def test_native_target_selection_never_falls_back_to_linux_x64(self):
        for system, suffix in (("Linux", "unknown-linux-gnu"), ("Darwin", "apple-darwin"),
                               ("Windows", "pc-windows-msvc")):
            for machine, architecture in (("AMD64", "x86_64"), ("x86_64", "x86_64"),
                                          ("arm64", "aarch64"), ("aarch64", "aarch64")):
                with self.subTest(system=system, machine=machine):
                    self.assertEqual(gihon.native_target(system, machine), f"{architecture}-{suffix}")
        for system, machine in (("Linux", "riscv64"), ("FreeBSD", "x86_64")):
            with self.subTest(system=system, machine=machine), self.assertRaisesRegex(ValueError, "no pinned native"):
                gihon.native_target(system, machine)

    def test_plan_transfer_requires_the_same_public_source_and_compiler(self):
        gihon.verify_request({"bootstrap": dict(gihon.BOOTSTRAP_IDENTITY)})
        for identity in (None, {}, {**gihon.BOOTSTRAP_IDENTITY, "crate_sha256": "0" * 64},
                         {**gihon.BOOTSTRAP_IDENTITY, "rust_version": "1.0.0"}):
            with self.subTest(identity=identity), self.assertRaisesRegex(ValueError, "pinned public bootstrap"):
                gihon.verify_request({"bootstrap": identity})

    def test_a_prepared_program_from_another_target_is_not_selected(self):
        prepared = self.root / "prepared"
        prepared.mkdir()
        other = "aarch64-apple-darwin" if gihon.GIHON_TARGET != "aarch64-apple-darwin" else "x86_64-unknown-linux-gnu"
        (prepared / "trust.json").write_text(json.dumps({**gihon.PREPARED_IDENTITY, "target": other,
                                                        "sha256": "0" * 64}))
        with patch.dict(os.environ, {}, clear=True), patch.object(gihon, "PREPARED", prepared):
            with self.assertRaisesRegex(ValueError, "does not match the pinned public crate and build"):
                gihon.program_selection()

    def test_verified_windows_executable_reuses_its_native_record_offline(self):
        prepared = self.root / "prepared"
        prepared.mkdir()
        program = prepared / "gihon.exe"
        program.write_bytes(b"verified native program")
        identity = {**gihon.PREPARED_IDENTITY, "target": "x86_64-pc-windows-msvc", "static": False}
        digest = hashlib.sha256(program.read_bytes()).hexdigest()
        (prepared / "trust.json").write_text(json.dumps({**identity, "sha256": digest}))
        with (patch.object(gihon, "PREPARED", prepared),
              patch.object(gihon, "PROGRAM_NAME", "gihon.exe"),
              patch.object(gihon, "PREPARED_IDENTITY", identity),
              patch.object(gihon, "crate_source", side_effect=AssertionError("unexpected download")),
              patch.object(gihon.subprocess, "run", side_effect=AssertionError("unexpected tool"))):
            record = gihon.prepare_crate()
        self.assertEqual(record["program"], str(program))
        self.assertEqual(record["sha256"], digest)

    def test_a_failed_support_check_fails_preparation_but_keeps_the_verified_build(self):
        built = self.root / "built"
        built.write_bytes(b"built program")
        with (patch.object(gihon, "PREPARED", self.root / "prepared"),
              patch.object(gihon, "build_crate", return_value=built),
              patch.object(gihon.Gihon, "require_support", side_effect=ValueError("unsupported")),
              contextlib.redirect_stdout(io.StringIO()) as output,
              contextlib.redirect_stderr(io.StringIO())):
            with self.assertRaises(SystemExit) as stopped:
                gihon.main(["--prepare-crate"])
            with patch.object(gihon, "build_crate", side_effect=AssertionError("built again")):
                record = gihon.prepare_crate()
        self.assertEqual((stopped.exception.code, output.getvalue()), (1, ""))
        self.assertEqual(record["sha256"], hashlib.sha256(b"built program").hexdigest())

    def test_verified_registry_source_survives_a_later_compiler_failure(self):
        archive, checksum = self.crate()
        cargo_home = self.root / "cargo"
        registry = cargo_home / "registry/cache/registry"
        registry.mkdir(parents=True)
        archive.replace(registry / f"gihon-{gihon.GIHON_CRATE_VERSION}.crate")
        prepared = self.root / "version/target"
        with (patch.object(gihon, "PREPARED", prepared),
              patch.object(gihon, "GIHON_CRATE_SHA256", checksum),
              patch.dict(os.environ, {"CARGO_HOME": str(cargo_home)}),
              patch.object(gihon.subprocess, "run", side_effect=FileNotFoundError("rustup"))):
            with self.assertRaisesRegex(FileNotFoundError, "rustup"):
                gihon.prepare_crate()
            registry.rename(self.root / "removed-registry")
            work = self.root / "retry"
            work.mkdir()
            source = gihon.crate_source(work)
        self.assertEqual(hashlib.sha256(source.read_bytes()).hexdigest(), checksum)

    def test_source_download_has_a_total_deadline_and_keeps_no_unverified_cache(self):
        with (patch.object(gihon, "PREPARED", self.root / "prepared"),
              patch.dict(os.environ, {"CARGO_HOME": str(self.root / "cargo")}),
              patch.object(gihon.subprocess, "run",
                           side_effect=subprocess.TimeoutExpired("download", gihon.DOWNLOAD_TIMEOUT)) as run):
            with self.assertRaisesRegex(ValueError, "source download failed"):
                gihon.prepare_crate()
        self.assertEqual(run.call_args.kwargs["timeout"], gihon.DOWNLOAD_TIMEOUT)
        self.assertFalse((self.root / "source.crate").exists())

    def test_transient_source_failure_retries_once_inside_the_download_child(self):
        archive = self.root / "download.crate"
        transient = urllib.error.HTTPError("https://registry/source", 429, "rate limited", {}, None)
        with (patch.object(sys, "argv", ["download", "https://registry/source", str(archive)]),
              patch.object(urllib.request, "urlopen", side_effect=[transient, io.BytesIO(b"source")]) as fetch):
            exec(gihon.DOWNLOAD_CRATE, {})
        self.assertEqual(fetch.call_count, 2)
        self.assertEqual(archive.read_bytes(), b"source")


class BuildHistory(unittest.TestCase):
    def setUp(self):
        self.root = temporary(self)
        self.record = self.root / "pins.json"
        (self.root / "store/manifests").mkdir(parents=True)
        (self.root / "store/checkpoints").mkdir()
        self.bases = None

    def build(self, *finished, failure=None, truncated=False):
        """Finish these (product, pin) pairs in order, as Gihon does. The last pin names the manifest."""
        def run(*, base, checkpoint_log, **_options):
            self.bases = list(base)
            with checkpoint_log.open("x") as log:
                for index, (product, pin) in enumerate(finished, 1):
                    (self.root / f"store/checkpoints/{pin}.json").write_text(
                        json.dumps({"artifacts": dict(finished[:index])}))
                    log.write(json.dumps({"product": product, "digest": pin}) + "\n")
                log.write('{"product": "la' if truncated else "")
            if failure:
                raise failure
            pin = finished[-1][1]
            (self.root / f"store/manifests/{pin}.json").touch()
            return {"digest": pin, "manifest": {"artifacts": dict(finished)}}

        return gihon_history.build_recorded(Mock(store=self.root / "store", build=run), self.record)

    def test_a_stopped_build_keeps_its_finished_products(self):
        old, first, second, new = (letter * 64 for letter in "abcd")
        self.build(("api", "0" * 64), ("contracts", old))
        for failure in (ValueError("a check failed"), KeyboardInterrupt()):
            with self.subTest(failure), self.assertRaises(type(failure)):
                self.build(("api", first), ("source", second), failure=failure, truncated=True)
            self.assertEqual(gihon_history.pins(self.record), [second, old])
        # New source pins must not discard reusable products from older source inputs.
        self.build(("api", first), ("contracts", first), ("source", new))
        self.assertEqual(self.bases, [second, old])
        self.assertEqual(gihon_history.pins(self.record), [new, second, old])
        (self.root / f"store/manifests/{new}.json").unlink()
        (self.root / f"store/checkpoints/{new}.json").unlink()
        self.build(("api", new))
        self.assertEqual(self.bases, [second, old], "deleted pins must not hide surviving reusable products")

    def test_interruption_lets_gihon_stop_its_producers(self):
        stopped = self.root / "stopped"
        child = ("import os, pathlib, signal, sys; signal.pthread_sigmask(signal.SIG_BLOCK, [signal.SIGTERM]); "
                 "os.kill(os.getppid(), signal.SIGTERM); "
                 "signal.sigtimedwait([signal.SIGTERM], 10) and pathlib.Path(sys.argv[1]).touch()")
        adapter = gihon.Gihon.__new__(gihon.Gihon)
        with self.assertRaises(SystemExit):
            adapter.launch([sys.executable, "-c", child, stopped], stdout=subprocess.PIPE)
        self.assertTrue(stopped.exists(), "Gihon was killed before it could stop its producers")


class ContractInputs(unittest.TestCase):
    def test_linux_contract_receipt_covers_root_and_nested_host_tests(self):
        files = (*release_checks.LIBRARIES, "crates/remote", "crates/bindings/src",
                 "tests/host.rs", "tests/host/transport.rs", "tests/fixtures/data",
                 "scripts/behavior-producer.sh", release_checks.NATIVE_SCRIPT, "unrelated/file")
        with patch.object(release_checks, "workspace", return_value=[release_checks.ROOT / "Cargo.toml"]), \
                patch.object(release_checks, "settings_files", return_value=()):
            inputs, command = release_checks.linux_check("contracts", files=files)
        self.assertTrue({"tests/host.rs", "tests/host/transport.rs"} <= set(inputs))
        self.assertNotIn("unrelated/file", inputs)
        self.assertEqual(command, ("bash", "scripts/behavior-producer.sh", "all"))


class Driver(unittest.TestCase):
    def setUp(self):
        quiet(self)
        self.state = temporary(self)
        self.commands = []
        self.stale = set()
        self.receipt = {"schema": 2, "commit": COMMIT, "version": "1.0.0", "baseline": "0.9.0", "manifest": "a" * 64,
                        "completed": list(release.STAGES), "archives": {"engine": {"path": "x", "sha256": "1"}}}
        patched(self, release, "STATE", self.state)
        patched(self, release, "packages", return_value=("1.0.0", {}))
        patched(self, release, "run", self.run_command)
        patched(self, release, "git", return_value=b"")
        patched(self, release, "checked_archives", return_value=self.receipt["archives"])
        patched(self, release, "private_artifacts")
        patched(self, release, "clean_pushed_main", return_value=COMMIT)
        patched(self, release, "published", return_value=None)
        self.opaque = patched(self, release, "opaque_inputs", return_value=[])
        patched(self, release_checks, "products", return_value={})
        patched(self, release, "graph", return_value=contextlib.nullcontext(Mock(plan=self.plan)))

    def run_command(self, *command, **_options):
        self.commands.append(command)
        raise OSError("connection lost")

    def plan(self, base, products):
        return {name: {"action": "build" if name in self.stale else "reuse"} for name in products}

    def test_a_stale_check_never_reaches_a_receipt_or_an_upload(self):
        for product in ("api", "registry_consumer"):
            self.stale = {product}
            with self.subTest(product):
                with self.assertRaisesRegex(release.ReleaseError, product):
                    release.record_checks(Mock(), "a" * 64, "1.0.0", "0.9.0", COMMIT, linux=False)
                self.assertFalse((self.state / "verified.json").exists())
                release.save(self.state / "verified.json", self.receipt)
                with self.assertRaisesRegex(release.ReleaseError, product):
                    release.publish("1.0.0", "0.9.0", resume=False)
                (self.state / "verified.json").unlink()
        self.assertEqual(self.commands, [])

    def test_unidentified_files_never_support_a_release(self):
        self.opaque.return_value = ["LD_PRELOAD"]
        release.save(self.state / "verified.json", self.receipt)
        source = patched(self, local_release, "source")
        for command in (lambda: release.publish("1.0.0", "0.9.0", resume=False), lambda: local_release.local("0.9.0")):
            with self.assertRaisesRegex(release.ReleaseError, "LD_PRELOAD"):
                command()
        source.assert_not_called()
        release.graph.assert_not_called()

    def test_a_receipt_covers_only_its_own_checks_and_source(self):
        complete = self.receipt | {"completed": list(release.LOCAL_STAGES)}
        for linux in (True, False):
            release.check_receipt(complete, "1.0.0", "0.9.0", COMMIT, linux=linux)
        release.check_receipt(self.receipt, "1.0.0", "0.9.0", COMMIT, linux=False)
        # A local release also needs the Linux checks.
        for receipt in (self.receipt, complete | {"commit": "d" * 40}, complete | {"baseline": "0.8.0"},
                        complete | {"manifest": "../registry"}, complete | {"archives": {}}):
            with self.subTest(receipt=receipt), self.assertRaises(release.ReleaseError):
                release.check_receipt(receipt, "1.0.0", "0.9.0", COMMIT)

    def test_publication_passes_exact_checked_archives_with_a_live_source_guard(self):
        release.save(self.state / "verified.json", self.receipt)
        upload = patched(self, registry_packages, "publish_archives")
        release.publish("1.0.0", "0.9.0", resume=False)
        self.assertEqual(upload.call_args.args, ([Path("x")], "1.0.0", COMMIT))
        self.assertEqual(upload.call_args.kwargs["state_directory"], self.state / "publications/1.0.0")
        release.private_artifacts.assert_called_once_with([Path("x")])
        guard = upload.call_args.kwargs["guard"]
        guard()
        with patch.object(release, "clean_pushed_main", return_value="d" * 40), \
                self.assertRaisesRegex(release.ReleaseError, "source changed"):
            guard()
        self.stale = {"api"}
        with self.assertRaisesRegex(release.ReleaseError, "api"):
            guard()

    def test_checks_get_pinned_sources_but_no_prebuilt_vt_or_credentials(self):
        archive, dependencies = self.state / "ghostty.tar.gz", self.state / "deps"
        archive.touch()
        dependencies.mkdir()
        inputs = {"GHOSTTY_SOURCE_ARCHIVE": str(archive), "GHOSTTY_ZIG_SYSTEM_DIR": str(dependencies),
                  "ZIG": sys.executable, "PATH": os.environ["PATH"]}
        with patch.dict(os.environ, inputs | {"TE_CI_VT": "/tmp/vt", "TE_CI_VT_MANIFEST_SHA256": "0",
                                              "CARGO_REGISTRY_TOKEN": "private"}, clear=True):
            result = release_checks.environment(8)
            self.assertEqual({name: result[name] for name in inputs}, inputs)
            self.assertFalse(result.keys() & {"TE_CI_VT", "TE_CI_VT_MANIFEST_SHA256", "CARGO_REGISTRY_TOKEN"})
            for name in ("DOCS_RS", "GHOSTTY_SOURCE_DIR"):
                with self.subTest(name), patch.dict(os.environ, {name: "1"}), self.assertRaises(ValueError):
                    release_checks.environment()


class RegistryPackages(unittest.TestCase):
    """The consumer check uses crates without a commit. Only equal contents make it valid for a release."""

    def crate(self, commit=COMMIT, source=b"source", checksum="1", other="1", mode=0o644):
        lock = "\n".join(f'[[package]]\nname = "{name}"\nversion = "1.0.0"\nchecksum = "{value}"'
                         for name, value in (("sibling", checksum), ("other", other)))
        path = temporary(self) / "engine-1.0.0.crate"
        with tarfile.open(path, "w:gz") as archive:
            for name, content in ((".cargo_vcs_info.json", json.dumps({"git": {"sha1": commit}}).encode()),
                                  ("Cargo.lock", lock.encode()), ("src/lib.rs", source)):
                entry = tarfile.TarInfo(f"engine-1.0.0/{name}")
                entry.size, entry.mode = len(content), mode
                archive.addfile(entry, io.BytesIO(content))
        return registry_packages.Crate(path, "en/gi/engine", {"name": "engine", "vers": "1.0.0", "features": {},
                                                              "cksum": registry_packages.sha256(path)})

    def test_only_the_commit_can_differ_from_the_checked_contents(self):
        old = self.crate(commit="d" * 40, checksum="2")
        checked = temporary(self)
        path = checked / old.archive.name
        registry_packages.remove_commit(old.archive, path)
        self.assertIsNone(registry_packages.crate_files(path, ())[1], "the commit record remains")
        (checked / "index.json").write_text(json.dumps(
            {old.index: old.record | {"cksum": registry_packages.sha256(path)}}))

        def compare(crate):
            registry_packages.require_same_contents(crate, checked, {"engine", "sibling"}, COMMIT)

        compare(self.crate())
        features = self.crate()
        features.record["features"] = {"new": []}
        for name, crate in (("commit", old), ("source", self.crate(source=b"changed")), ("features", features),
                            ("dependency", self.crate(other="2")), ("mode", self.crate(mode=0o755))):
            with self.subTest(name), self.assertRaises(ValueError):
                compare(crate)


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
        name = "native/sdk.tar.gz"
        for verified in ("[]", local_statement(name, digest, commit="d" * 40),
                         local_statement(name, digest, subject="0" * 64)):
            with self.subTest(verified=verified[:80]):
                self.assertNotEqual(self.install(archive, "--allow-local-origin", verified=verified), 0)
        self.assertEqual(self.install(archive, "--allow-local-origin", verified=local_statement(name, digest)), 0)


class NpmRelease(unittest.TestCase):
    """Only signed bytes of a stable release on main reach npm, and success needs those public bytes."""

    TAG, VERSION, MAIN = "v2.1.0", "2.1.0", COMMIT

    def setUp(self):
        self.archive = npm.archive_name(self.VERSION)
        self.record = {"id": 5, "tag_name": self.TAG, "draft": False, "prerelease": False}
        self.refs = {f"git/ref/tags/{self.TAG}": {"object": {"type": "tag", "sha": "b" * 40}},
                     f"git/tags/{'b' * 40}": {"object": {"type": "commit", "sha": COMMIT}}}
        self.files = {self.archive: self.package(), npm.ATTESTATION: b"{}"}
        self.statement = {}
        self.metadata = {"dist-tags": {"latest": "2.0.0"}, "versions": {}}
        self.public = self.files[self.archive]
        patched(self, npm, "api", self.api)
        patched(self, npm, "gh", self.download)
        patched(self, npm, "fetch", lambda url, _limit: self.public if url == npm.tarball_url(self.VERSION)
                else json.dumps(self.metadata).encode())
        patched(self, verifier.subprocess, "run", self.attestation)

    def package(self, **changes):
        metadata = {"name": npm.PACKAGE, "version": self.VERSION, "publishConfig": {"access": "public"},
                    "repository": {"type": "git", "url": "https://github.com/reyamira/terminal-engine.git"}} | changes
        content = json.dumps(metadata).encode()
        stream = io.BytesIO()
        with tarfile.open(fileobj=stream, mode="w:gz") as archive:
            entry = tarfile.TarInfo("package/package.json")
            entry.size = len(content)
            archive.addfile(entry, io.BytesIO(content))
        return stream.getvalue()

    def api(self, url):
        path = url.removeprefix(handoff.endpoint(""))
        if path.startswith("releases/5/assets"):
            return [{"id": name, "name": name, "state": "uploaded", "size": len(content),
                     "digest": "sha256:" + hashlib.sha256(content).hexdigest()} for name, content in self.files.items()]
        return {f"releases/tags/{self.TAG}": self.record, **self.refs}[path]

    def download(self, _command, url, *_options, output):
        output.write(self.files[url.rpartition("/")[2]])
        output.flush()

    def attestation(self, command, **_options):
        """Replace only the signature service. The real verifier judges its statement."""
        self.assertIn(verifier.WORKFLOW, command)
        self.assertEqual(command.count(COMMIT), 2, "the signer and the source must be the release commit")
        signed = self.statement.get("signed", self.public)
        changes = {name: value for name, value in self.statement.items() if name != "signed"}
        statement = local_statement("browser/" + self.archive, hashlib.sha256(signed).hexdigest(), **changes)
        return subprocess.CompletedProcess(command, 0, stdout=statement)

    def select(self):
        return npm.select(self.TAG, self.MAIN, temporary(self) / "package")

    def publish(self):
        self.metadata = {"dist-tags": {"latest": self.VERSION}, "versions": {self.VERSION: {"dist": {
            "integrity": npm.integrity(self.files[self.archive]), "tarball": npm.tarball_url(self.VERSION)}}}}

    def confirm(self):
        content = self.files[self.archive]
        npm.confirm(self.VERSION, hashlib.sha256(content).hexdigest(), npm.integrity(content))

    def test_selects_signed_bytes_and_never_repeats_a_publication(self):
        selected = self.select()
        self.assertEqual((selected["publish"], selected["commit"]), ("true", COMMIT))
        self.assertEqual(selected["sha256"], hashlib.sha256(self.files[self.archive]).hexdigest())
        self.publish()
        self.assertEqual(self.select()["publish"], "false")

    def test_rejects_releases_that_npm_must_not_receive(self):
        def other_bytes_on_npm():
            self.publish()
            self.metadata["versions"][self.VERSION]["dist"]["integrity"] = "sha512-other"

        for name, change, message in (
                ("prerelease", lambda: self.record.update(prerelease=True), "not a published stable"),
                ("draft", lambda: self.record.update(draft=True), "not a published stable"),
                ("commit differs from approved main",
                 lambda: self.refs[f"git/tags/{'b' * 40}"]["object"].update(sha="d" * 40), "(?i)commit"),
                ("unsigned release", lambda: self.files.pop(npm.ATTESTATION), "exactly one asset"),
                ("missing package", lambda: self.files.pop(self.archive), "exactly one asset"),
                ("changed bytes", lambda: self.files.update({self.archive: self.package(description="x")}), "bind"),
                ("signature of another commit", lambda: self.statement.update(commit="d" * 40), "source differs"),
                ("signature of other bytes", lambda: self.statement.update(signed=b"other"), "bind"),
                ("newer latest", lambda: self.metadata["dist-tags"].update(latest="2.1.1"), "newer version"),
                ("same version with other bytes", other_bytes_on_npm, "already has a different")):
            with self.subTest(name):
                self.setUp()
                change()
                with self.assertRaisesRegex(ValueError, message):
                    self.select()
        for tag in ("v2.1.0-rc.1", "2.1.0", "v2.1", "v2.1.0/../v2.0.0"):
            with self.subTest(tag), self.assertRaises(ValueError):
                npm.select(tag, self.MAIN, temporary(self) / "package")

    def test_package_identity_cannot_redirect_the_publication(self):
        path = temporary(self) / "package.tgz"
        for changes in (dict(name="@reyamira/other"), dict(version="2.1.1"), dict(private=True),
                        dict(publishConfig={"access": "public", "registry": "https://example.com/"}),
                        dict(publishConfig={"access": "public", "tag": "next"}),
                        dict(repository={"type": "git", "url": "git+https://github.com/fork/terminal-engine.git"})):
            path.write_bytes(self.package(**changes))
            with self.subTest(changes), self.assertRaises(ValueError):
                npm.require_identity(path, self.VERSION)

    def test_confirmation_waits_for_npm_but_not_for_wrong_bytes(self):
        quiet(self)
        clock = patched(self, npm, "time")
        clock.monotonic.side_effect = lambda: npm.POLL_SECONDS * clock.sleep.call_count
        clock.sleep.side_effect = lambda _seconds: self.publish()
        self.confirm()
        self.assertEqual(clock.sleep.call_count, 1)

        self.public = self.package(description="changed")
        with self.assertRaisesRegex(ValueError, "differs"):
            self.confirm()
        self.assertEqual(clock.sleep.call_count, 1)

        self.metadata["dist-tags"]["latest"] = "2.0.0"
        clock.sleep.side_effect = None
        with self.assertRaisesRegex(ValueError, "within 15 minutes: latest is still 2.0.0"):
            self.confirm()


class CheckoutVersions(unittest.TestCase):
    def setUp(self):
        root = temporary(self)
        patched(self, release_versions, "ROOT", root)
        self.documents = {
            "README.md": 'Registry examples and release links below use published version `2.0.0`.\n'
                         'All eight workspace packages target `2.0.1`.\n'
                         'terminal-engine = { version = "=2.0.0" }\n'
                         '[Release](https://github.com/reyamira/terminal-engine/blob/v2.0.0/docs/embedding.md)\n'
                         '[Historical](https://github.com/reyamira/terminal-engine/blob/v1.7.0/docs/node.md)\n',
            "docs/distribution.md": 'All eight workspace packages target `2.0.1`, with exact local dependency versions.\n'
                                    'python3 scripts/release.py prepare 1.7.0\n'
                                    'python3 scripts/release.py publish 1.7.0 1.6.0\n'
                                    'python3 scripts/release.py verify 1.7.0\n'
                                    'terminal-engine-node-1.7.0-x86_64-unknown-linux-gnu.tgz\n',
            "docs/rendering.md": 'The engine uses `terminal-engine-glyphon` 2.0.1, based on glyphon 0.12.\n',
            "crates/native/libghostty-vt/README.md": 'This is `terminal-engine-vt` 2.0.1, derived from `libghostty-vt` 0.2.1.\n'
                'libghostty-vt = { package = "terminal-engine-vt", path = "/checkout", version = "=2.0.1" }\n',
            "crates/native/libghostty-vt-sys/README.md": 'Package `terminal-engine-vt-sys` 2.0.1 uses a separate identity.\n'
                'terminal-engine-vt-sys = { version = "=2.0.0" }\n',
            "docs/embedding.md": 'The registry examples use published version `2.0.0`.\n'
                                 'terminal-engine = { version = "=2.0.0", default-features = false }\n',
            "docs/remote.md": 'The registry pins below use published version `2.0.0`.\n'
                              'terminal-engine = "=2.0.0"\nterminal-engine-remote = "=2.0.0"\n',
        }
        for relative, text in self.documents.items():
            path = root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        self.root = root

    def test_preparation_preserves_published_and_historical_examples(self):
        for version in ("2.1.0-rc.1", "2.1.0"):
            with self.subTest(version=version):
                updates = release_versions.checkout_documentation(version)
                for path, text in updates.items():
                    original = self.documents[path.relative_to(self.root).as_posix()]
                    self.assertEqual(text, original.replace("2.0.1", version))
                    path.write_text(text)
                self.assertEqual(release_versions.checkout_documentation(version), updates)

    def test_published_promotion_keeps_checkout_pins_and_historical_examples(self):
        updates = release_versions.checkout_documentation("2.1.0")
        release_versions.published_documentation("2.0.1", updates)
        for relative, original in self.documents.items():
            expected = original.replace("2.0.1", "2.1.0")
            if relative != "docs/distribution.md":
                expected = expected.replace("2.0.0", "2.0.1")
            path = self.root / relative
            self.assertEqual(updates[path], expected)
            path.write_text(updates[path])
        for path, text in release_versions.published_documentation("2.0.1").items():
            self.assertEqual(text, updates[path])

    def test_candidate_cannot_become_the_public_install_version(self):
        with self.assertRaisesRegex(ValueError, "stable published version"):
            release_versions.published_documentation("2.1.0-rc.1")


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
