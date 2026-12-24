#!/usr/bin/env python3
"""Fast publication contracts: exact remote bytes, replay safety, and metadata privacy."""

import hashlib
import io
import json
from pathlib import Path
import subprocess
import base64
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
import threading
import shutil
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import crate_publication as crates
import npm_release as npm
import registry_packages
import release_publication as github
from release import ReleaseError

COMMIT = "a" * 40


class GithubPublication(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.asset = self.root / "asset.bin"
        self.asset.write_bytes(b"approved public bytes")
        self.release = None
        self.assets = {}
        self.tag = None
        self.guards = 0
        self.uploads = 0
        self.downloads = []
        self.bad_bytes = False
        self.lost_upload = False
        self.starters = {}
        self.fail_starter = False
        self.finish_starter = False
        self.deletions = 0
        self.patches = [patch.object(github, "api", self.api), patch.object(github, "gh", self.gh),
                        patch.object(github, "request", self.request)]
        for change in self.patches:
            change.start()
            self.addCleanup(change.stop)

    def api(self, url, *args):
        suffix = url.removeprefix(github.endpoint(""))
        if url == "user":
            return {"login": "maintainer"}
        if suffix.startswith("git/matching-refs/"):
            return [] if self.tag is None else [{"ref": "refs/tags/v2.1.0", "object": {"type": "commit", "sha": self.tag}}]
        if suffix == "releases?per_page=100":
            return [[self.release] if self.release else []]
        if suffix.startswith("releases/1/assets?"):
            return [[{"id": name, "name": name, "state": "uploaded", "size": len(data),
                      "digest": "sha256:" + hashlib.sha256(data).hexdigest()} for name, data in self.assets.items()]
                    + list(self.starters.values())]
        if suffix.startswith("releases/assets/"):
            name = suffix.split("/")[-1]
            if self.finish_starter:
                self.starters.pop(name)
                self.assets[name] = self.asset.read_bytes()
                return {"id": name, "name": name, "state": "uploaded", "size": len(self.assets[name]),
                        "digest": "sha256:" + hashlib.sha256(self.assets[name]).hexdigest()}
            return self.starters[name]
        raise AssertionError(suffix)

    def request(self, suffix, method, body):
        if method == "POST":
            self.release = {**body, "id": 1, "author": {"login": "maintainer"}, "html_url": "https://example.invalid/release"}
        else:
            self.release.update(body)
            self.tag = COMMIT
        return self.release

    def gh(self, *args, output=None):
        if args[0] == "api":
            if "--method" in args:
                self.deletions += 1
                self.starters.pop(args[1].split("/")[-1])
                return
            self.downloads.append(args[1].split("/")[-1])
            output.write(b"changed" if self.bad_bytes else self.assets[args[1].split("/")[-1]])
        else:
            self.uploads += 1
            value = args[3]
            filename, _, name = value.partition("#")
            if self.fail_starter:
                self.fail_starter = False
                self.starters[name] = {"id": name, "name": name, "state": "starter", "size": 0,
                                       "uploader": {"login": "maintainer"}}
                raise subprocess.CalledProcessError(1, "gh")
            self.assets[name] = Path(filename).read_bytes()
            if self.lost_upload:
                self.lost_upload = False
                raise subprocess.CalledProcessError(1, "gh")

    def guard(self):
        self.guards += 1

    def run_release(self, *, assets=None, **kwargs):
        return github.github_release("v2.1.0", COMMIT, {"asset.bin": self.asset} if assets is None else assets,
                                     state_directory=self.root / "state", guard=self.guard, **kwargs)

    def test_exact_final_release_is_resumable_without_duplicate_uploads(self):
        self.assertTrue(self.run_release(publish=True)["published"])
        self.assertEqual((self.uploads, self.guards), (1, 3))
        self.assertTrue(self.run_release(publish=True)["complete"])
        self.assertEqual((self.uploads, self.guards), (1, 3))
        self.bad_bytes = True
        with self.assertRaisesRegex(ReleaseError, "Downloaded final asset"):
            self.run_release(publish=True)

    def test_upload_downloads_scale_linearly_and_full_reconciliation_still_verifies_every_asset(self):
        assets = {}
        for index in range(20):
            path = self.root / f"asset-{index:02d}.bin"
            path.write_bytes(f"approved public bytes {index}".encode())
            assets[path.name] = path
        self.assertTrue(self.run_release(assets=assets)["complete"])
        self.assertEqual(len(self.downloads), 40)
        self.assertTrue(self.run_release(assets=assets, publish=True)["published"])
        self.assertEqual(len(self.downloads), 80)
        self.assertEqual({name: self.downloads.count(name) for name in assets}, dict.fromkeys(assets, 4))
        self.assertEqual(self.uploads, 20)

    def test_upload_still_rejects_changed_metadata_on_an_earlier_asset(self):
        second = self.root / "second.bin"
        second.write_bytes(b"second approved asset")

        def upload(*args, **kwargs):
            result = self.gh(*args, **kwargs)
            if args[0] == "release" and self.uploads == 2:
                self.assets[self.asset.name] = b"x" * self.asset.stat().st_size
            return result

        with patch.object(github, "gh", side_effect=upload):
            with self.assertRaisesRegex(ReleaseError, "Final asset metadata differs: asset.bin"):
                self.run_release(assets={self.asset.name: self.asset, second.name: second}, publish=True)
        self.assertTrue(self.release["draft"])
        self.assertEqual(self.uploads, 2)

    def test_final_reconciliation_rechecks_previously_uploaded_bytes(self):
        second = self.root / "second.bin"
        second.write_bytes(b"second approved asset")

        def download(*args, output=None):
            name = args[1].split("/")[-1] if args[0] == "api" else None
            if name == self.asset.name and self.uploads == 2:
                self.downloads.append(name)
                output.write(b"x" * self.asset.stat().st_size)
                return
            return self.gh(*args, output=output)

        with patch.object(github, "gh", side_effect=download):
            with self.assertRaisesRegex(ReleaseError, "Downloaded final asset bytes differ: asset.bin"):
                self.run_release(assets={self.asset.name: self.asset, second.name: second})
        self.assertEqual(self.downloads.count(self.asset.name), 2)

    def test_repaired_draft_rechecks_earlier_bytes_before_publication(self):
        second = self.root / "second.bin"
        second.write_bytes(b"second approved asset")
        assets = {self.asset.name: self.asset, second.name: second}
        self.assertTrue(self.run_release(assets=assets)["complete"])
        del self.assets[second.name]

        def download(*args, output=None):
            name = args[1].split("/")[-1] if args[0] == "api" else None
            if name == self.asset.name and self.uploads == 3:
                self.downloads.append(name)
                output.write(b"x" * self.asset.stat().st_size)
                return
            return self.gh(*args, output=output)

        with patch.object(github, "gh", side_effect=download), \
             patch.object(github, "request", side_effect=self.request) as request:
            with self.assertRaisesRegex(ReleaseError, "Downloaded final asset bytes differ: asset.bin"):
                self.run_release(assets=assets, publish=True)
            request.assert_not_called()
        self.assertTrue(self.release["draft"])
        self.assertEqual(self.uploads, 3)

    def test_lost_upload_response_reconciles_actual_bytes_before_retry(self):
        self.lost_upload = True
        with self.assertRaises(subprocess.CalledProcessError):
            self.run_release()
        self.assertTrue(self.run_release(publish=True)["published"])
        self.assertEqual(self.uploads, 1)

    def test_owned_empty_starter_recovers_without_replacing_uploaded_assets(self):
        self.fail_starter = True
        with self.assertRaises(subprocess.CalledProcessError):
            self.run_release()
        self.assertFalse(self.run_release(read_only=True)["complete"])
        self.assertEqual(self.deletions, 0)
        self.assertTrue(self.run_release(publish=True)["published"])
        self.assertEqual((self.uploads, self.deletions), (2, 1))

    def test_unowned_or_nonempty_starter_fails_closed(self):
        self.fail_starter = True
        with self.assertRaises(subprocess.CalledProcessError):
            self.run_release()
        self.starters["asset.bin"]["uploader"]["login"] = "other"
        with self.assertRaisesRegex(ReleaseError, "Unowned"):
            self.run_release()
        self.starters["asset.bin"]["uploader"]["login"] = "maintainer"
        self.starters["asset.bin"]["size"] = 1
        with self.assertRaisesRegex(ReleaseError, "nonempty"):
            self.run_release()
        self.assertEqual((self.uploads, self.deletions), (1, 0))

    def test_starter_that_finishes_before_cleanup_is_verified_not_deleted(self):
        self.fail_starter = True
        with self.assertRaises(subprocess.CalledProcessError):
            self.run_release()
        self.finish_starter = True
        self.assertTrue(self.run_release(publish=True)["published"])
        self.assertEqual((self.uploads, self.deletions), (1, 0))

    def test_read_only_and_unapproved_assets_cannot_mutate(self):
        self.assertFalse(self.run_release(read_only=True)["complete"])
        self.assertFalse((self.root / "state").exists())
        self.run_release()
        self.assets["private-client.tar.gz"] = b"not approved"
        with self.assertRaisesRegex(ReleaseError, "unapproved"):
            self.run_release(publish=True)
        self.assertTrue(self.release["draft"])


class CratePublication(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.path = self.root / "engine-2.1.0.crate"
        files = {"Cargo.toml": b'[package]\nname="engine"\nversion="2.1.0"\ndescription="public"\nlicense="MIT"\nreadme="README.md"\n[dependencies]\nalias={package="sibling",version="=2.1.0",default-features=false}\n',
                 ".cargo_vcs_info.json": json.dumps({"git": {"sha1": COMMIT}}).encode(),
                 "README.md": b"Public readme"}
        with tarfile.open(self.path, "w:gz") as archive:
            for name, content in files.items():
                entry = tarfile.TarInfo("engine-2.1.0/" + name)
                entry.size = len(content)
                archive.addfile(entry, io.BytesIO(content))

    def test_declared_registry_consumer_inputs_import_without_publication_modules(self):
        checks = crates.driver.release_checks
        with tempfile.TemporaryDirectory() as temporary:
            work = Path(temporary)
            files = ["Cargo.lock", "crates/native/libghostty-vt-sys/native/inputs.rs",
                     *(path.relative_to(registry_packages.ROOT).as_posix()
                       for path in (registry_packages.ROOT / "scripts").rglob("*") if path.is_file())]
            declared = checks.registry_consumer_files(files)
            isolated = work / "consumer-inputs"
            for name in declared:
                destination = isolated / name
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(registry_packages.ROOT / name, destination)
            commands = (["python3", "-S", "-B", "scripts/registry_packages.py", "--help"],
                        ["python3", "-S", "-B", "-c",
                         "import sys; sys.path.insert(0, 'scripts'); import registry_packages; import release_versions"])
            for command in commands:
                result = subprocess.run(command, cwd=isolated, capture_output=True, text=True, timeout=5)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_supported_cargo_upload_preserves_ambiguous_attempts(self):
        source = self.root / "private-source"
        source.mkdir()
        with patch.object(crates.driver, "published", return_value=None), \
             patch.object(crates, "snapshot", return_value=source), \
             patch.object(crates, "prepare", return_value={"engine": self.path}), \
             patch.object(registry_packages, "run", side_effect=OSError("lost response")) as upload:
            with self.assertRaises(OSError):
                crates.publish_archives([self.path], "2.1.0", COMMIT, state_directory=self.root / "state", guard=lambda: None)
            self.assertEqual(upload.call_args.args[:2], ("cargo", "publish"))
            self.assertEqual(upload.call_args.kwargs["cwd"], source)
            self.assertFalse(upload.call_args.kwargs["offline"])
            with self.assertRaisesRegex(ReleaseError, "ambiguous replay"):
                crates.publish_archives([self.path], "2.1.0", COMMIT, state_directory=self.root / "state", guard=lambda: None)
            self.assertEqual(upload.call_count, 1)
        with patch.object(crates.driver, "published", return_value="verified"):
            self.assertTrue(crates.publish_archives([self.path], "2.1.0", COMMIT, state_directory=self.root / "state",
                                                  guard=lambda: self.fail("unexpected mutation"))["complete"])

    def test_cargo_repackaging_mismatch_stops_before_upload(self):
        generated = self.root / "generated"
        generated.mkdir()
        changed = generated / self.path.name
        changed.write_bytes(self.path.read_bytes() + b"changed")
        crate = registry_packages.Crate(changed, "en/gi/engine", {"name": "engine"})
        with patch.object(crates.driver, "published", return_value=None), \
             patch.object(crates, "snapshot", return_value=self.root), \
             patch.object(registry_packages, "package", return_value=[crate]), \
             patch.object(registry_packages, "run") as upload:
            with self.assertRaisesRegex(ReleaseError, "Cargo would publish different bytes"):
                crates.publish_archives([self.path], "2.1.0", COMMIT, state_directory=self.root / "state", guard=lambda: None)
            upload.assert_not_called()
        state = json.loads((self.root / "state/crate-publication.json").read_text())
        self.assertEqual(state["packages"], {})

    def test_registry_metadata_never_substitutes_for_downloaded_crate_bytes(self):
        expected = crates.driver.digest_file(self.path)

        def download(url, destination=None, **kwargs):
            if destination is None:
                return json.dumps({"vers": "2.1.0", "cksum": expected}).encode()
            destination.write_bytes(b"different public archive")

        with patch.object(crates.driver, "download", download), patch.object(crates.driver, "STATE", self.root):
            with self.assertRaisesRegex(ReleaseError, "does not match crates.io checksum"):
                crates.driver.published("engine", "2.1.0", COMMIT, expected)


class NpmPublication(unittest.TestCase):
    def test_tag_must_equal_approved_candidate_not_only_its_ancestor(self):
        with patch.object(npm, "api", return_value={"object": {"type": "commit", "sha": COMMIT}}):
            self.assertEqual(npm.release_commit("v2.1.0", COMMIT), COMMIT)
            with self.assertRaisesRegex(ValueError, "approved candidate"):
                npm.release_commit("v2.1.0", "b" * 40)

    def test_workflow_checks_live_tip_before_both_npm_mutations(self):
        lines = (Path(__file__).resolve().parents[1] / ".github/workflows/publish-npm.yml").read_text().splitlines()
        start = lines.index("      - name: Publish through the official npm trusted publisher")
        start = next(index for index in range(start, len(lines)) if lines[index] == "        run: |") + 1
        body = []
        for line in lines[start:]:
            if line and not line.startswith("          "):
                break
            body.append(line[10:])
        script = "\n".join(body)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            commands = root / "bin"
            commands.mkdir()
            package = root / "package"
            package.mkdir()
            archive = package / "approved.tgz"
            archive.write_bytes(b"approved")
            fake = {
                "gh": '#!/bin/bash\ncat "$TIP_FILE"\n',
                "curl": '#!/bin/bash\ncp "$FROZEN_PACKAGE" public.tgz\n',
                "npm": '''#!/bin/bash
case "$1" in
  --version)
    if [[ "$ADVANCE_MAIN" == publish ]]; then printf '%040d\\n' 1 > "$TIP_FILE"; fi
    echo 11.21.3 ;;
  view)
    if [[ "$3" == dist.integrity ]]; then printf '"%s"\\n' "$INTEGRITY"
    else
      echo '"2.0.0"'
      if [[ "$ADVANCE_MAIN" == recover ]]; then printf '%040d\\n' 1 > "$TIP_FILE"; fi
    fi ;;
  publish|dist-tag) printf '%s\\n' "$*" > "$MUTATION_MARKER" ;;
  *) exit 9 ;;
esac
'''}
            for name, content in fake.items():
                executable = commands / name
                executable.write_text(content)
                executable.chmod(0o700)
            marker, tip = root / "mutation", root / "tip"
            workspace = Path("/tmp/terminal-engine-publish")
            for recovery in (False, True):
                for advance in (False, True):
                    with self.subTest(recovery=recovery, advance=advance):
                        self.assertFalse(workspace.exists())
                        tip.write_text(COMMIT + "\n")
                        marker.unlink(missing_ok=True)
                        environment = {**os.environ, "PATH": str(commands) + ":" + os.environ["PATH"],
                                       "TIP_FILE": str(tip), "MUTATION_MARKER": str(marker),
                                       "ADVANCE_MAIN": ("recover" if recovery else "publish") if advance else "",
                                       "FROZEN_PACKAGE": str(archive), "APPROVED_COMMIT": COMMIT,
                                       "GITHUB_SHA": COMMIT, "GITHUB_REPOSITORY": "reyamira/terminal-engine",
                                       "ARCHIVE": archive.name, "VERSION": "2.1.0",
                                       "SHA256": hashlib.sha256(b"approved").hexdigest(),
                                       "INTEGRITY": npm.integrity(b"approved"),
                                       "RECOVER_LATEST": str(recovery).lower()}
                        try:
                            result = subprocess.run(["bash", "-c", script], cwd=root, env=environment,
                                                    capture_output=True, text=True, timeout=5)
                            self.assertEqual(result.returncode == 0, not advance, result.stderr)
                            self.assertEqual(marker.exists(), not advance)
                        finally:
                            if workspace.exists():
                                shutil.rmtree(workspace)

    def test_safe_retry_requires_skipped_mutation_or_exact_existing_version(self):
        name = "Publish through the official npm trusted publisher"
        job = {"name": "Publish the exact verified bytes", "status": "completed", "conclusion": "failure",
               "steps": [{"name": name, "status": "completed", "conclusion": "skipped"}]}
        self.assertTrue(npm.safe_retry([job], "missing"))
        for conclusion in ("failure", "success", "cancelled", None):
            job["steps"][0]["conclusion"] = conclusion
            self.assertFalse(npm.safe_retry([job], "missing"))
        job["steps"] = []
        self.assertFalse(npm.safe_retry([job], "missing"))
        job["conclusion"] = "skipped"
        self.assertTrue(npm.safe_retry([job], "missing"))
        self.assertTrue(npm.safe_retry([], "stale-latest"))
        self.assertFalse(npm.safe_retry([job], "published"))
        self.assertFalse(npm.safe_retry([job], "superseded"))

    def test_stale_latest_and_newer_latest_do_not_hide_exact_archive_verification(self):
        version, content = "2.1.0", b"approved"
        sha256, integrity = hashlib.sha256(content).hexdigest(), npm.integrity(content)
        metadata = {"versions": {version: {"dist": {"integrity": integrity, "tarball": npm.tarball_url(version)}}},
                    "dist-tags": {"latest": "2.0.0"}}
        with patch.object(npm, "registry_metadata", return_value=metadata), patch.object(npm, "fetch", return_value=content):
            self.assertEqual(npm.publication_state(version, sha256, integrity), "stale-latest")
            with self.assertRaisesRegex(ValueError, "explicitly recover"):
                npm.verify(version, sha256, integrity)
            metadata["dist-tags"]["latest"] = "2.2.0"
            self.assertEqual(npm.publication_state(version, sha256, integrity), "superseded")
            self.assertEqual(npm.verify(version, sha256, integrity, require_latest=False), "superseded")
        with patch.object(npm, "registry_metadata", return_value=metadata), patch.object(npm, "fetch", return_value=b"wrong"):
            with self.assertRaisesRegex(ValueError, "differs"):
                npm.publication_state(version, sha256, integrity)

    def test_official_cli_uses_oidc_exact_bytes_and_anonymous_metadata(self):
        state = {"latest": "2.0.0", "body": None, "exchange": 0, "deny_tag": False}

        class Registry(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def reply(self, code, data):
                body = json.dumps(data).encode()
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                if self.path.startswith("/id-token"):
                    self.reply(200, {"value": "loopback-identity"})
                elif self.path.endswith("/dist-tags"):
                    self.reply(200, {"latest": state["latest"]})
                elif state["body"]:
                    self.reply(200, state["body"])
                else:
                    self.reply(404, {"error": "not_found"})

            def do_POST(self):
                if "/oidc/token/exchange/package/" not in self.path:
                    return self.reply(404, {})
                state["exchange"] += 1
                self.reply(201, {"token": "loopback-ephemeral"})

            def do_PUT(self):
                data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                if self.headers.get("Authorization") != "Bearer loopback-ephemeral":
                    return self.reply(401, {"error": "auth required"})
                if self.path.endswith("/dist-tags/latest"):
                    if state["deny_tag"]:
                        return self.reply(403, {"error": "trusted grant denies tag mutation"})
                    state["latest"] = data
                else:
                    state["body"] = data
                self.reply(200, {"ok": True})

        server = ThreadingHTTPServer(("127.0.0.1", 0), Registry)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        workspace = Path("/tmp/terminal-engine-publish")
        workspace.mkdir(mode=0o700)
        self.addCleanup(shutil.rmtree, workspace)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            archive = workspace / "terminal-engine.tgz"
            metadata = {"name": npm.PACKAGE, "version": "2.1.0", "publishConfig": {"access": "public"},
                        "repository": {"url": npm.REPOSITORY_URL},
                        "scripts": {"publish": "node -e 'process.exit(99)'"}}
            with tarfile.open(archive, "w:gz") as bundle:
                content = json.dumps(metadata).encode()
                entry = tarfile.TarInfo("package/package.json")
                entry.size = len(content)
                bundle.addfile(entry, io.BytesIO(content))
            registry = f"http://127.0.0.1:{server.server_port}/"
            (root / "user.npmrc").touch()
            (root / "global.npmrc").touch()
            environment = {**os.environ, "GITHUB_ACTIONS": "true", "ACTIONS_ID_TOKEN_REQUEST_URL": registry + "id-token",
                           "ACTIONS_ID_TOKEN_REQUEST_TOKEN": "loopback-request", "NPM_CONFIG_USERCONFIG": str(root / "user.npmrc"),
                           "NPM_CONFIG_GLOBALCONFIG": str(root / "global.npmrc"), "NPM_CONFIG_CACHE": str(root / "cache"),
                           "NPM_CONFIG_FETCH_RETRIES": "0", "NPM_CONFIG_AUDIT": "false"}
            for key in ("NPM_TOKEN", "NODE_AUTH_TOKEN", "NPM_ID_TOKEN"):
                environment.pop(key, None)

            def command(*args):
                return subprocess.run(["npm", *args, "--registry=" + registry], cwd=workspace, env=environment,
                                      capture_output=True, text=True, timeout=5)

            result = command("publish", "./terminal-engine.tgz", "--ignore-scripts", "--provenance=false",
                             "--access=public", "--tag=latest")
            self.assertEqual(result.returncode, 0, result.stderr)
            body = state["body"]
            public = body["versions"]["2.1.0"]
            attached = next(iter(body["_attachments"].values()))
            self.assertEqual(base64.b64decode(attached["data"]), archive.read_bytes())
            self.assertNotIn(temporary, json.dumps(public), "npm leaked a private working directory")
            self.assertEqual(public.get("_resolved"), "/tmp/terminal-engine-publish/terminal-engine.tgz")
            self.assertIn("terminal-engine.tgz", public.get("_from", ""))
            result = command("dist-tag", "add", npm.PACKAGE + "@2.1.0", "latest")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(state["latest"], "2.1.0")
            state["latest"], state["deny_tag"] = "2.0.0", True
            result = command("dist-tag", "add", npm.PACKAGE + "@2.1.0", "latest")
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(state["latest"], "2.0.0")
            self.assertEqual(state["exchange"], 3)


if __name__ == "__main__":
    unittest.main()
