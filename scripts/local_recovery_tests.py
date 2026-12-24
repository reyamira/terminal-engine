"""Small real archives exercise recovery without build caches or network access."""

import hashlib
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import local_handoff as handoff
import local_handoff_runs as runs
import local_native_inputs as baselines
import local_release
from local_release_state import save
import release

COMMIT = "a" * 40
ACTOR = "maintainer"


def tar(path, prefix, files):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tarfile.open(path, "w:gz") as archive:
        for name, data in sorted(files.items()):
            item = tarfile.TarInfo(prefix + "/" + name)
            item.size = len(data)
            archive.addfile(item, io.BytesIO(data))


def encoded(value):
    return json.dumps(value, sort_keys=True).encode()


def candidate(root):
    """Make tiny, internally complete private and public baseline inventories."""
    version = "1.9.0"
    source = {"commit": COMMIT, "dirty": False}
    target = "linux-x86_64"
    inputs = {"schema": 1, "index_sha256": "c" * 64}
    upgrades = {}
    prior_files = b"old-client-hashes\n"
    for role in ("first", "latest"):
        archive = root / "private/trusted" / role / "baseline.tar.gz"
        tar(archive, "terminal-engine-sdk-baseline", {"SHA256SUMS": prior_files})
        inputs[role] = {"version": "1.7.0", "commit": "b" * 40, "sha256": baselines.sha256(archive)}
        upgrades[role] = {"version": "1.7.0", "commit": "b" * 40,
                          "files_sha256": hashlib.sha256(prior_files).hexdigest()}
    sdk = {"BUILD.json": encoded({"version": version, "source": source, "target": target}),
           "libterminal.so": b"tested shared-library bytes"}
    from native_package import sdk_archive_name
    sdk_name = sdk_archive_name(version)
    tar(root / "native" / sdk_name, sdk_name.removesuffix(".tar.gz"), sdk)
    files = {"baseline.json": encoded({"format": 1, "host": "linux-x86_64", "glibc": "2.39",
                                       "languages": baselines.LANGUAGES, "version": version, "source": source}),
             "upgrade-baselines.json": encoded({"required": True, "bootstrap": False, "baselines": upgrades}),
             **{"sdk/" + name: data for name, data in sdk.items()}}
    public = {}
    for language in baselines.DISTRIBUTIONS:
        name = baselines.package_name(language, version)
        data = ("tested " + language).encode()
        files[f"packages/{language}/{name}"] = data
        public[name] = hashlib.sha256(data).hexdigest()
    wheel = "terminal_engine-1.9.0-py3-none-linux_x86_64.whl"
    files["wheels/python/" + wheel] = b"tested wheel"
    public[wheel] = hashlib.sha256(b"tested wheel").hexdigest()
    for language in baselines.LANGUAGES:
        files[f"clients/{language}/replay.sh"] = b"replay client"
        files[f"clients/{language}/schema.json"] = b"{}"
    hashes = {name: hashlib.sha256(data).hexdigest() for name, data in files.items()}
    files["SHA256SUMS"] = "".join(f"{value}  {name}\n" for name, value in sorted(hashes.items())).encode()
    archive = root / "private/baseline.tar.gz"
    tar(archive, "terminal-engine-sdk-baseline", files)
    digest = baselines.sha256(archive)
    archive.with_name(archive.name + ".sha256").write_text(f"{digest}  {archive.name}\n")
    (root / "private/baseline-inputs.json").write_bytes(encoded(inputs))
    (root / "native/release-manifest.json").write_bytes(encoded({"target": target, "files": public,
        "compatibility": {"initial_stable_bootstrap": False,
                          "baseline_sha256": {role: inputs[role]["sha256"] for role in ("first", "latest")}}}))
    return digest


class NativeBaselineIdentity(unittest.TestCase):
    def test_validated_identity_is_the_baseline_archive_not_its_last_public_member(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            expected = candidate(root)
            actual = baselines.validate_output(root, COMMIT, "1.9.0")
            self.assertEqual(actual["sha256"], expected)
            self.assertNotEqual(actual["sha256"], hashlib.sha256(b"tested shared-library bytes").hexdigest())


class ReceiptRecovery(unittest.TestCase):
    def test_durable_crates_validate_without_any_access_to_temporary_originals(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            archive = root / "durable/terminal-engine-1.9.0.crate"
            tar(archive, "terminal-engine-1.9.0", {
                "Cargo.toml": b'[package]\nname = "terminal-engine"\nversion = "1.9.0"\n',
                ".cargo_vcs_info.json": encoded({"git": {"sha1": COMMIT, "dirty": False}})})
            digest = release.digest_file(archive)
            artifacts = {area: {"file": "d" * 64} for area in ("native", "browser", "private")}
            inputs = {"schema": 1, "index_sha256": "e" * 64}
            check = {"schema": 2, "manifest": "f" * 64, "commit": COMMIT, "version": "1.9.0",
                     "baseline": "1.7.0", "completed": list(release.LOCAL_STAGES),
                     "archives": {"terminal-engine": {"path": "/missing/temporary/terminal-engine-1.9.0.crate",
                                                       "sha256": digest}}}
            receipt = {"schema": 2, "kind": "local-release", "commit": COMMIT, "version": "1.9.0",
                       "baseline": "1.7.0", "native_inputs": inputs, "check": check, "artifacts": artifacts}
            output = root / "candidate"
            save(output / "receipt.json", receipt)
            frozen = {"terminal-engine": {"path": str(archive), "sha256": digest}}
            with patch.object(local_release, "source", return_value=COMMIT), \
                    patch.object(release, "packages", return_value=("1.9.0", {})), \
                    patch.object(local_release, "native_inputs", return_value=inputs), \
                    patch.object(local_release, "validate_artifacts", return_value=artifacts), \
                    patch.object(release.release_checks, "published_names", return_value=["terminal-engine"]), \
                    patch.object(release, "archive_directory", side_effect=AssertionError("temporary input accessed")):
                self.assertEqual(local_release.validate_receipt(output, COMMIT, archives=frozen), receipt)
                archive.write_bytes(b"changed frozen crate")
                with self.assertRaises(release.ReleaseError):
                    local_release.validate_receipt(output, COMMIT, archives=frozen)


class TransitAbandonment(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        artifacts = {}
        for area in ("native", "browser"):
            path = self.root / area / "package.bin"
            path.parent.mkdir()
            path.write_bytes(area.encode())
            artifacts[area] = {path.name: handoff.digest(path)}
        (self.root / "handoff").mkdir()
        self.receipt = {"commit": COMMIT, "version": "1.9.0", "artifacts": artifacts, "check": {"completed": []}}
        self.bundle = handoff.bundle(self.root, self.receipt)
        self.record = {"schema": 1, "commit": COMMIT, "actor": ACTOR, "asset_id": 3, "release_id": 4,
                       "bundle_sha256": handoff.digest(self.bundle), "asset_name": self.bundle.name}
        save(self.root / "handoff/stage.json", self.record)
        self.draft = handoff.staging_identity(COMMIT) | {"id": 4, "author": {"login": ACTOR}}
        self.asset = {"id": 3, "uploader": {"login": ACTOR}, "state": "uploaded", "name": self.bundle.name,
                      "size": self.bundle.stat().st_size, "digest": "sha256:" + handoff.digest(self.bundle)}
        self.run = {"id": 7, "run_attempt": 1, "path": handoff.WORKFLOW, "event": "workflow_dispatch",
                    "head_branch": "main", "head_sha": COMMIT, "head_repository": {"full_name": release.REPOSITORY},
                    "actor": {"login": ACTOR}, "triggering_actor": {"login": ACTOR},
                    "status": "completed", "conclusion": "failure"}
        self.remote_runs = []
        for target, name, value in ((handoff, "trusted_context", ACTOR), (local_release, "source", "b" * 40),
                                    (handoff, "find_draft", self.draft), (handoff, "refuse_existing_tag", None)):
            mocked = patch.object(target, name, return_value=value)
            mocked.start()
            self.addCleanup(mocked.stop)
        mocked = patch.object(runs, "runs", side_effect=lambda *_args: self.remote_runs)
        mocked.start()
        self.addCleanup(mocked.stop)
        mocked = patch.object(handoff, "api", side_effect=self.remote)
        mocked.start()
        self.addCleanup(mocked.stop)
        self.mutation = patch.object(handoff, "gh")
        self.mutate = self.mutation.start()
        self.addCleanup(self.mutation.stop)

    def remote(self, endpoint, *_args):
        if endpoint.endswith("releases/4/assets?per_page=100"):
            return [self.asset]
        if endpoint.endswith("releases/assets/3"):
            return self.asset
        if endpoint.endswith("actions/runs/7"):
            return self.run
        if "/artifacts?" in endpoint:
            return [{"total_count": 0, "artifacts": []}]
        if "/jobs?" in endpoint:
            jobs = [{"name": "Verify approved local bytes without signing rights", "conclusion": "failure"},
                    {"name": "Sign only independently verified digests of the approved imported bytes",
                     "conclusion": "skipped", "steps": []}]
            return [{"total_count": len(jobs), "jobs": jobs}]
        raise AssertionError(endpoint)

    def test_exact_unsigned_transit_can_be_abandoned_after_main_moves(self):
        self.remote_runs = [self.run]
        result = handoff.abandon_transit(self.root, self.receipt, self.bundle, allow_moved=True)
        self.assertTrue(result["deleted"])
        self.assertTrue(result["abandoned_unsigned"])
        self.mutate.assert_called_once_with("api", handoff.endpoint("releases/4"), "--method", "DELETE")

    def test_active_or_ambiguous_signing_blocks_every_remote_mutation(self):
        self.remote_runs = [self.run | {"status": "in_progress"}]
        self.run["status"] = "in_progress"
        with self.assertRaises(release.ReleaseError):
            handoff.abandon_transit(self.root, self.receipt, self.bundle, allow_moved=True)
        self.mutate.assert_not_called()
        self.remote_runs = []
        save(self.root / "handoff/sign.json", {"commit": COMMIT, "actor": ACTOR, "workflow": handoff.WORKFLOW,
            "request_id": "d" * 32, "phase": "dispatching", "inputs": {"commit": COMMIT, "asset_id": "3",
                "bundle_sha256": self.record["bundle_sha256"], "approve": True}})
        with self.assertRaises(release.ReleaseError):
            handoff.abandon_transit(self.root, self.receipt, self.bundle, allow_moved=True)
        self.mutate.assert_not_called()

    def test_another_actors_draft_is_never_deleted(self):
        self.draft["author"]["login"] = "someone-else"
        with self.assertRaises(release.ReleaseError):
            handoff.abandon_transit(self.root, self.receipt, self.bundle, allow_moved=True)
        self.mutate.assert_not_called()

    def test_interrupted_upload_receipt_recovers_the_exact_remote_asset_before_deletion(self):
        (self.root / "handoff/stage.json").unlink()
        save(self.root / "handoff/upload.json", {"schema": 1, "commit": COMMIT, "release_id": 4,
             "asset_name": self.bundle.name, "bundle_sha256": self.record["bundle_sha256"], "uploader": ACTOR})
        result = handoff.abandon_transit(self.root, self.receipt, self.bundle, allow_moved=True)
        self.assertEqual(result["asset_id"], self.asset["id"])
        self.assertTrue(result["deleted"])
        self.mutate.assert_called_once_with("api", handoff.endpoint("releases/4"), "--method", "DELETE")

    def test_a_started_signer_requires_independent_output_verification_before_any_deletion(self):
        self.remote_runs = [self.run]
        original = self.remote

        def remote(endpoint, *args):
            if "/jobs?" in endpoint:
                jobs = [{"name": "Sign only independently verified digests of the approved imported bytes",
                         "conclusion": "failure", "steps": [{"name":
                            "Attest verified subject digests with local origin, not SLSA build provenance",
                            "conclusion": "failure"}]}]
                return [{"total_count": 1, "jobs": jobs}]
            return original(endpoint, *args)

        with patch.object(handoff, "api", side_effect=remote), \
                patch.object(handoff, "fetch", side_effect=release.ReleaseError("No valid signed output")):
            with self.assertRaises(release.ReleaseError):
                handoff.abandon_transit(self.root, self.receipt, self.bundle, allow_moved=True)
            self.mutate.assert_not_called()

    def starter_upload(self):
        (self.root / "handoff/stage.json").unlink(missing_ok=True)
        self.asset.update(state="starter", size=0, digest=None)
        save(self.root / "handoff/upload.json", {"schema": 1, "commit": COMMIT, "release_id": 4,
             "asset_name": self.bundle.name, "bundle_sha256": self.record["bundle_sha256"], "uploader": ACTOR})

    def test_owned_zero_byte_starter_can_be_abandoned_after_signing_reconciliation(self):
        self.starter_upload()
        result = handoff.abandon_transit(self.root, self.receipt, self.bundle, allow_moved=True)
        self.assertTrue(result["deleted"])
        self.assertTrue(result["abandoned_unsigned"])
        self.mutate.assert_called_once_with("api", handoff.endpoint("releases/4"), "--method", "DELETE")

    def test_starter_cleanup_refuses_unowned_nonempty_or_unrecorded_uploads(self):
        for changes in ({"uploader": {"login": "someone-else"}}, {"size": 1}, {"intent": False}):
            with self.subTest(changes=changes):
                self.starter_upload()
                self.asset["uploader"] = {"login": ACTOR}
                if changes.get("intent") is False:
                    (self.root / "handoff/upload.json").unlink()
                else:
                    self.asset.update(changes)
                with self.assertRaises(release.ReleaseError):
                    handoff.abandon_transit(self.root, self.receipt, self.bundle, allow_moved=True)
                self.mutate.assert_not_called()

    def test_starter_cleanup_stops_if_signing_is_still_active(self):
        self.starter_upload()
        self.remote_runs = [self.run]
        self.run["status"] = "in_progress"
        with self.assertRaises(release.ReleaseError):
            handoff.abandon_transit(self.root, self.receipt, self.bundle, allow_moved=True)
        self.mutate.assert_not_called()
