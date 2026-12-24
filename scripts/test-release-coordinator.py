#!/usr/bin/env python3
"""Fast data-integrity and replay-safety tests for durable releases; no network or builds."""

import argparse
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import release
import release_coordinator as coordinator
import local_handoff
import local_handoff_runs
import next_version
import npm_release
import release_publication


class CandidateIntegrity(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.directory = self.root / "1.2.3"
        self.directory.mkdir(mode=0o700)
        self.candidate = self.directory / "candidate"
        self.candidate.mkdir()
        for area in ("native", "browser", "private"):
            (self.candidate / area).mkdir()
            (self.candidate / area / "payload").write_bytes(area.encode())
        (self.candidate / "receipt.json").write_text("{}\n")
        self.bundle = self.candidate / "bundle.tar.gz"
        self.bundle.write_bytes(b"public-only-bundle")
        self.record = {"schema": 1, "kind": "release-coordinator", "repository": release.REPOSITORY,
                       "version": "1.2.3", "commit": "a" * 40, "baseline": "1.1.0", "actor": "maintainer",
                       "directory": str(self.candidate), "status": "preparing"}

    def freeze(self):
        source = self.root / "engine-1.2.3.crate"
        with tarfile.open(source, "w:gz") as archive:
            for name, content in {
                "Cargo.toml": '[package]\nname = "engine"\nversion = "1.2.3"\n',
                ".cargo_vcs_info.json": json.dumps({"git": {"sha1": "a" * 40}}),
            }.items():
                data = content.encode()
                member = tarfile.TarInfo("engine-1.2.3/" + name)
                member.size = len(data)
                archive.addfile(member, io.BytesIO(data))
        receipt = {"version": "1.2.3", "commit": "a" * 40,
                   "artifacts": {area: {"payload": release.digest_file(self.candidate / area / "payload")}
                                 for area in ("native", "browser", "private")},
                   "check": {"archives": {"engine": {"path": str(source), "sha256": release.digest_file(source)}}}}
        frozen = {"bundle": str(self.bundle), "bundle_sha256": release.digest_file(self.bundle),
                  "manifest_sha256": "b" * 64}
        coordinator.freeze_candidate(self.directory, self.record, receipt, frozen)
        return receipt, frozen

    def test_durable_crates_survive_original_archive_removal(self):
        receipt, _ = self.freeze()
        Path(receipt["check"]["archives"]["engine"]["path"]).unlink()
        coordinator.verify_frozen(self.record)
        self.assertEqual(coordinator.load_state(self.directory, "1.2.3"), self.record)

    def test_modified_candidate_cannot_reuse_approval(self):
        self.freeze()
        self.record["approval"] = {"actor": "maintainer", "commit": "a" * 40,
                                   "bundle_sha256": self.record["frozen"]["bundle_sha256"],
                                   "candidate_sha256": self.record["candidate_sha256"]}
        self.record["frozen"]["manifest_sha256"] = "c" * 64
        self.record["candidate_sha256"] = coordinator.canonical_digest(self.record["frozen"])
        with self.assertRaisesRegex(release.ReleaseError, "Saved approval"):
            coordinator.approve(self.directory, self.record)

    def test_changed_private_baseline_blocks_resume(self):
        self.freeze()
        (self.candidate / "private/payload").write_bytes(b"other private clients")
        with self.assertRaisesRegex(release.ReleaseError, "Frozen private"):
            coordinator.verify_frozen(self.record)

    def test_changed_bundle_blocks_resume(self):
        self.freeze()
        self.bundle.write_bytes(b"different bundle")
        with self.assertRaisesRegex(release.ReleaseError, "Frozen public"):
            coordinator.verify_frozen(self.record)

    def test_other_identity_cannot_replace_frozen_version(self):
        receipt, frozen = self.freeze()
        changed = dict(frozen, manifest_sha256="d" * 64)
        with self.assertRaisesRegex(release.ReleaseError, "different frozen"):
            coordinator.freeze_candidate(self.directory, self.record, receipt, changed)

    def test_corrupt_durable_identity_is_rejected(self):
        self.freeze()
        self.record["frozen"]["bundle_sha256"] = "e" * 64
        coordinator.store(self.directory, self.record)
        with self.assertRaisesRegex(release.ReleaseError, "identity changed"):
            coordinator.load_state(self.directory, "1.2.3")

    def test_same_version_coordinators_cannot_overlap(self):
        with coordinator.candidate_lock(self.directory):
            with self.assertRaisesRegex(release.ReleaseError, "Another release coordinator"):
                with coordinator.candidate_lock(self.directory):
                    self.fail("a second coordinator acquired the version lock")

    def test_moved_main_only_reconciles(self):
        coordinator.store(self.directory, self.record)
        args = argparse.Namespace(command="resume", version="1.2.3", approve_sha256=None, read_only=False)
        # A changed remote tip is an external event, not a publication simulation.
        with patch.dict("os.environ", {"TE_SHIP_STATE_ROOT": str(self.root)}), \
             patch.object(release, "clean_pushed_main", return_value="f" * 40), \
             contextlib.redirect_stdout(io.StringIO()) as output:
            coordinator.execute(args)
        result = json.loads(output.getvalue())
        self.assertTrue(result["read_only"])
        self.assertEqual(coordinator.load_state(self.directory, "1.2.3"), self.record)

    def test_resume_cannot_create_candidate_or_release_intent(self):
        args = argparse.Namespace(command="resume", version="1.2.4", approve_sha256=None, read_only=False)
        with patch.dict("os.environ", {"TE_SHIP_STATE_ROOT": str(self.root)}):
            with self.assertRaisesRegex(release.ReleaseError, "No durable release"):
                coordinator.execute(args)
        parser = argparse.ArgumentParser()
        coordinator.add_commands(parser.add_subparsers(dest="command"), release.version_argument)
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            parser.parse_args(["resume", "1.2.3", "--approve-commit", "a" * 40])

    def test_asset_filename_collision_cannot_drop_public_bytes(self):
        signed = self.root / "signed"
        for area in ("native", "browser"):
            (signed / area).mkdir(parents=True)
            (signed / area / "same-name").write_bytes(area.encode())
        with self.assertRaisesRegex(release.ReleaseError, "collide"):
            coordinator.signed_assets(signed)

    def test_ambiguous_publication_intent_forbids_abandonment(self):
        (self.directory / "registries").mkdir()
        with self.assertRaisesRegex(release.ReleaseError, "Publication may have started"):
            coordinator.abandon_candidate(self.directory, self.directory, self.record, self.record["commit"])

    def test_superseded_attempt_keeps_its_original_evidence_paths(self):
        self.freeze()
        successor = "attempts/" + "b" * 32
        (self.directory / successor).mkdir(parents=True)
        release.save(self.directory / "active.json", {"schema": 1, "attempt": successor})
        self.assertEqual(coordinator.active_directory(self.directory), self.directory / successor)
        coordinator.verify_frozen(self.record)

    def test_active_attempt_cannot_escape_version_lock(self):
        release.save(self.directory / "active.json", {"schema": 1, "attempt": "../other-version"})
        with self.assertRaisesRegex(release.ReleaseError, "Invalid active"):
            coordinator.active_directory(self.directory)

    def test_receipt_uses_durable_crates_after_target_cleanup(self):
        receipt, _ = self.freeze()
        Path(receipt["check"]["archives"]["engine"]["path"]).unlink()
        checked = {**receipt["check"], "schema": 2, "commit": self.record["commit"], "version": "1.2.3",
                   "baseline": "1.1.0", "manifest": "b" * 64, "completed": list(release.LOCAL_STAGES)}
        manifests = {self.root / "Cargo.toml": {"package": {"name": "engine"}}}
        with patch.object(release, "packages", return_value=("1.2.3", manifests)):
            result = release.check_receipt(checked, "1.2.3", "1.1.0", self.record["commit"],
                                           archives=self.record["frozen"]["crates"])
            self.assertEqual(result, self.record["frozen"]["crates"])
            changed = {"engine": {**result["engine"], "sha256": "f" * 64}}
            with self.assertRaisesRegex(release.ReleaseError, "digest differs"):
                release.check_receipt(checked, "1.2.3", "1.1.0", self.record["commit"], archives=changed)

    @contextlib.contextmanager
    def abandon_environment(self, cleanup):
        manifests = {self.root / "Cargo.toml": {"package": {"name": "engine"}}}
        with contextlib.ExitStack() as stack:
            stack.enter_context(patch.object(release, "clean_pushed_main", return_value="f" * 40))
            stack.enter_context(patch.object(coordinator, "current_actor", return_value="maintainer"))
            stack.enter_context(patch.object(release, "packages", return_value=("1.2.3", manifests)))
            stack.enter_context(patch.object(release, "published", return_value=None))
            stack.enter_context(patch.object(release_publication, "tag_commit", return_value=None))
            stack.enter_context(patch.object(release_publication, "releases", return_value=None))
            stack.enter_context(patch.object(npm_release, "registry_metadata", return_value={"versions": {}}))
            transit = stack.enter_context(patch.object(local_handoff, "abandon_transit", side_effect=cleanup))
            stack.enter_context(contextlib.redirect_stdout(io.StringIO()))
            yield transit

    def test_unsigned_transit_can_abandon_after_main_moves(self):
        self.freeze()
        handoff = self.candidate / "handoff"
        handoff.mkdir()
        release.save(handoff / "stage.json", {"commit": self.record["commit"], "verified_run": None})
        with self.abandon_environment(lambda *args, **kwargs: {"deleted": True}) as transit:
            coordinator.abandon_candidate(self.directory, self.directory, self.record, self.record["commit"])
        self.assertTrue(transit.call_args.kwargs["allow_moved"])
        self.assertEqual(self.record["status"], "abandoned")
        self.assertNotEqual(coordinator.active_directory(self.directory), self.directory)
        coordinator.verify_frozen(self.record)

    def test_active_unsigned_signer_preserves_candidate(self):
        self.freeze()
        handoff = self.candidate / "handoff"
        handoff.mkdir()
        release.save(handoff / "stage.json", {"commit": self.record["commit"], "verified_run": None})
        with self.abandon_environment(release.ReleaseError("Signing is active")):
            with self.assertRaisesRegex(release.ReleaseError, "Signing is active"):
                coordinator.abandon_candidate(self.directory, self.directory, self.record, self.record["commit"])
        self.assertEqual(self.record["status"], "frozen")
        self.assertEqual(coordinator.active_directory(self.directory), self.directory)

    def failed_npm_run(self):
        return {"id": 23, "run_attempt": 1, "status": "completed", "conclusion": "failure",
                "path": ".github/workflows/publish-npm.yml", "event": "workflow_dispatch", "head_branch": "main",
                "head_sha": self.record["commit"], "head_repository": {"full_name": release.REPOSITORY},
                "actor": {"login": "maintainer"}, "triggering_actor": {"login": "maintainer"}}

    @contextlib.contextmanager
    def npm_environment(self, state, mutation, observations=None):
        identity = {"sha256": "a" * 64, "integrity": "sha512-test"}
        jobs = [{"name": "Publish the exact verified bytes", "status": "completed", "conclusion": "failure",
                 "steps": [{"name": "Publish through the official npm trusted publisher",
                            "status": "completed", "conclusion": mutation}]}]
        retried = []

        def rerun(run, state_path, *args, guard, **kwargs):
            guard()
            retried.append(state_path.name)
            return {**run, "run_attempt": 2, "status": "in_progress", "conclusion": None}

        with contextlib.ExitStack() as stack:
            stack.enter_context(patch.object(coordinator, "require_current_candidate"))
            stack.enter_context(patch.object(coordinator, "npm_identity", return_value=identity))
            stack.enter_context(patch.object(npm_release, "publication_state",
                                             side_effect=observations if observations else None, return_value=state))
            stack.enter_context(patch.object(npm_release, "verify"))
            stack.enter_context(patch.object(local_handoff, "api", side_effect=lambda endpoint, *args:
                                             [{"total_count": len(jobs), "jobs": jobs}] if "/jobs?" in endpoint else self.failed_npm_run()))
            dispatch = stack.enter_context(patch.object(local_handoff_runs, "dispatch", return_value=self.failed_npm_run()))
            stack.enter_context(patch.object(local_handoff_runs, "rerun_failed", side_effect=rerun))
            complete = stack.enter_context(patch.object(local_handoff_runs, "completed",
                                                       return_value={**self.failed_npm_run(), "run_attempt": 2,
                                                                     "conclusion": "success"}))
            yield retried, dispatch, complete

    def test_explicit_resume_recovers_setup_and_latest_failures(self):
        for state, mutation, filename in (("missing", "skipped", "npm-publish-retry.json"),
                                          ("stale-latest", "failure", "npm-latest-retry.json")):
            with self.subTest(state=state), self.npm_environment(state, mutation) as (retried, dispatch, complete):
                result = coordinator.npm_publish(self.directory, self.record, {}, retry_failed=True)
                self.assertEqual(result["state"], "published")
                self.assertEqual(retried, [filename])
                self.assertEqual(dispatch.call_args.args[3]["commit"], self.record["commit"])
                self.assertEqual(complete.call_args.args[0]["run_attempt"], 2)

    def test_missing_npm_after_mutation_is_not_retried(self):
        with self.npm_environment("missing", "failure") as (retried, _, complete):
            with self.assertRaisesRegex(release.ReleaseError, "may have started"):
                coordinator.npm_publish(self.directory, self.record, {}, retry_failed=True)
            self.assertEqual(retried, [])
            complete.assert_not_called()

    def test_registry_change_stops_npm_retry_before_mutation(self):
        with self.npm_environment("missing", "skipped", ["missing", "published"]) as (retried, _, complete):
            with self.assertRaisesRegex(release.ReleaseError, "state changed"):
                coordinator.npm_publish(self.directory, self.record, {}, retry_failed=True)
            self.assertEqual(retried, [])
            complete.assert_not_called()

    def test_next_version_failure_keeps_the_published_result(self):
        self.record.update(status="complete", transit_cleanup="verified")
        coordinator.store(self.directory, self.record)
        args = argparse.Namespace(command="resume", version="1.2.3", approve_sha256=None, read_only=False)
        # The merged next version moves main, so a completed release must continue without its old tip.
        with patch.dict("os.environ", {"TE_SHIP_STATE_ROOT": str(self.root)}), \
             patch.object(release, "clean_pushed_main", return_value="f" * 40), \
             patch.object(next_version, "advance", side_effect=release.ReleaseError("no merge")) as advance, \
             contextlib.redirect_stdout(io.StringIO()) as output, \
             contextlib.redirect_stderr(io.StringIO()) as warning:
            coordinator.execute(args)
        advance.assert_called_once()
        self.assertEqual(json.loads(output.getvalue())["local_status"], "complete")
        self.assertIn("no merge", warning.getvalue())
        self.assertEqual(coordinator.load_state(self.directory, "1.2.3"), self.record)


class NextVersion(unittest.TestCase):
    """Use real Git repositories for the branch races. Only GitHub's pull request API is simulated."""

    BRANCH = "refs/heads/release/1.2.4"
    PREPARE = """import pathlib, sys
assert sys.argv[1:] == ["prepare", "1.2.4", "--published", "1.2.3"]
path = pathlib.Path("Cargo.toml")
path.write_text(path.read_text().replace("1.2.3", "1.2.4"))
"""

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name).resolve()
        self.checkout = root / "checkout"
        identity = {f"GIT_{role}_{key}": value for role in ("AUTHOR", "COMMITTER")
                    for key, value in (("NAME", "maintainer"), ("EMAIL", "maintainer@example.invalid"))}
        self.enterContext(patch.dict(os.environ, {
            "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1", **identity}))
        subprocess.run(["git", "init", "--quiet", "--bare", "--initial-branch=main", root / "origin"], check=True)
        subprocess.run(["git", "init", "--quiet", "--initial-branch=main", self.checkout], check=True)
        (self.checkout / "scripts").mkdir()
        (self.checkout / "scripts/release.py").write_text(self.PREPARE)
        (self.checkout / "Cargo.toml").write_text('[package]\nversion = "1.2.3"\n')
        self.git("remote", "add", "origin", str(root / "origin"))
        self.git("add", ".")
        self.git("commit", "--quiet", "-m", "Release")
        self.git("push", "--quiet", "origin", "main")
        self.pulls, self.merges, self.saves = [], [], []
        self.record = {"version": "1.2.3", "actor": "maintainer"}
        self.enterContext(patch.object(release, "ROOT", self.checkout))
        self.enterContext(patch.object(local_handoff, "api", self.api))
        self.enterContext(patch.object(local_handoff, "gh", self.merge))

    def git(self, *arguments):
        return subprocess.check_output(["git", *arguments], cwd=self.checkout, text=True).strip()

    def api(self, endpoint, *arguments):
        if endpoint == "user":
            return {"login": "maintainer"}
        if "POST" in arguments:
            self.pulls.append({"number": 7, "html_url": "https://example.invalid/7", "state": "open",
                               "auto_merge": None, "merged": False})
            return self.pulls[-1]
        return self.pulls if "pulls?" in endpoint else self.pulls[0]

    def merge(self, *arguments):
        self.merges.append(arguments)
        self.pulls[0]["auto_merge"] = {"merge_method": "squash"}

    def advance(self):
        next_version.advance(self.record, lambda: self.saves.append(json.dumps(self.record)))

    def remote(self, reference):
        return self.git("ls-remote", "origin", reference).partition("\t")[0]

    def move_main(self):
        self.git("commit", "--quiet", "--allow-empty", "-m", "Other change")
        self.git("push", "--quiet", "origin", "main")

    def test_request_is_repeatable_and_leaves_the_checkout_alone(self):
        main = self.remote("refs/heads/main")
        self.advance()
        self.advance()
        head = self.remote(self.BRANCH)
        self.assertEqual(self.git("rev-parse", head + "^"), main)
        self.assertIn("1.2.4", self.git("show", head + ":Cargo.toml"))
        self.assertEqual(len(self.pulls), 1)
        self.assertEqual(self.merges, [("pr", "merge", 7, "--repo", release.REPOSITORY, "--auto", "--squash",
                                        "--match-head-commit", head)])
        self.assertEqual(self.record["next_version"]["state"], "auto-merge")
        self.assertEqual((self.git("rev-parse", "main"), self.git("status", "--porcelain"),
                          self.git("symbolic-ref", "--short", "HEAD")), (main, "", "main"))
        self.assertEqual(self.git("worktree", "list", "--porcelain").count("worktree "), 1)

    def test_retry_after_moved_main_refreshes_the_same_pull_request(self):
        with patch.object(local_handoff, "gh", side_effect=subprocess.CalledProcessError(1, "gh")):
            with self.assertRaises(subprocess.CalledProcessError):
                self.advance()
        stale = self.remote(self.BRANCH)
        self.move_main()
        self.record = json.loads(self.saves[-1])
        self.advance()
        head = self.remote(self.BRANCH)
        self.assertNotEqual(head, stale)
        self.assertEqual(self.git("rev-parse", head + "^"), self.remote("refs/heads/main"))
        self.assertEqual(len(self.pulls), 1)
        self.assertEqual(self.merges[-1][-1], head)

    def test_other_commits_on_the_branch_are_never_replaced(self):
        self.advance()
        self.move_main()
        self.git("push", "--quiet", "--force", "origin", f"main:{self.BRANCH}")
        other = self.remote(self.BRANCH)
        with self.assertRaisesRegex(release.ReleaseError, "did not create"):
            self.advance()
        self.assertEqual(self.remote(self.BRANCH), other)

    def test_closed_pull_request_is_not_reopened(self):
        self.advance()
        self.pulls[0].update(state="closed")
        with self.assertRaisesRegex(release.ReleaseError, "is closed"):
            self.advance()
        self.assertEqual((len(self.pulls), len(self.merges)), (1, 1))

    def test_main_with_another_version_needs_no_pull_request(self):
        (self.checkout / "Cargo.toml").write_text('[package]\nversion = "1.3.0"\n')
        self.git("commit", "--quiet", "--all", "-m", "Prepare a minor version")
        self.git("push", "--quiet", "origin", "main")
        self.advance()
        self.assertEqual(self.pulls, [])
        self.assertEqual(self.remote(self.BRANCH), "")
        self.assertEqual(self.record["next_version"]["main_version"], "1.3.0")


if __name__ == "__main__":
    unittest.main()
