#!/usr/bin/env python3
"""Recoverable public-only signing transit and verified offline release retrieval."""

import argparse
import contextlib
import fcntl
import errno
import gzip
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import shutil
import sys
import tarfile
import tempfile
import zlib

sys.dont_write_bytecode = True
from release import REPOSITORY, ROOT, ReleaseError
from local_release_state import private_directory, save
from local_handoff_abandon import abandon_transit
from local_handoff_runs import ensure_platform, ensure_signing, require_run, trusted_context

WORKFLOW = ".github/workflows/sign-local.yml"
STAGING_PREFIX = "local-signing/"


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def json_bytes(value):
    return (json.dumps(value, indent=2, sort_keys=True) + "\n").encode()


def gh(*arguments, output=None):
    result = subprocess.run(["gh", *map(str, arguments)], cwd=ROOT, check=True,
                            stdout=output if output is not None else subprocess.PIPE)
    return result.stdout


def api(endpoint, *arguments):
    return json.loads(gh("api", endpoint, *arguments))


def endpoint(suffix):
    return f"repos/{REPOSITORY}/{suffix}"


@contextlib.contextmanager
def handoff_lock(directory):
    private_directory(directory)
    with (directory / "lock").open("a") as stream:
        try:
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise ReleaseError("Another handoff owns this output") from error
        yield


def public_files(directory, receipt):
    files = {}
    for stage in ("native", "browser"):
        for name, checksum in receipt["artifacts"][stage].items():
            if PurePosixPath(name).name != name or name in ("", ".", "..") or "\\" in name:
                raise ReleaseError(f"Invalid public filename: {name}")
            path = directory / stage / name
            if path.is_symlink() or not path.is_file() or digest(path) != checksum:
                raise ReleaseError(f"Public artifact changed: {path}")
            files[f"{stage}/{name}"] = checksum
    return dict(sorted(files.items()))


def public_manifest(receipt, files):
    return {"schema": 1, "repository": REPOSITORY, "commit": receipt["commit"],
            "version": receipt["version"], "files": files,
            "local_checks": receipt["check"]["completed"]}


def validate_bundle(path, manifest):
    expected = {**manifest["files"], "public-manifest.json": hashlib.sha256(json_bytes(manifest)).hexdigest()}
    # Gzip metadata and ignored tar bytes must not carry non-public data.
    with path.open("rb") as source:
        if source.read(10) != b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\xff":
            raise ReleaseError("Public bundle has noncanonical gzip metadata")
        source.seek(0)
        decoder = zlib.decompressobj(wbits=31)
        while block := source.read(1024 * 1024):
            while block:
                decoder.decompress(block, 1024 * 1024)
                block = decoder.unconsumed_tail
                if decoder.unused_data:
                    raise ReleaseError("Public bundle has appended gzip data")
        if not decoder.eof:
            raise ReleaseError("Public bundle gzip stream is incomplete")
    with tarfile.open(path, "r:gz") as archive:
        seen = set()
        names = iter(sorted(expected))
        end = 0
        for item in archive:
            if (item.name not in expected or item.name in seen or not item.isfile()
                    or item.mode != 0o644 or item.uid != 0 or item.gid != 0 or item.mtime != 0
                    or item.uname or item.gname or item.pax_headers):
                raise ReleaseError(f"Unexpected public bundle member: {item.name}")
            if item.name != next(names, None) or item.offset != end:
                raise ReleaseError("Public bundle has noncanonical member ordering")
            archive.fileobj.seek(item.offset)
            if archive.fileobj.read(512) != item.tobuf(format=tarfile.PAX_FORMAT):
                raise ReleaseError("Public bundle has noncanonical tar metadata")
            with archive.extractfile(item) as stream:
                if hashlib.file_digest(stream, "sha256").hexdigest() != expected[item.name]:
                    raise ReleaseError(f"Public bundle digest mismatch: {item.name}")
            seen.add(item.name)
            padding = (-item.size) % 512
            archive.fileobj.seek(item.offset_data + item.size)
            if archive.fileobj.read(padding) != bytes(padding):
                raise ReleaseError("Public bundle has nonzero file padding")
            end = item.offset_data + item.size + padding
        archive.fileobj.seek(end)
        remaining = 0
        while block := archive.fileobj.read(1024 * 1024):
            remaining += len(block)
            if block.strip(b"\0"):
                raise ReleaseError("Public bundle has appended tar data")
        if remaining != (-end - 1024) % tarfile.RECORDSIZE + 1024:
            raise ReleaseError("Public bundle has noncanonical tar padding")
    if seen != set(expected):
        raise ReleaseError("Public bundle is incomplete")


def bundle(directory, receipt):
    files = public_files(directory, receipt)
    manifest = public_manifest(receipt, files)
    destination = directory / "handoff" / f"local-public-{receipt['commit']}.tar.gz"
    if destination.exists():
        if destination.is_symlink() or not destination.is_file():
            raise ReleaseError("Public bundle is not a regular file")
        validate_bundle(destination, manifest)
        return destination
    with tempfile.NamedTemporaryFile(dir=destination.parent, prefix=".public-", delete=False) as stream:
        temporary = Path(stream.name)
        try:
            with gzip.GzipFile(filename="", fileobj=stream, mode="wb", mtime=0) as compressed:
                with tarfile.open(fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT) as archive:
                    for name in sorted([*files, "public-manifest.json"]):
                        item = tarfile.TarInfo(name)
                        item.mode = 0o644
                        if name == "public-manifest.json":
                            data = json_bytes(manifest)
                            item.size = len(data)
                            archive.addfile(item, io.BytesIO(data))
                        else:
                            with (directory / name).open("rb") as source:
                                item.size = os.fstat(source.fileno()).st_size
                                archive.addfile(item, source)
            stream.flush()
            os.fsync(stream.fileno())
            validate_bundle(temporary, manifest)
            os.replace(temporary, destination)
        finally:
            temporary.unlink(missing_ok=True)
    return destination


def freeze(directory, receipt=None):
    """Freeze only validated public bytes. No upload, dispatch or private-baseline transfer."""
    from local_release import validate_receipt
    directory = Path(directory).resolve()
    receipt = receipt or validate_receipt(directory, accepted=True)
    with handoff_lock(directory / "handoff"):
        path = bundle(directory, receipt)
        manifest = public_manifest(receipt, public_files(directory, receipt))
        record = {"schema": 1, "directory": str(directory), "commit": receipt["commit"],
                  "version": receipt["version"], "bundle": str(path), "bundle_sha256": digest(path),
                  "manifest_sha256": hashlib.sha256(json_bytes(manifest)).hexdigest()}
        state = directory / "handoff/frozen.json"
        if state.exists() and json.loads(state.read_text()) != record:
            raise ReleaseError("Frozen public release identity changed")
        save(state, record)
        return record


def staging_identity(commit):
    return {"tag_name": STAGING_PREFIX + commit, "target_commitish": commit,
            "name": f"Local signing transit {commit}", "draft": True, "prerelease": True,
            "body": "Private-to-collaborators signing transit only. Never publish this release.\n"
                    "Delete this draft with `release.py handoff cleanup` after verified signing.\n"}


def find_draft(commit):
    pages = json.loads(gh("api", endpoint("releases?per_page=100"), "--paginate", "--slurp"))
    matches = [release for page in pages for release in page
               if release.get("tag_name") == STAGING_PREFIX + commit]
    if len(matches) > 1:
        raise ReleaseError("Ambiguous signing staging releases")
    if not matches:
        return None
    release = matches[0]
    expected = staging_identity(commit)
    if any(release.get(key) != value for key, value in expected.items()):
        raise ReleaseError("Existing staging release is public or has a different identity; refusing changes")
    return release


def refuse_existing_tag(commit):
    # A release draft must not repurpose a tag that already exists publicly.
    refs = api(endpoint("git/matching-refs/tags/" + STAGING_PREFIX + commit))
    if any(ref.get("ref") == "refs/tags/" + STAGING_PREFIX + commit for ref in refs):
        raise ReleaseError("Signing transit tag already exists publicly; refusing changes")


def validate_asset(asset, path):
    if (asset.get("name") != path.name or asset.get("state") != "uploaded"
            or asset.get("size") != path.stat().st_size):
        raise ReleaseError("Existing staging asset differs; refusing to clobber")
    checksum = digest(path)
    if asset.get("digest") is not None:
        if asset["digest"] != "sha256:" + checksum:
            raise ReleaseError("Existing staging asset digest differs; refusing to clobber")
        return
    with tempfile.TemporaryFile() as stream:
        gh("api", endpoint(f"releases/assets/{asset['id']}"),
           "--header", "Accept: application/octet-stream", output=stream)
        stream.seek(0)
        if hashlib.file_digest(stream, "sha256").hexdigest() != checksum:
            raise ReleaseError("Existing staging asset digest differs; refusing to clobber")


def remove_interrupted_upload(directory, intent, release, asset):
    """Delete the empty placeholder of an upload that this output started. Never delete uploaded bytes."""
    path = directory / "handoff/upload.json"
    recorded = json.loads(path.read_text()) if path.exists() else None
    # Read the state again: an upload that outlived its driver can finish at any time.
    current = api(endpoint(f"releases/assets/{asset['id']}"))
    if current.get("state") != "starter":
        return
    if (recorded != intent or current.get("name") != intent["asset_name"]
            or (current.get("uploader") or {}).get("login") != intent["uploader"]):
        raise ReleaseError(f"Draft {release['id']} has an incomplete upload (asset {asset['id']}) that this output "
                           "did not start; refusing to remove it")
    gh("api", endpoint(f"releases/assets/{asset['id']}"), "--method", "DELETE")


def stage(directory, receipt, path):
    actor = trusted_context(receipt["commit"])
    state = directory / "handoff/stage.json"
    old = json.loads(state.read_text()) if state.exists() else None
    if old is not None and (old.get("deleted") or old.get("commit") != receipt["commit"]
                            or old.get("bundle_sha256") != digest(path)
                            or old.get("asset_name") != path.name):
        raise ReleaseError("Staging receipt differs or was already deleted; refusing changes")
    refuse_existing_tag(receipt["commit"])
    release = find_draft(receipt["commit"])
    if release is not None and (release.get("author") or {}).get("login") != actor:
        raise ReleaseError("The signing transit draft belongs to another actor")
    if old is not None and (release is None or old.get("release_id") != release["id"]):
        raise ReleaseError("Recorded transit draft changed or disappeared; refusing recreation")
    if release is None:
        trusted_context(receipt["commit"])
        with tempfile.NamedTemporaryFile(mode="wb", dir=directory / "handoff") as request:
            request.write(json_bytes(staging_identity(receipt["commit"])))
            request.flush()
            release = api(endpoint("releases"), "--method", "POST", "--input", request.name)
    assets = api(endpoint(f"releases/{release['id']}/assets?per_page=100"))
    if len(assets) > 1 or (assets and assets[0].get("name") != path.name):
        raise ReleaseError("Unexpected staging assets; refusing changes")
    if not assets or (old is None and assets[0].get("state") == "starter"):
        intent = {"schema": 1, "commit": receipt["commit"], "release_id": release["id"],
                  "asset_name": path.name, "bundle_sha256": digest(path), "uploader": actor}
        if assets:
            remove_interrupted_upload(directory, intent, release, assets[0])
            assets = api(endpoint(f"releases/{release['id']}/assets?per_page=100"))
    if not assets:
        trusted_context(receipt["commit"])
        save(directory / "handoff/upload.json", intent)
        # No --clobber: a concurrent upload fails closed.
        gh("release", "upload", release["tag_name"], path, "--repo", REPOSITORY)
        assets = api(endpoint(f"releases/{release['id']}/assets?per_page=100"))
    if len(assets) != 1:
        raise ReleaseError("Expected exactly one public staging bundle")
    if (assets[0].get("uploader") or {}).get("login") != actor:
        raise ReleaseError("The signing transit asset belongs to another actor")
    validate_asset(assets[0], path)
    record = {"schema": 1, "commit": receipt["commit"], "tag": release["tag_name"],
              "release_id": release["id"], "asset_id": assets[0]["id"],
              "bundle_sha256": digest(path), "asset_name": path.name, "actor": actor}
    if old is not None:
        if any(old.get(key) != value for key, value in record.items()):
            raise ReleaseError("Staging receipt differs; refusing replacement")
        record = old
    save(state, record)
    print(json.dumps(record, indent=2, sort_keys=True))
    return record


def platform(commit, run_id):
    """Check hosted evidence before dispatch. The signing workflow repeats this check."""
    from verify_local_release import platform_evidence
    run = api(endpoint(f"actions/runs/{run_id}"))
    pages = api(endpoint(f"actions/runs/{run_id}/jobs?filter=all&per_page=100"), "--paginate", "--slurp")
    evidence = platform_evidence(run, pages, commit)
    print(json.dumps(evidence, indent=2, sort_keys=True))
    return evidence


def fetch(directory, receipt, path, run_id, output, *, allow_moved=False):
    checksum = digest(path)
    state = directory / "handoff/stage.json"
    record = json.loads(state.read_text()) if state.exists() else None
    if record is not None and (record.get("commit") != receipt["commit"]
                               or record.get("bundle_sha256") != checksum):
        raise ReleaseError("Signing staging receipt differs")
    workflow = api(endpoint(f"actions/runs/{run_id}"))
    if (workflow["path"] != WORKFLOW or workflow["event"] != "workflow_dispatch"
            or workflow["head_branch"] != "main" or workflow["head_sha"] != receipt["commit"]
            or workflow["head_repository"]["full_name"] != REPOSITORY
            or workflow["status"] != "completed"):
        raise ReleaseError("Require a completed exact-source sign-local.yml dispatch on main")
    from local_release import source
    actor = trusted_context(source() if allow_moved else receipt["commit"], require_actor=False)
    require_run(workflow, receipt["commit"], WORKFLOW, actor)
    if record is None or record.get("actor") != actor:
        raise ReleaseError("Signing retrieval requires the unchanged transit asset and actor receipt")
    from verify_local_release import verify_signed

    def verify(path):
        predicate = verify_signed(path, receipt["commit"], checksum)
        if ("release_evidence" not in predicate or predicate.get("signing_run") !=
                {"id": workflow["id"], "attempt": workflow["run_attempt"]}
                or predicate["approval"] != {"method": "workflow_dispatch", "actor": actor,
                    "asset_id": str(record["asset_id"]), "bundle_sha256": checksum}):
            raise ReleaseError("Signed approval, run attempt or combined evidence differs")
        return predicate

    if output.exists():
        predicate = verify(output)
    else:
        pages = api(endpoint(f"actions/runs/{run_id}/artifacts?per_page=100"), "--paginate", "--slurp")
        name = f"signed-local-release-{receipt['commit']}-{workflow['run_attempt']}"
        artifacts = [item for page in pages for item in page["artifacts"] if item["name"] == name]
        if len(artifacts) != 1 or artifacts[0].get("expired"):
            raise ReleaseError("Require one unexpired signed artifact from this exact signing attempt")
        artifact = artifacts[0]
        if record.get("verified_artifact") not in (None, artifact["id"]):
            raise ReleaseError("The signed artifact identity changed after verification")
        output.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix=".signed-local-", dir=output.parent) as temporary:
            signed = Path(temporary) / "payload"
            from hosted_release import download
            if ((artifact.get("workflow_run") or {}).get("id") != workflow["id"]
                    or artifact["workflow_run"].get("head_sha") != receipt["commit"]):
                raise ReleaseError("Signed artifact belongs to another run or source")
            download(artifact, signed, ("local signing", "signed-local-release-", 16 * 1024 * 1024))
            for relative in public_files(directory, receipt):
                source, target = directory / relative, signed / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                try:
                    os.link(source, target)
                except OSError as error:
                    if error.errno != errno.EXDEV:
                        raise
                    shutil.copyfile(source, target)
            try:
                os.link(path, signed / path.name)
            except OSError as error:
                if error.errno != errno.EXDEV:
                    raise
                shutil.copyfile(path, signed / path.name)
            predicate = verify(signed)
            signed.rename(output)
            record["verified_artifact"] = artifact["id"]
    if record is not None:
        record["verified_run"] = run_id
        record["verified_output"] = str(output)
        record["verified_attempt"] = workflow["run_attempt"]
        save(state, record)
    print(f"Verified signed offline release without rebuilding: {output}")
    return predicate


def cleanup(directory, receipt, path, *, allow_moved=False):
    from local_release import source
    actor = trusted_context(source() if allow_moved else receipt["commit"])
    state = directory / "handoff/stage.json"
    record = json.loads(state.read_text())
    if (record.get("commit") != receipt["commit"] or record.get("bundle_sha256") != digest(path)
            or record.get("actor") != actor or not record.get("verified_run") or not record.get("verified_output")):
        raise ReleaseError("Fetch and verify the signed offline bundle before deleting its transit draft")
    from verify_local_release import verify_signed
    predicate = verify_signed(Path(record["verified_output"]), receipt["commit"], digest(path))
    if (predicate["approval"] != {"method": "workflow_dispatch", "actor": actor,
            "asset_id": str(record["asset_id"]), "bundle_sha256": digest(path)}
            or predicate.get("signing_run") !=
                {"id": record["verified_run"], "attempt": record.get("verified_attempt")}):
        raise ReleaseError("Verified signing approval differs from the exact transit asset or run attempt")
    release = find_draft(receipt["commit"])
    refuse_existing_tag(receipt["commit"])
    if release is not None:
        if (record["release_id"] != release["id"]
                or (release.get("author") or {}).get("login") != actor):
            raise ReleaseError("Transit draft identity changed; refusing deletion")
        assets = api(endpoint(f"releases/{release['id']}/assets?per_page=100"))
        if len(assets) != 1 or assets[0]["id"] != record["asset_id"]:
            raise ReleaseError("Transit assets changed; refusing deletion")
        validate_asset(assets[0], path)
        gh("api", endpoint(f"releases/{release['id']}"), "--method", "DELETE")
    record["deleted"] = True
    save(state, record)
    print("Deleted the signing transit draft; no public release or tag changed.")
    return record


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name, help_text in (("platform", "check or ensure exact-source hosted platform evidence"),
                            ("bundle", "prepare deterministic public-only bundle; never upload"),
                            ("stage", "UPLOAD public bundle to a separate signing transit draft"),
                            ("sign", "dispatch or resume isolated signing of the approved digest"),
                            ("fetch", "download and verify a signed offline bundle; never rebuild"),
                            ("cleanup", "DELETE only the verified signing transit draft"),
                            ("abandon-transit", "reconcile signing and DELETE only this unpublished transit draft")):
        command = commands.add_parser(name, help=help_text)
        command.add_argument("directory", type=Path)
        if name in ("platform", "fetch"):
            command.add_argument("--run", type=int, required=name == "fetch")
        if name == "platform":
            command.add_argument("--ensure", action="store_true")
            command.add_argument("--apple-runner", choices=("github", "blacksmith"), default="blacksmith")
            command.add_argument("--intel-macos", action="store_true")
        if name == "sign":
            command.add_argument("--platform-run", type=int, required=True)
            command.add_argument("--approve-sha256", required=True)
        if name in ("platform", "sign"):
            command.add_argument("--retry-failed", action="store_true",
                                 help="resume one failed attempt; never repeat an uncertain request")
        if name in ("cleanup", "abandon-transit", "fetch"):
            command.add_argument("--allow-moved", action="store_true",
                                 help="allow only old-candidate retrieval or transit deletion after main moves")
        if name == "fetch":
            command.add_argument("--output", type=Path, required=True)
    args = parser.parse_args(argv)
    try:
        from local_release import validate_receipt
        directory = args.directory.resolve()
        # Fetch and cleanup finish a signed release, which can already be the accepted latest baseline.
        if args.command in ("cleanup", "abandon-transit", "fetch") and args.allow_moved:
            from release import load
            receipt = load(directory / "receipt.json")
            if (receipt.get("schema") != 2 or receipt.get("kind") != "local-release"
                    or not re.fullmatch(r"[0-9a-f]{40}", receipt.get("commit", ""))):
                raise ReleaseError("Moved-candidate cleanup requires the exact saved local release receipt")
        else:
            receipt = validate_receipt(directory, accepted=args.command in ("fetch", "cleanup", "sign"))
        if args.command == "platform":
            if args.ensure:
                ensure_platform(directory, receipt["commit"], args.run, apple_runner=args.apple_runner,
                                intel_macos=args.intel_macos, retry_failed=args.retry_failed)
            elif args.run:
                platform(receipt["commit"], args.run)
            else:
                raise ReleaseError("Platform requires --run or --ensure")
            return 0
        if args.command == "sign":
            frozen = freeze(directory, receipt)
            ensure_signing(directory, receipt, Path(frozen["bundle"]), args.platform_run, args.approve_sha256,
                           retry_failed=args.retry_failed)
            return 0
        if args.command == "abandon-transit":
            path = directory / "handoff" / f"local-public-{receipt['commit']}.tar.gz"
            abandon_transit(directory, receipt, path, allow_moved=args.allow_moved)
            return 0
        with handoff_lock(directory / "handoff"):
            path = bundle(directory, receipt)
            if args.command == "bundle":
                print(f"{digest(path)}  {path}")
            elif args.command == "stage":
                stage(directory, receipt, path)
            elif args.command == "fetch":
                fetch(directory, receipt, path, args.run, args.output.resolve(), allow_moved=args.allow_moved)
            else:
                cleanup(directory, receipt, path, allow_moved=args.allow_moved)
    except (ReleaseError, OSError, ValueError, KeyError, tarfile.TarError, zlib.error,
            subprocess.CalledProcessError) as error:
        print(f"Handoff failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
