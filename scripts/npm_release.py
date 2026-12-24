#!/usr/bin/env python3
"""Select the npm package of a published stable release, and confirm its publication. Never publish.

`select` trusts only a tarball with a valid local-origin signature for the release commit on main.
The package is opened only after that, and its contents are never executed. Both commands need Python 3.11+.
"""

import argparse
import base64
import hashlib
import http.client
import json
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import time
import urllib.parse
import urllib.request

sys.dont_write_bytecode = True
from hosted_release import MIB, REPOSITORY, require
from local_handoff import api, digest, endpoint, gh
from release_versions import parse_version
from verify_local_release import verify_attestation

PACKAGE = "@reyamira/terminal-engine"
REGISTRY = "https://registry.npmjs.org/"
# npm accepts a trusted publication only if the package names this repository. npm adds "git+" during the upload.
REPOSITORY_URL = f"https://github.com/{REPOSITORY}.git"
ATTESTATION = "attestation.jsonl"
MAX_PACKAGE = 256 * MIB
MAX_METADATA = 64 * MIB
# The registry sends no event. Its CDN can keep old metadata for 5 minutes.
WAIT_SECONDS = 15 * 60
POLL_SECONDS = 15


def stable(version):
    """Return the numbers of a stable version. A release candidate must not become `latest`."""
    *numbers, candidate = parse_version(version)
    require(candidate is None, f"Only stable releases are published to npm: {version}")
    return tuple(numbers)


def archive_name(version):
    return f"{PACKAGE.lstrip('@').replace('/', '-')}-{version}.tgz"


def tarball_url(version):
    return f"{REGISTRY}{PACKAGE}/-/{PACKAGE.partition('/')[2]}-{version}.tgz"


def integrity(data):
    return "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()


def release_commit(tag, main):
    """Resolve the tag once, bound to the exact approved current-main candidate."""
    require(re.fullmatch(r"[0-9a-f]{40}", main), "Expected the exact approved main commit")
    target = api(endpoint(f"git/ref/tags/{tag}"))["object"]
    if target["type"] == "tag":
        target = api(endpoint(f"git/tags/{target['sha']}"))["object"]
    commit = target["sha"]
    require(target["type"] == "commit" and re.fullmatch(r"[0-9a-f]{40}", commit), f"Tag {tag} names no commit")
    require(commit == main, f"The commit of {tag} differs from the approved candidate: {commit}")
    return commit


def safe_retry(jobs, state):
    """Permit a fresh attempt only when no immutable upload ran, or exact bytes need tag repair."""
    if state == "stale-latest":
        return True
    if state != "missing":
        return False
    publications = [job for job in jobs if job.get("name") == "Publish the exact verified bytes"]
    if len(publications) != 1 or publications[0].get("status") != "completed":
        return False
    job, = publications
    if job.get("conclusion") == "skipped":
        return True
    steps = [step for step in job.get("steps", [])
             if step.get("name") == "Publish through the official npm trusted publisher"]
    return (len(steps) == 1 and steps[0].get("status") == "completed"
            and steps[0].get("conclusion") == "skipped")


def download_asset(assets, name, limit, directory):
    found = [asset for asset in assets if asset["name"] == name]
    require(len(found) == 1, f"The release needs exactly one asset {name}")
    asset, = found
    require(asset["state"] == "uploaded" and 0 < asset["size"] <= limit, f"Invalid release asset: {name}")
    path = directory / name
    with path.open("xb") as stream:
        gh("api", endpoint(f"releases/assets/{asset['id']}"),
           "--header", "Accept: application/octet-stream", output=stream)
    require(asset["digest"] == "sha256:" + digest(path), f"Downloaded asset differs from its digest: {name}")
    return path


def require_identity(path, version):
    with tarfile.open(path, "r:gz") as archive:
        members = [member for member in archive if member.name == "package/package.json"]
        require(len(members) == 1 and members[0].isfile() and members[0].size <= MIB, "Invalid npm package metadata")
        package = json.load(archive.extractfile(members[0]))
    require((package["name"], package["version"]) == (PACKAGE, version),
            f"The npm package is not {PACKAGE} {version}")
    # Other publishConfig entries can select another registry or tag.
    require(not package.get("private") and package.get("publishConfig") == {"access": "public"},
            "The npm package has unexpected publication settings")
    require(package["repository"]["url"] == REPOSITORY_URL, f"The npm package must name {REPOSITORY_URL}")
    require(not any(key.startswith("_") for key in package),
            "The npm package contains private npm metadata")
    return package


def fetch(url, limit):
    request = urllib.request.Request(url, headers={"User-Agent": "terminal-engine-release-driver/1"})
    with urllib.request.urlopen(request, timeout=30) as response:
        data = response.read(limit + 1)
    require(len(data) <= limit, f"Registry response is too large: {url}")
    return data


def registry_metadata():
    return json.loads(fetch(REGISTRY + urllib.parse.quote(PACKAGE, safe="@"), MAX_METADATA))


def published(metadata, version, expected):
    """Report whether npm has this version. Another package under this version is a permanent error."""
    entry = metadata["versions"].get(version)
    if entry is None:
        return False
    require(entry["dist"]["integrity"] == expected and entry["dist"]["tarball"] == tarball_url(version),
            f"npm already has a different {PACKAGE} {version}")
    return True


def select(tag, main, output, recover_latest=False):
    """Download and verify the package of a release. Return the facts that the later jobs need."""
    require(tag.startswith("v"), f"Expected a release tag such as v2.0.1: {tag}")
    version = tag.removeprefix("v")
    numbers = stable(version)
    release = api(endpoint(f"releases/tags/{tag}"))
    require(release["tag_name"] == tag and release["draft"] is False and release["prerelease"] is False,
            f"{tag} is not a published stable release")
    commit = release_commit(tag, main)
    assets = api(endpoint(f"releases/{release['id']}/assets?per_page=100"))
    output.mkdir(parents=True)
    package = download_asset(assets, archive_name(version), MAX_PACKAGE, output)
    verify_attestation(package, download_asset(assets, ATTESTATION, MIB, output), commit)
    require_identity(package, version)
    expected = integrity(package.read_bytes())
    metadata = registry_metadata()
    latest = metadata.get("dist-tags", {}).get("latest")
    require(latest is None or parse_version(latest)[:3] <= numbers,
            f"npm already has the newer version {latest} as latest")
    exists = published(metadata, version, expected)
    if exists:
        verify(version, digest(package), expected, require_latest=False)
    stale = exists and latest != version
    require(not stale or recover_latest,
            f"npm has the exact version but latest is {latest}; explicitly request recover_latest")
    return {"commit": commit, "version": version, "archive": package.name, "sha256": digest(package),
            "integrity": expected, "publish": str(not exists).lower(),
            "recover_latest": str(stale and recover_latest).lower()}


def publication_state(version, sha256, expected):
    """Read the exact immutable version and latest independently. Never mutate the registry."""
    stable(version)
    require(re.fullmatch(r"[0-9a-f]{64}", sha256), "Expected the frozen npm SHA256")
    metadata = registry_metadata()
    if not published(metadata, version, expected):
        return "missing"
    data = fetch(tarball_url(version), MAX_PACKAGE)
    require(hashlib.sha256(data).hexdigest() == sha256 and integrity(data) == expected,
            f"The public npm tarball differs from the release: {version}")
    latest = metadata.get("dist-tags", {}).get("latest")
    if latest == version:
        return "published"
    if latest is not None and stable(latest) > stable(version):
        return "superseded"
    return "stale-latest"


def verify(version, sha256, expected, *, require_latest=True):
    state = publication_state(version, sha256, expected)
    require(state != "missing", f"npm does not have {PACKAGE} {version}")
    require(not require_latest or state == "published",
            f"npm {version} is {state}; explicitly recover latest without republishing")
    return state


def missing_publication(version, sha256, expected):
    """Return what is not visible yet, or None after checking the public bytes."""
    metadata = registry_metadata()
    if not published(metadata, version, expected):
        return f"{version} is not visible"
    latest = metadata["dist-tags"]["latest"]
    require(stable(latest) <= stable(version), f"npm already has the newer version {latest} as latest")
    if latest != version:
        return f"latest is still {latest}"
    data = fetch(tarball_url(version), MAX_PACKAGE)
    require(hashlib.sha256(data).hexdigest() == sha256 and integrity(data) == expected,
            f"The public npm tarball differs from the release: {version}")
    return None


def confirm(version, sha256, expected):
    stable(version)
    deadline = time.monotonic() + WAIT_SECONDS
    while True:
        try:
            missing = missing_publication(version, sha256, expected)
        except (OSError, http.client.HTTPException) as error:
            missing = f"registry request failed: {error}"
        if missing is None:
            return
        print(f"Waiting for npm: {missing}", flush=True)
        require(time.monotonic() + POLL_SECONDS < deadline,
                f"npm did not show the release within {WAIT_SECONDS // 60} minutes: {missing}")
        time.sleep(POLL_SECONDS)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    selection = commands.add_parser("select", help="download and verify the signed npm package of a stable release")
    selection.add_argument("tag")
    selection.add_argument("--main", required=True, help="exact approved candidate commit at current main")
    selection.add_argument("--output", type=Path, required=True, help="new directory for the package and its signature")
    confirmation = commands.add_parser("confirm", help="wait until npm serves exactly these bytes as latest")
    selection.add_argument("--recover-latest", action="store_true",
                           help="explicitly repair a stale latest tag of an existing exact version")
    confirmation.add_argument("version")
    confirmation.add_argument("--sha256", required=True)
    confirmation.add_argument("--integrity", required=True)
    args = parser.parse_args()
    try:
        if args.command == "select":
            for name, value in select(args.tag, args.main, args.output, args.recover_latest).items():
                print(f"{name}={value}")
        else:
            confirm(args.version, args.sha256, args.integrity)
            print(f"npm serves the exact release bytes as latest: {PACKAGE} {args.version}, {args.integrity}")
    except (OSError, ValueError, KeyError, TypeError, tarfile.TarError, http.client.HTTPException,
            subprocess.CalledProcessError) as error:
        parser.exit(1, f"npm release check failed: {error}\n")


if __name__ == "__main__":
    main()
