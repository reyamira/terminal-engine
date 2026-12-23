#!/usr/bin/env python3
"""Explicit public-only draft staging and signed offline release retrieval."""

import argparse
import contextlib
import fcntl
import gzip
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import subprocess
import sys
import tarfile
import tempfile
import zlib

sys.dont_write_bytecode = True
from release import REPOSITORY, ROOT, ReleaseError, save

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
    directory.mkdir(parents=True, exist_ok=True)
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
    state = directory / "handoff/stage.json"
    old = json.loads(state.read_text()) if state.exists() else None
    if old is not None and (old.get("deleted") or old.get("commit") != receipt["commit"]
                            or old.get("bundle_sha256") != digest(path)
                            or old.get("asset_name") != path.name):
        raise ReleaseError("Staging receipt differs or was already deleted; refusing changes")
    refuse_existing_tag(receipt["commit"])
    release = find_draft(receipt["commit"])
    if old is not None and (release is None or old.get("release_id") != release["id"]):
        raise ReleaseError("Recorded transit draft changed or disappeared; refusing recreation")
    if release is None:
        with tempfile.NamedTemporaryFile(mode="wb", dir=directory / "handoff") as request:
            request.write(json_bytes(staging_identity(receipt["commit"])))
            request.flush()
            release = api(endpoint("releases"), "--method", "POST", "--input", request.name)
    assets = api(endpoint(f"releases/{release['id']}/assets?per_page=100"))
    if len(assets) > 1 or (assets and assets[0].get("name") != path.name):
        raise ReleaseError("Unexpected staging assets; refusing changes")
    if not assets or (old is None and assets[0].get("state") == "starter"):
        intent = {"schema": 1, "commit": receipt["commit"], "release_id": release["id"],
                  "asset_name": path.name, "bundle_sha256": digest(path), "uploader": api("user")["login"]}
        if assets:
            remove_interrupted_upload(directory, intent, release, assets[0])
            assets = api(endpoint(f"releases/{release['id']}/assets?per_page=100"))
    if not assets:
        save(directory / "handoff/upload.json", intent)
        # No --clobber: a concurrent upload fails closed.
        gh("release", "upload", release["tag_name"], path, "--repo", REPOSITORY)
        assets = api(endpoint(f"releases/{release['id']}/assets?per_page=100"))
    if len(assets) != 1:
        raise ReleaseError("Expected exactly one public staging bundle")
    validate_asset(assets[0], path)
    record = {"schema": 1, "commit": receipt["commit"], "tag": release["tag_name"],
              "release_id": release["id"], "asset_id": assets[0]["id"],
              "bundle_sha256": digest(path), "asset_name": path.name}
    if old is not None:
        if any(old.get(key) != value for key, value in record.items()):
            raise ReleaseError("Staging receipt differs; refusing replacement")
        record = old
    save(state, record)
    print(json.dumps(record, indent=2, sort_keys=True))
    print("Dispatch sign-local.yml manually with the asset ID and bundle SHA256 above. "
          "Set platform_run to the ID of the successful hosted platform run.")
    print("Never publish the transit draft. Delete it after a verified signed fetch.")


def platform(commit, run_id):
    """Check hosted evidence before dispatch. The signing workflow repeats this check."""
    from verify_local_release import platform_evidence
    run = api(endpoint(f"actions/runs/{run_id}"))
    pages = api(endpoint(f"actions/runs/{run_id}/jobs?filter=all&per_page=100"), "--paginate", "--slurp")
    print(json.dumps(platform_evidence(run, pages, commit), indent=2, sort_keys=True))
    print("The hosted platform evidence matches this exact commit.")


def fetch(directory, receipt, path, run_id, output):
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
            or workflow["status"] != "completed" or workflow["conclusion"] != "success"):
        raise ReleaseError("Require a successful exact-source sign-local.yml dispatch on main")
    from verify_local_release import verify_signed

    def verify(path):
        # The signing workflow at this commit always records the combined evidence.
        if "release_evidence" not in verify_signed(path, receipt["commit"], checksum):
            raise ReleaseError("Signed release has no combined local and hosted evidence")

    if output.exists():
        verify(output)
    else:
        output.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix=".signed-local-", dir=output.parent) as temporary:
            signed = Path(temporary) / "payload"
            gh("run", "download", run_id, "--repo", REPOSITORY, "--name",
               f"signed-local-release-{receipt['commit']}", "--dir", signed)
            verify(signed)
            signed.rename(output)
    if record is not None:
        record["verified_run"] = run_id
        record["verified_output"] = str(output)
        save(state, record)
    print(f"Verified signed offline release without rebuilding: {output}")
    print("Delete the transit draft explicitly with `release.py handoff cleanup DIR`.")


def cleanup(directory, receipt, path):
    state = directory / "handoff/stage.json"
    record = json.loads(state.read_text())
    if (record.get("commit") != receipt["commit"] or record.get("bundle_sha256") != digest(path)
            or not record.get("verified_run") or not record.get("verified_output")):
        raise ReleaseError("Fetch and verify the signed offline bundle before deleting its transit draft")
    from verify_local_release import verify_signed
    verify_signed(Path(record["verified_output"]), receipt["commit"], digest(path))
    release = find_draft(receipt["commit"])
    refuse_existing_tag(receipt["commit"])
    if release is not None:
        if record["release_id"] != release["id"]:
            raise ReleaseError("Transit draft identity changed; refusing deletion")
        assets = api(endpoint(f"releases/{release['id']}/assets?per_page=100"))
        if len(assets) != 1 or assets[0]["id"] != record["asset_id"]:
            raise ReleaseError("Transit assets changed; refusing deletion")
        validate_asset(assets[0], path)
        gh("api", endpoint(f"releases/{release['id']}"), "--method", "DELETE")
    record["deleted"] = True
    save(state, record)
    print("Deleted the signing transit draft; no public release or tag changed.")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name, help_text in (("platform", "check hosted platform evidence for this commit; read-only"),
                            ("bundle", "prepare deterministic public-only bundle; never upload"),
                            ("stage", "UPLOAD public bundle to a separate signing transit draft"),
                            ("fetch", "download and verify a signed offline bundle; never rebuild"),
                            ("cleanup", "DELETE only the verified signing transit draft")):
        command = commands.add_parser(name, help=help_text)
        command.add_argument("directory", type=Path)
        if name in ("platform", "fetch"):
            command.add_argument("--run", type=int, required=True)
        if name == "fetch":
            command.add_argument("--output", type=Path, required=True)
    args = parser.parse_args(argv)
    try:
        from local_release import validate_receipt
        directory = args.directory.resolve()
        # Fetch and cleanup finish a signed release, which can already be the accepted latest baseline.
        receipt = validate_receipt(directory, accepted=args.command in ("fetch", "cleanup"))
        if args.command == "platform":
            platform(receipt["commit"], args.run)
            return 0
        with handoff_lock(directory / "handoff"):
            path = bundle(directory, receipt)
            if args.command == "bundle":
                print(f"{digest(path)}  {path}")
            elif args.command == "stage":
                stage(directory, receipt, path)
            elif args.command == "fetch":
                fetch(directory, receipt, path, args.run, args.output.resolve())
            else:
                cleanup(directory, receipt, path)
    except (ReleaseError, OSError, ValueError, KeyError, tarfile.TarError, zlib.error,
            subprocess.CalledProcessError) as error:
        print(f"Handoff failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
