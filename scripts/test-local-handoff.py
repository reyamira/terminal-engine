#!/usr/bin/env python3
"""Fast contracts for dispatch replay, exact approval and private baseline retention."""

import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
import local_handoff as handoff
import local_handoff_runs as runs
import local_native_inputs as baselines
import local_release
from local_release_state import save
from release import ReleaseError

COMMIT = "a" * 40
ACTOR = "maintainer"


def hosted(**changes):
    return {"id": 7, "run_attempt": 1, "path": runs.CI_WORKFLOW, "event": "workflow_dispatch",
            "head_branch": "main", "head_sha": COMMIT, "head_repository": {"full_name": baselines.REPOSITORY},
            "actor": {"login": ACTOR}, "triggering_actor": {"login": ACTOR},
            "status": "completed", "conclusion": "success", **changes}


class DispatchRecovery(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.state = Path(temporary.name) / "dispatch.json"
        self.inputs = {"mode": "platform"}
        self.context = patch.object(runs, "trusted_context", return_value=ACTOR)
        self.context.start()
        self.addCleanup(self.context.stop)

    def test_lost_response_recovers_one_dispatch_and_refuses_changed_approval(self):
        remote = []

        def dispatch(*_args):
            request = json.loads(self.state.read_text())["request_id"]
            remote.append(hosted(display_title=f"platform / {COMMIT} / request {request}"))
            raise OSError("connection lost after acceptance")

        with patch.object(runs, "runs", side_effect=lambda *_args: remote.copy()), \
                patch.object(handoff, "gh", side_effect=dispatch) as send:
            with self.assertRaises(OSError):
                runs.dispatch(self.state, COMMIT, runs.CI_WORKFLOW, self.inputs, ACTOR)
            result = runs.dispatch(self.state, COMMIT, runs.CI_WORKFLOW, self.inputs, ACTOR)
            self.assertEqual(result["id"], 7)
            self.assertEqual(send.call_count, 1)
            with self.assertRaises(ReleaseError):
                runs.dispatch(self.state, COMMIT, runs.CI_WORKFLOW, {"mode": "full"}, ACTOR)
            self.assertEqual(send.call_count, 1)

    def test_uncertain_dispatch_is_not_submitted_again(self):
        save(self.state, {"schema": 1, "commit": COMMIT, "workflow": runs.CI_WORKFLOW, "actor": ACTOR,
                          "inputs": self.inputs, "request_id": "one", "phase": "dispatching"})
        with patch.object(runs, "runs", return_value=[]), patch.object(handoff, "gh") as send:
            with self.assertRaises(runs.DispatchPending):
                runs.dispatch(self.state, COMMIT, runs.CI_WORKFLOW, self.inputs, ACTOR, wait=False)
            send.assert_not_called()

    def test_authenticated_run_must_keep_original_and_triggering_actor(self):
        for changes in ({"actor": {"login": "other"}}, {"triggering_actor": {"login": "other"}},
                        {"head_sha": "b" * 40}, {"run_attempt": 0}, {"head_branch": "feature"}):
            with self.subTest(changes=changes), self.assertRaises(ReleaseError):
                runs.require_run(hosted(**changes), COMMIT, runs.CI_WORKFLOW, ACTOR)

    def test_reuse_checks_real_coverage_and_requested_intel_without_dispatch(self):
        record = hosted()
        with patch.object(runs, "runs", return_value=[record]), patch.object(handoff, "api", return_value=[]), \
                patch("verify_local_release.platform_evidence", return_value={"jobs": {"native-macos-x64": 9}}), \
                patch.object(runs, "dispatch") as send:
            result = runs.ensure_platform(self.state.parent, COMMIT, intel_macos=True, wait=False)
            self.assertEqual(result["id"], record["id"])
            send.assert_not_called()

    def test_signing_rejects_unapproved_bytes_before_transit_or_dispatch(self):
        bundle = self.state.parent / "bundle"
        bundle.write_bytes(b"approved bytes")
        with patch.object(handoff, "stage") as transit, patch.object(runs, "dispatch") as dispatch:
            with self.assertRaises(ReleaseError):
                runs.ensure_signing(self.state.parent, {"commit": COMMIT}, bundle, 7, "0" * 64)
            transit.assert_not_called()
            dispatch.assert_not_called()

    def test_explicit_resume_recovers_a_lost_rerun_response_without_another_attempt(self):
        failed = hosted(conclusion="failure")
        retried = hosted(run_attempt=2, status="queued", conclusion=None)
        retry_state = self.state.with_name("retry.json")
        with patch.object(handoff, "api", return_value=failed), \
                patch.object(handoff, "gh", side_effect=OSError("lost rerun response")) as send:
            with self.assertRaises(OSError):
                runs.rerun_failed(failed, retry_state, COMMIT, runs.CI_WORKFLOW, ACTOR)
            self.assertEqual(send.call_count, 1)
        with patch.object(handoff, "api", return_value=retried), patch.object(handoff, "gh") as send:
            self.assertEqual(runs.rerun_failed(failed, retry_state, COMMIT, runs.CI_WORKFLOW, ACTOR), retried)
            send.assert_not_called()

    def test_changed_attempt_is_not_rerun_from_stale_evidence(self):
        failed = hosted(conclusion="failure")
        with patch.object(handoff, "api", return_value=failed | {"run_attempt": 2}), \
                patch.object(handoff, "gh") as mutate:
            with self.assertRaises(ReleaseError):
                runs.rerun_failed(failed, self.state.with_name("retry.json"), COMMIT, runs.CI_WORKFLOW, ACTOR)
            mutate.assert_not_called()


class SignedRetrieval(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        artifacts = {}
        for area in ("native", "browser"):
            path = self.directory / area / "package.bin"
            path.parent.mkdir()
            path.write_bytes(area.encode())
            artifacts[area] = {path.name: handoff.digest(path)}
        (self.directory / "handoff").mkdir()
        self.receipt = {"commit": COMMIT, "version": "1.9.0", "artifacts": artifacts,
                        "check": {"completed": []}}
        self.bundle = handoff.bundle(self.directory, self.receipt)
        self.record = {"commit": COMMIT, "bundle_sha256": handoff.digest(self.bundle), "actor": ACTOR, "asset_id": 3}
        save(self.directory / "handoff/stage.json", self.record)
        self.run = hosted(path=handoff.WORKFLOW)
        self.predicate = {"release_evidence": {}, "signing_run": {"id": 7, "attempt": 1},
                          "approval": {"method": "workflow_dispatch", "actor": ACTOR, "asset_id": "3",
                                       "bundle_sha256": handoff.digest(self.bundle)}}
        self.artifact = {"id": 11, "name": f"signed-local-release-{COMMIT}-1", "expired": False,
                         "workflow_run": {"id": 7, "head_sha": COMMIT}}
        self.output = self.directory / "signed"

    def remote(self, path, *_args):
        if path.endswith("/7"):
            return self.run
        if "/artifacts?" in path:
            return [{"artifacts": [self.artifact]}]
        raise AssertionError(path)

    def download(self, _artifact, destination, _producer):
        destination.mkdir()
        (destination / "attestation.jsonl").write_text("offline signature")

    def test_retrieval_reuses_local_bytes_and_cached_signature_survives_artifact_expiry(self):
        with patch.object(handoff, "trusted_context", return_value=ACTOR), \
                patch.object(handoff, "api", side_effect=self.remote), \
                patch("hosted_release.download", side_effect=self.download) as download, \
                patch("verify_local_release.verify_signed", return_value=self.predicate):
            self.assertEqual(handoff.fetch(self.directory, self.receipt, self.bundle, 7, self.output), self.predicate)
            for area in ("native", "browser"):
                self.assertEqual((self.output / area / "package.bin").read_bytes(), area.encode())
            self.assertEqual((self.output / self.bundle.name).read_bytes(), self.bundle.read_bytes())
            self.artifact["expired"] = True
            self.record = json.loads((self.directory / "handoff/stage.json").read_text())
            self.record["deleted"] = True
            save(self.directory / "handoff/stage.json", self.record)
            handoff.fetch(self.directory, self.receipt, self.bundle, 7, self.output)
            self.assertEqual(download.call_count, 1)

    def test_signed_result_survives_a_lost_workflow_completion(self):
        self.run["conclusion"] = "failure"
        with patch.object(handoff, "trusted_context", return_value=ACTOR), \
                patch.object(handoff, "api", side_effect=self.remote), \
                patch("hosted_release.download", side_effect=self.download), \
                patch("verify_local_release.verify_signed", return_value=self.predicate):
            self.assertEqual(handoff.fetch(self.directory, self.receipt, self.bundle, 7, self.output), self.predicate)

    def test_wrong_signed_approval_or_attempt_never_becomes_the_offline_release(self):
        for field, value in (("signing_run", {"id": 7, "attempt": 2}),
                             ("approval", self.predicate["approval"] | {"asset_id": "4"})):
            with self.subTest(field=field), patch.object(handoff, "trusted_context", return_value=ACTOR), \
                    patch.object(handoff, "api", side_effect=self.remote), \
                    patch("hosted_release.download", side_effect=self.download), \
                    patch("verify_local_release.verify_signed", return_value=self.predicate | {field: value}):
                with self.assertRaises(ReleaseError):
                    handoff.fetch(self.directory, self.receipt, self.bundle, 7, self.output)
                self.assertFalse(self.output.exists())

    def test_moved_candidate_cleanup_checks_the_signature_asset_and_current_actor_before_deletion(self):
        self.output.mkdir()
        saved = self.record | {"release_id": 4, "verified_run": 7, "verified_attempt": 1,
                               "verified_output": str(self.output)}
        save(self.directory / "handoff/stage.json", saved)
        draft = handoff.staging_identity(COMMIT) | {"id": 4, "author": {"login": ACTOR}}
        with patch.object(local_release, "source", return_value="b" * 40), \
                patch.object(handoff, "trusted_context", return_value=ACTOR) as context, \
                patch("verify_local_release.verify_signed", return_value=self.predicate), \
                patch.object(handoff, "find_draft", return_value=draft), \
                patch.object(handoff, "refuse_existing_tag"), \
                patch.object(handoff, "api", return_value=[{"id": 3}]), \
                patch.object(handoff, "validate_asset"), patch.object(handoff, "gh") as mutate:
            result = handoff.cleanup(self.directory, self.receipt, self.bundle, allow_moved=True)
            self.assertTrue(result["deleted"])
            context.assert_called_once_with("b" * 40)
            mutate.assert_called_once_with("api", handoff.endpoint("releases/4"), "--method", "DELETE")


class PrivateBaselineRetention(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.index = self.root / "private/stable-baselines.json"
        self.index.parent.mkdir()
        first = self.archive("1.7.0", "b" * 40, b"first")
        latest = self.archive("1.8.0", "c" * 40, b"latest")
        save(self.index, {"schema": 1, "repository": baselines.REPOSITORY,
                          "targets": {baselines.TARGET: {"first": first, "latest": latest}, "other": {"keep": True}}})
        self.directory = self.root / "candidate"
        (self.directory / "private").mkdir(parents=True)
        self.candidate = self.directory / "private/baseline.tar.gz"
        self.candidate.write_bytes(b"tested private clients")
        digest = baselines.sha256(self.candidate)
        self.receipt = {"commit": COMMIT, "version": "1.9.0", "native_inputs": baselines.fingerprint(self.index),
                        "artifacts": {"private": {"baseline.tar.gz": digest},
                                      "native": {"release-manifest.json": "d" * 64}}}
        self.validation = patch.object(local_release, "validate_receipt", side_effect=lambda *_a, **_kw: self.receipt)
        self.output = patch.object(baselines, "validate_output", side_effect=lambda *_a, **_kw: {
            "sha256": self.receipt["artifacts"]["private"]["baseline.tar.gz"],
            "version": self.receipt["version"], "commit": self.receipt["commit"]})
        self.validation.start()
        self.output.start()
        self.addCleanup(self.validation.stop)
        self.addCleanup(self.output.stop)

    def archive(self, version, commit, content):
        archive = self.index.parent / (version + ".tar.gz")
        archive.write_bytes(content)
        digest = hashlib.sha256(content).hexdigest()
        sidecar = archive.with_name(archive.name + ".sha256")
        sidecar.write_text(f"{digest}  {archive.name}\n")
        return {"version": version, "commit": commit, "sha256": digest,
                "archive": archive.name, "sidecar": sidecar.name}

    def test_retention_survives_candidate_deletion_and_resume_preserves_first(self):
        first = json.loads(self.index.read_text())["targets"][baselines.TARGET]["first"]
        result = baselines.accept_release(self.directory, self.receipt, self.index)
        repeated = baselines.accept_release(self.directory, self.receipt, self.index)
        self.assertEqual(result, repeated)
        self.candidate.unlink()
        record = json.loads(self.index.read_text())
        self.assertEqual(record["targets"][baselines.TARGET]["first"], first)
        self.assertEqual(record["targets"]["other"], {"keep": True})
        self.assertEqual(baselines.fingerprint(self.index)["latest"]["sha256"], result["sha256"])
        self.assertEqual(Path(result["archive"]).stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.index.parent.stat().st_mode & 0o777, 0o700)

    def test_crash_before_index_commit_keeps_old_selection_and_reuses_retained_bytes(self):
        before = baselines.fingerprint(self.index)
        original_save = baselines.save

        def crash(path, value):
            if path == self.index:
                raise OSError("index commit interrupted")
            original_save(path, value)

        with patch.object(baselines, "save", side_effect=crash):
            with self.assertRaises(OSError):
                baselines.accept_release(self.directory, self.receipt, self.index)
        self.assertEqual(baselines.fingerprint(self.index), before)
        result = baselines.accept_release(self.directory, self.receipt, self.index)
        self.assertEqual(baselines.fingerprint(self.index)["latest"]["sha256"], result["sha256"])

    def test_unrelated_accepted_baseline_change_blocks_advancement(self):
        record = json.loads(self.index.read_text())
        record["targets"][baselines.TARGET]["latest"] = self.archive("1.8.1", "e" * 40, b"someone else")
        save(self.index, record)
        with self.assertRaises(ValueError):
            baselines.accept_release(self.directory, self.receipt, self.index)
        self.assertEqual(baselines.fingerprint(self.index)["latest"]["version"], "1.8.1")


from local_recovery_tests import NativeBaselineIdentity, ReceiptRecovery, TransitAbandonment


if __name__ == "__main__":
    unittest.main()
