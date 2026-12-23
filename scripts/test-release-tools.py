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

sys.dont_write_bytecode = True
import ci
import local_handoff as handoff
import local_release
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

    def test_rejects_untrusted_runs(self):
        for changes in (dict(head_sha="d" * 40), dict(head_branch="topic"), dict(event="push"),
                        dict(path=".github/workflows/other.yml"), dict(display_title=f"linux / {COMMIT}"),
                        dict(display_title="platform / " + "d" * 40), dict(head_repository=None),
                        dict(repository={"full_name": "fork/repo"}), dict(status="in_progress"),
                        dict(conclusion="failure")):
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
        for name, owners in ci.OWNERS.items():
            if owners != {"release"} or not name.startswith("scripts/"):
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
