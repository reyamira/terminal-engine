"""Reconcile an unpublished signing transit before abandoning an old candidate."""

import json
from pathlib import Path

from release import ReleaseError
from local_release_state import save

RETRIEVE_JOBS = {"Retrieve the approved draft asset without repository code"}
VERIFY_JOBS = {"Verify approved local bytes without signing rights"}
SIGN_JOBS = {"Sign only independently verified digests of the approved imported bytes",
             "Sign only the approved imported bytes"}
ATTEST_STEPS = {"Attest verified subject digests with local origin, not SLSA build provenance",
                "Attest local origin, not SLSA build provenance"}


def listing(pages, key):
    records = [item for page in pages for item in page[key]]
    if not pages or len(records) != pages[0]["total_count"]:
        raise ReleaseError(f"Incomplete signing {key}; refusing ambiguous abandonment")
    return records


def quiet_signing(directory, receipt, record, actor):
    from local_handoff import api, endpoint
    from local_handoff_runs import SIGN_WORKFLOW, require_run, runs

    commit = receipt["commit"]
    state = directory / "handoff/sign.json"
    saved = json.loads(state.read_text()) if state.exists() else None
    candidates = {run["id"]: run for run in runs(SIGN_WORKFLOW, commit)}
    if saved is not None:
        inputs = saved.get("inputs", {})
        if (saved.get("commit") != commit or saved.get("actor") != actor
                or saved.get("workflow") != SIGN_WORKFLOW or inputs.get("commit") != commit
                or inputs.get("asset_id") != str(record.get("asset_id"))
                or inputs.get("bundle_sha256") != record["bundle_sha256"] or inputs.get("approve") is not True):
            raise ReleaseError("Saved signing dispatch differs from the abandoned transit")
        matching = [run for run in candidates.values()
                    if run.get("display_title", "").endswith(" / request " + saved["request_id"])]
        if saved.get("run_id"):
            current = api(endpoint(f"actions/runs/{saved['run_id']}"))
            if matching and any(run["id"] != current["id"] for run in matching):
                raise ReleaseError("The saved signing request has conflicting runs")
            candidates[current["id"]] = current
        elif len(matching) > 1 or (not matching and saved.get("phase") != "prepared"):
            raise ReleaseError("Signing dispatch outcome is ambiguous; resolve it before abandonment")
    retry_path = directory / "handoff/sign-retry.json"
    retry = json.loads(retry_path.read_text()) if retry_path.exists() else None
    signed = []
    for listed_run in candidates.values():
        run = api(endpoint(f"actions/runs/{listed_run['id']}"))
        require_run(run, commit, SIGN_WORKFLOW, actor)
        if run["status"] != "completed":
            raise ReleaseError(f"Signing run {run['id']} is active; refusing transit deletion")
        if retry and (retry.get("run_id") == run["id"] and run["run_attempt"] <= retry.get("attempt", 0)):
            raise ReleaseError("Signing rerun outcome is ambiguous; resolve it before abandonment")
        artifacts = listing(api(endpoint(f"actions/runs/{run['id']}/artifacts?per_page=100"),
                                "--paginate", "--slurp"), "artifacts")
        signatures = [item for item in artifacts if item["name"].startswith(f"signed-local-release-{commit}")]
        jobs = listing(api(endpoint(f"actions/runs/{run['id']}/jobs?filter=all&per_page=100"),
                           "--paginate", "--slurp"), "jobs")
        if any(job["name"] not in RETRIEVE_JOBS | VERIFY_JOBS | SIGN_JOBS for job in jobs):
            raise ReleaseError("Unknown signing job identity; refusing to assume that no signature exists")
        attempted_signature = any(job["name"] in SIGN_JOBS and
                                  any(step["name"] in ATTEST_STEPS and step.get("conclusion") != "skipped"
                                      for step in job.get("steps", [])) for job in jobs)
        if signatures or attempted_signature or run.get("conclusion") == "success":
            signed.append(run)
    if retry is not None and retry.get("run_id") not in candidates:
        raise ReleaseError("The saved signing rerun has no authoritative run; refusing abandonment")
    return signed


def abandon_transit(directory, receipt, path, *, allow_moved=False):
    """Delete only this owned draft after authoritative signing reconciliation. Publish nothing."""
    from local_handoff import (api, cleanup, digest, endpoint, fetch, find_draft, handoff_lock,
                               public_files, public_manifest, refuse_existing_tag, trusted_context,
                               validate_asset, validate_bundle, gh)
    from local_release import source

    directory, path = Path(directory), Path(path)
    actor = trusted_context(source() if allow_moved else receipt["commit"])
    checksum = digest(path)
    validate_bundle(path, public_manifest(receipt, public_files(directory, receipt)))
    with handoff_lock(directory / "handoff"):
        state = directory / "handoff/stage.json"
        record = json.loads(state.read_text()) if state.exists() else None
        upload_path = directory / "handoff/upload.json"
        upload = json.loads(upload_path.read_text()) if upload_path.exists() else None
        release = find_draft(receipt["commit"])
        refuse_existing_tag(receipt["commit"])
        if record is None:
            if (upload is None or upload.get("commit") != receipt["commit"]
                    or upload.get("bundle_sha256") != checksum or upload.get("asset_name") != path.name
                    or upload.get("uploader") != actor):
                raise ReleaseError("Transit upload outcome has no matching owned receipt")
            record = {"schema": 1, "commit": receipt["commit"], "actor": actor, "asset_name": path.name,
                      "bundle_sha256": checksum, "release_id": upload["release_id"], "asset_id": None}
        if (record.get("commit") != receipt["commit"] or record.get("bundle_sha256") != checksum
                or record.get("actor") != actor or record.get("asset_name") != path.name):
            raise ReleaseError("The abandoned transit differs from its saved source, actor or exact bundle")
        starter = None
        if release is not None:
            if release["id"] != record["release_id"] or (release.get("author") or {}).get("login") != actor:
                raise ReleaseError("The transit draft identity or owner changed")
            assets = api(endpoint(f"releases/{release['id']}/assets?per_page=100"))
            if len(assets) > 1 or (not assets and record.get("asset_id") is not None):
                raise ReleaseError("The transit draft assets changed")
            if assets:
                asset = assets[0]
                if (record.get("asset_id") not in (None, asset["id"])
                        or (asset.get("uploader") or {}).get("login") != actor):
                    raise ReleaseError("The transit asset identity or uploader changed")
                if asset.get("state") == "starter":
                    starter = asset
                else:
                    validate_asset(asset, path)
                record["asset_id"] = asset["id"]
        save(state, record)
        signatures = quiet_signing(directory, receipt, record, actor)
        if starter is not None:
            expected_upload = {"schema": 1, "commit": receipt["commit"], "release_id": record["release_id"],
                               "asset_name": path.name, "bundle_sha256": checksum, "uploader": actor}
            if upload != expected_upload:
                raise ReleaseError("The starter asset has no matching owned upload intent")
            if starter.get("size") != 0:
                raise ReleaseError("The starter asset contains bytes; refusing placeholder cleanup")
            if signatures or record.get("verified_run"):
                raise ReleaseError("A starter asset cannot replace independently verified signing bytes")
        if record.get("verified_run"):
            return cleanup(directory, receipt, path, allow_moved=allow_moved)
        if signatures:
            if len(signatures) != 1:
                raise ReleaseError("Multiple signing outputs require independent reconciliation before abandonment")
            run = signatures[0]
            output = directory / "handoff/recovered-signed"
            fetch(directory, receipt, path, run["id"], output, allow_moved=allow_moved)
            quiet_signing(directory, receipt, json.loads(state.read_text()), actor)
            return cleanup(directory, receipt, path, allow_moved=allow_moved)
        if release is not None:
            # Check live state once more immediately before the only remote mutation.
            quiet_signing(directory, receipt, record, actor)
            if starter is not None:
                # An upload can complete after listing. Never treat received bytes as an empty placeholder.
                live = api(endpoint(f"releases/assets/{starter['id']}"))
                if (live.get("id") != starter["id"] or live.get("name") != path.name
                        or (live.get("uploader") or {}).get("login") != actor):
                    raise ReleaseError("The starter asset identity or uploader changed")
                if live.get("state") == "starter":
                    if live.get("size") != 0:
                        raise ReleaseError("The starter asset contains bytes; refusing placeholder cleanup")
                else:
                    validate_asset(live, path)
            current = find_draft(receipt["commit"])
            if current != release:
                raise ReleaseError("The transit draft changed during abandonment")
            refuse_existing_tag(receipt["commit"])
            gh("api", endpoint(f"releases/{release['id']}"), "--method", "DELETE")
        record["deleted"] = True
        record["abandoned_unsigned"] = True
        save(state, record)
        return record
