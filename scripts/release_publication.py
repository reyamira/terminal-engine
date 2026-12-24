"""Reconcile an approved final GitHub release without replacing remote bytes.

The coordinator supplies frozen public assets and a current-tip guard. Every external mutation records
its intent first. A missing asset can be retried safely because uploads never use --clobber; an uncertain
release creation fails closed. Read-only reconciliation never writes receipts or changes GitHub.
"""

import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import tempfile

from local_handoff import api, digest, endpoint, gh
from release import ReleaseError, load, save
from release_versions import parse_version


def require(condition, message):
    if not condition:
        raise ReleaseError(message)


def releases(tag):
    pages = api(endpoint("releases?per_page=100"), "--paginate", "--slurp")
    matches = [item for page in pages for item in page if item["tag_name"] == tag]
    require(len(matches) <= 1, f"Multiple final releases name {tag}")
    return matches[0] if matches else None


def tag_commit(tag):
    refs = api(endpoint("git/matching-refs/tags/" + tag))
    matches = [item for item in refs if item["ref"] == "refs/tags/" + tag]
    require(len(matches) <= 1, f"Multiple tag refs name {tag}")
    if not matches:
        return None
    target = matches[0]["object"]
    if target["type"] == "tag":
        target = api(endpoint("git/tags/" + target["sha"]))["object"]
    require(target["type"] == "commit", f"Tag {tag} does not name a commit")
    return target["sha"]


def remote_assets(release_id):
    pages = api(endpoint(f"releases/{release_id}/assets?per_page=100"), "--paginate", "--slurp")
    return [asset for page in pages for asset in page]


def verify_asset_metadata(asset, checksum, size):
    name = asset["name"]
    require(asset.get("state") == "uploaded" and asset.get("size") == size,
            f"Incomplete or changed final release asset: {name}")
    require(asset.get("digest") in (None, "sha256:" + checksum), f"Final asset metadata differs: {name}")


def verify_asset(asset, checksum, size):
    """API metadata alone is not proof: hash the actual authenticated download."""
    verify_asset_metadata(asset, checksum, size)
    name = asset["name"]
    with tempfile.TemporaryFile() as stream:
        gh("api", endpoint(f"releases/assets/{asset['id']}"),
           "--header", "Accept: application/octet-stream", output=stream)
        require(stream.tell() == size, f"Downloaded final asset size differs: {name}")
        stream.seek(0)
        require(hashlib.file_digest(stream, "sha256").hexdigest() == checksum,
                f"Downloaded final asset bytes differ: {name}")


def request(suffix, method, body):
    with tempfile.NamedTemporaryFile(mode="w") as stream:
        json.dump(body, stream)
        stream.flush()
        return api(endpoint(suffix), "--method", method, "--input", stream.name)


def github_release(tag, commit, assets, *, state_directory, guard, read_only=False, publish=False, notes=None):
    """Upload or publish only this frozen asset set; return observed, verified remote state."""
    require(re.fullmatch(r"[0-9a-f]{40}", commit), "Expected the full approved release commit")
    require(tag.startswith("v"), "Expected a version tag")
    version = tag[1:]
    *_, candidate = parse_version(version)
    require(assets, "Final release needs approved public assets")
    paths = {name: Path(path) for name, path in assets.items()}
    for name, path in paths.items():
        require(PurePosixPath(name).name == name and name not in ("", ".", "..") and "\\" not in name,
                "Final assets need unique plain filenames")
        require(path.name == name and path.is_file() and not path.is_symlink(),
                f"Missing, unsafe or renamed final asset: {name}")
    frozen = {name: {"sha256": digest(path), "size": path.stat().st_size} for name, path in sorted(paths.items())}
    identity = {"schema": 1, "tag": tag, "commit": commit, "assets": frozen, "notes": notes or ""}
    state_path = Path(state_directory) / "github-publication.json"
    state = load(state_path) if state_path.exists() else {**identity, "uploads": {}}
    require(all(state.get(key) == value for key, value in identity.items()),
            "Final publication receipt differs from the approved release")

    def persist():
        if not read_only:
            save(state_path, state)

    def mutation():
        require(not read_only, "Read-only reconciliation cannot mutate GitHub")
        guard()
        require(all(path.is_file() and not path.is_symlink() and digest(path) == frozen[name]["sha256"]
                    for name, path in paths.items()), "Approved final release bytes changed before mutation")
        current = tag_commit(tag)
        require(current in (None, commit), "Release tag changed before mutation")

    current = tag_commit(tag)
    require(current in (None, commit), f"Existing tag {tag} names another commit")
    release = releases(tag)
    if release is None:
        require(not state.get("id"), "Recorded final release disappeared; refusing recreation")
        if read_only:
            return {**identity, "id": None, "url": None, "published": False, "complete": False}
        require(not state.get("create_started"), "Final draft creation outcome is unknown; inspect GitHub before recovery")
        state["actor"] = api("user")["login"]
        state["create_started"] = True
        persist()
        mutation()
        release = request("releases", "POST", {"tag_name": tag, "target_commitish": commit,
                          "name": tag, "body": notes or "", "draft": True, "prerelease": candidate is not None})
        state["id"] = release["id"]
        persist()
    require(release["tag_name"] == tag and release.get("target_commitish") == commit
            and release.get("prerelease") == (candidate is not None) and release.get("name") == tag
            and (release.get("body") or "") == identity["notes"], "Final release identity changed")
    require(state.get("id", release["id"]) == release["id"], "Final release ID changed")
    if state.get("actor"):
        require((release.get("author") or {}).get("login") == state["actor"], "Final release actor changed")
    state["id"] = release["id"]
    persist()

    def own_starter(asset):
        name = asset["name"]
        intent = state["uploads"].get(name)
        require(release["draft"] and asset.get("state") == "starter" and asset.get("size") == 0
                and isinstance(intent, dict) and intent.get("state") == "upload-started"
                and intent.get("release_id") == release["id"] and intent.get("name") == name
                and intent.get("sha256") == frozen[name]["sha256"] and intent.get("size") == frozen[name]["size"]
                and intent.get("uploader") and (asset.get("uploader") or {}).get("login") == intent["uploader"],
                f"Unowned or nonempty interrupted final upload: {name}; refusing replacement")
        return intent

    def reconcile(verify_name=None):
        found = remote_assets(release["id"])
        names = [asset["name"] for asset in found]
        require(len(names) == len(set(names)) and set(names) <= set(paths),
                "Final release contains duplicate or unapproved assets")
        complete = set()
        for asset in found:
            name = asset["name"]
            if asset.get("state") == "starter":
                intent = own_starter(asset)
                if read_only:
                    continue
                intent["cleanup_started"] = asset["id"]
                persist()
                # An upload can finish after its driver loses the response. Never delete uploaded bytes.
                current = api(endpoint(f"releases/assets/{asset['id']}"))
                require(current.get("id") == asset["id"] and current.get("name") == name,
                        "Interrupted final upload identity changed")
                if current.get("state") == "starter":
                    own_starter(current)
                    mutation()
                    gh("api", endpoint(f"releases/assets/{asset['id']}"), "--method", "DELETE")
                    continue
                asset = current
            verify = verify_asset if verify_name is None or name == verify_name else verify_asset_metadata
            verify(asset, checksum=frozen[name]["sha256"], size=frozen[name]["size"])
            complete.add(name)
        return complete

    found = reconcile()
    missing = set(paths) - found
    require(release["draft"] or not missing, "Published final release is missing approved assets")
    if not read_only:
        for name in sorted(missing):
            state["uploads"][name] = {"state": "upload-started", "release_id": release["id"], "name": name,
                                      **frozen[name], "uploader": api("user")["login"]}
            persist()
            mutation()
            gh("release", "upload", tag, f"{paths[name]}#{name}", "--repo", "reyamira/terminal-engine")
            found = reconcile(verify_name=name)
            require(name in found, f"Final upload is not visible: {name}; resume to reconcile")
            state["uploads"][name]["state"] = "verified"
            persist()
        if publish and release["draft"]:
            if missing:
                found = reconcile()
            require(found == set(paths), "Final release has incomplete assets")
            state["publish_started"] = True
            persist()
            mutation()
            # Existing published_at is never backdated. Explicit recovery handles stale latest tags instead.
            release = request(f"releases/{release['id']}", "PATCH", {"draft": False,
                              "make_latest": "false" if candidate is not None else "true"})
    found = reconcile()
    published = release["draft"] is False
    if published:
        require(tag_commit(tag) == commit, "Published release tag differs from the approved commit")
    result = {**identity, "id": release["id"], "url": release.get("html_url"),
              "published": published, "complete": found == set(paths)}
    state["published"] = published
    persist()
    return result
