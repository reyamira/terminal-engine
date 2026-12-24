"""Exact-source hosted dispatch, discovery and recovery for local releases."""

import json
from pathlib import Path
import re
import time
import uuid

from local_release_state import save
from release import ReleaseError

CI_WORKFLOW = ".github/workflows/ci.yml"
SIGN_WORKFLOW = ".github/workflows/sign-local.yml"


class DispatchPending(ReleaseError):
    def __init__(self, record):
        self.record = {"id": None, "dispatch_pending": True, "head_sha": record["commit"],
                       "request_id": record["request_id"]}
        super().__init__("Dispatch outcome is not yet visible. Resume to discover the saved request; "
                         "do not dispatch it again")


def trusted_context(commit, require_actor=True):
    from local_handoff import api, endpoint
    from local_release import source
    from release import ReleaseError

    if source(commit) != commit or api(endpoint("git/ref/heads/main"))["object"]["sha"] != commit:
        raise ReleaseError("Release operations require clean HEAD at the current upstream main tip")
    approver = api(endpoint("actions/variables/LOCAL_RELEASE_APPROVER")).get("value", "")
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9-]{0,38}", approver):
        raise ReleaseError("Configure LOCAL_RELEASE_APPROVER before local signing")
    if require_actor and api("user").get("login") != approver:
        raise ReleaseError("The authenticated GitHub actor differs from LOCAL_RELEASE_APPROVER")
    return approver


def require_run(run, commit, workflow, actor):
    from release import REPOSITORY, ReleaseError

    if (run.get("path") != workflow or run.get("event") != "workflow_dispatch"
            or run.get("head_branch") != "main" or run.get("head_sha") != commit
            or (run.get("head_repository") or {}).get("full_name") != REPOSITORY
            or (run.get("actor") or {}).get("login") != actor
            or (run.get("triggering_actor") or {}).get("login") != actor
            or type(run.get("id")) is not int or run["id"] <= 0
            or type(run.get("run_attempt")) is not int or run["run_attempt"] <= 0):
        raise ReleaseError("Hosted run source, actor, workflow or attempt differs from the approved candidate")
    return run


def runs(workflow, commit):
    from local_handoff import api, endpoint

    pages = api(endpoint(f"actions/workflows/{Path(workflow).name}/runs?event=workflow_dispatch"
                         f"&branch=main&head_sha={commit}&per_page=100"), "--paginate", "--slurp")
    records = [run for page in pages for run in page["workflow_runs"]]
    if not pages or len(records) != pages[0]["total_count"]:
        raise ReleaseError("Incomplete hosted run list; refusing ambiguous dispatch recovery")
    return records


def find_request(workflow, commit, request_id, *, timeout=0):
    # GitHub has no run-created watcher before a run ID exists. Bound this discovery fallback to one deadline.
    marker = " / request " + request_id
    deadline = time.monotonic() + timeout
    while True:
        matches = [run for run in runs(workflow, commit) if run.get("display_title", "").endswith(marker)]
        if len(matches) > 1:
            raise ReleaseError("The dispatch request has multiple hosted runs; refusing ambiguous recovery")
        if matches:
            return matches[0]
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return None
        time.sleep(min(1, remaining))


def dispatch(state_path, commit, workflow, inputs, actor, *, wait=True):
    """Record dispatch intent first; recover the same request after a lost response.

    GitHub has no idempotency key for workflow dispatch. An uncertain request must never be sent twice.
    A resume discovers the unique request in the run title instead of submitting another build or signing job.
    """
    from local_handoff import api, endpoint, gh
    from release import ReleaseError

    state_path = Path(state_path)
    expected = {"schema": 1, "commit": commit, "workflow": workflow, "actor": actor, "inputs": inputs}
    if state_path.exists():
        record = json.loads(state_path.read_text())
        if any(record.get(key) != value for key, value in expected.items()):
            raise ReleaseError("Saved dispatch belongs to different source, inputs or actor")
    else:
        record = {**expected, "request_id": uuid.uuid4().hex, "phase": "prepared"}
        save(state_path, record)
    if record.get("run_id"):
        run = api(endpoint(f"actions/runs/{record['run_id']}"))
    else:
        run = find_request(workflow, commit, record["request_id"])
        if run is None and record["phase"] == "prepared":
            if trusted_context(commit) != actor:
                raise ReleaseError("The configured approving actor changed before dispatch")
            record["phase"] = "dispatching"
            save(state_path, record)
            arguments = ["workflow", "run", Path(workflow).name, "--ref", "main", "--repo"]
            from release import REPOSITORY
            arguments.append(REPOSITORY)
            for name, value in {**inputs, "request_id": record["request_id"]}.items():
                arguments += ["--raw-field", f"{name}={str(value).lower() if isinstance(value, bool) else value}"]
            gh(*arguments)
        if run is None:
            run = find_request(workflow, commit, record["request_id"], timeout=30 if wait else 0)
        if run is None:
            raise DispatchPending(record)
        require_run(run, commit, workflow, actor)
        record.update(phase="dispatched", run_id=run["id"])
        save(state_path, record)
    require_run(run, commit, workflow, actor)
    if record.get("attempt", 0) > run["run_attempt"]:
        raise ReleaseError("Hosted dispatch attempt moved backwards")
    record["attempt"] = run["run_attempt"]
    save(state_path, record)
    return run


def completed(run, commit, workflow, actor):
    from local_handoff import api, endpoint, gh
    from release import REPOSITORY, ReleaseError

    if run["status"] != "completed":
        gh("run", "watch", run["id"], "--repo", REPOSITORY, "--exit-status")
        run = api(endpoint(f"actions/runs/{run['id']}"))
    require_run(run, commit, workflow, actor)
    if run.get("status") != "completed" or run.get("conclusion") != "success":
        raise ReleaseError(f"Hosted run {run['id']} did not succeed; resume after rerunning its failed jobs")
    return run


def rerun_failed(run, state_path, commit, workflow, actor, *, all_jobs=False, guard=None):
    """Resume one failed attempt once. Persist intent before GitHub can accept the rerun."""
    from local_handoff import api, endpoint, gh
    from release import REPOSITORY

    require_run(run, commit, workflow, actor)
    if run["status"] != "completed" or run["conclusion"] == "success":
        return run
    expected = {"schema": 1, "run_id": run["id"], "attempt": run["run_attempt"],
                "commit": commit, "workflow": workflow, "actor": actor, "all_jobs": all_jobs}
    previous = json.loads(state_path.read_text()) if state_path.exists() else None
    if previous != expected:
        if previous is not None and (any(previous.get(key) != expected[key]
                                        for key in ("run_id", "commit", "workflow", "actor", "all_jobs"))
                                     or previous.get("attempt", 0) >= run["run_attempt"]):
            raise ReleaseError("Saved rerun belongs to another candidate, actor or newer attempt")
        if trusted_context(commit) != actor:
            raise ReleaseError("The configured approving actor changed before rerun")
        if guard is not None:
            guard()
        current = api(endpoint(f"actions/runs/{run['id']}"))
        require_run(current, commit, workflow, actor)
        if (current["run_attempt"] != run["run_attempt"] or current["status"] != "completed"
                or current.get("conclusion") != run.get("conclusion")):
            raise ReleaseError("The hosted attempt changed before rerun; inspect it before resuming")
        save(state_path, expected)
        arguments = ["run", "rerun", run["id"], "--repo", REPOSITORY]
        if not all_jobs:
            arguments.append("--failed")
        gh(*arguments)
    # GitHub exposes no attempt-start event. Wait only for this requested attempt, with one bounded deadline.
    deadline = time.monotonic() + 30
    while True:
        current = api(endpoint(f"actions/runs/{run['id']}"))
        require_run(current, commit, workflow, actor)
        if current["run_attempt"] > run["run_attempt"]:
            return current
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise ReleaseError("Rerun outcome is not yet visible; resume the saved request without resubmitting")
        time.sleep(min(1, remaining))


def ensure_platform(directory, commit, run_id=None, *, apple_runner="blacksmith", intel_macos=False,
                    wait=True, retry_failed=False):
    from local_handoff import api, endpoint, handoff_lock
    from verify_local_release import platform_evidence
    from release import ReleaseError

    if isinstance(commit, dict):
        commit = commit["commit"]
    actor = trusted_context(commit)
    state = Path(directory) / "handoff/platform.json"
    with handoff_lock(state.parent):
        run = api(endpoint(f"actions/runs/{run_id}")) if run_id is not None else None
        if run is None and not state.exists():
            # Reuse only fully verified coverage. A green run with skipped platform jobs proves nothing.
            for candidate in runs(CI_WORKFLOW, commit):
                if candidate.get("status") != "completed" or candidate.get("conclusion") != "success":
                    continue
                try:
                    require_run(candidate, commit, CI_WORKFLOW, actor)
                    pages = api(endpoint(f"actions/runs/{candidate['id']}/jobs?filter=all&per_page=100"),
                                "--paginate", "--slurp")
                    evidence = platform_evidence(candidate, pages, commit, expected_actor=actor)
                    if intel_macos and not any(name == "native-macos-x64" or "intel" in name
                                               for name in evidence["jobs"]):
                        continue
                except (ValueError, ReleaseError):
                    continue
                run = candidate
                break
        if run is None:
            try:
                run = dispatch(state, commit, CI_WORKFLOW,
                               {"mode": "platform", "apple_runner": apple_runner, "intel_macos": intel_macos},
                               actor, wait=wait)
            except DispatchPending as pending:
                if wait:
                    raise
                return pending.record
        require_run(run, commit, CI_WORKFLOW, actor)
        if retry_failed:
            run = rerun_failed(run, state.with_name("platform-retry.json"), commit, CI_WORKFLOW, actor)
        if wait:
            run = completed(run, commit, CI_WORKFLOW, actor)
            pages = api(endpoint(f"actions/runs/{run['id']}/jobs?filter=all&per_page=100"), "--paginate", "--slurp")
            evidence = platform_evidence(run, pages, commit, expected_actor=actor)
            if intel_macos and not any(name == "native-macos-x64" or "intel" in name
                                       for name in evidence["jobs"]):
                raise ReleaseError("The selected platform run does not prove requested Intel macOS coverage")
            run = {**run, "platform_evidence": evidence}
        return run


def ensure_signing(directory, receipt, path, platform_run, approved_sha256, *, wait=True, retry_failed=False):
    from local_handoff import api, digest, endpoint, handoff_lock, stage
    from release import ReleaseError

    commit = receipt["commit"]
    actor = trusted_context(commit)
    if digest(path) != approved_sha256:
        raise ReleaseError("Signing approval must bind the exact independently checked frozen bundle digest")
    platform_run = platform_run["id"] if isinstance(platform_run, dict) else int(platform_run)
    ensure_platform(directory, commit, platform_run, retry_failed=retry_failed)
    with handoff_lock(Path(directory) / "handoff"):
        stage_path = Path(directory) / "handoff/stage.json"
        staged = json.loads(stage_path.read_text()) if stage_path.exists() else {}
        if staged.get("verified_run"):
            if (staged.get("commit") != commit or staged.get("bundle_sha256") != approved_sha256
                    or staged.get("actor") != actor):
                raise ReleaseError("Verified signing receipt belongs to another candidate or actor")
        else:
            staged = stage(Path(directory), receipt, Path(path))
        if staged.get("verified_run"):
            run = api(endpoint(f"actions/runs/{staged['verified_run']}"))
        else:
            run = dispatch(Path(directory) / "handoff/sign.json", commit, SIGN_WORKFLOW,
                           {"commit": commit, "asset_id": str(staged["asset_id"]),
                            "bundle_sha256": approved_sha256, "platform_run": str(platform_run),
                            "approve": True}, actor, wait=wait)
        require_run(run, commit, SIGN_WORKFLOW, actor)
        if run["status"] == "completed" and run["conclusion"] != "success":
            pages = api(endpoint(f"actions/runs/{run['id']}/artifacts?per_page=100"), "--paginate", "--slurp")
            name = f"signed-local-release-{commit}-{run['run_attempt']}"
            if any(item["name"] == name and not item.get("expired") for page in pages for item in page["artifacts"]):
                # Retrieval still verifies the offline signature and exact approval before any publication.
                return {**run, "signing_result_available": True}
        if retry_failed:
            def signing_guard():
                if digest(path) != approved_sha256:
                    raise ReleaseError("The approved signing bytes changed before rerun")
                pages = api(endpoint(f"actions/runs/{run['id']}/artifacts?per_page=100"),
                            "--paginate", "--slurp")
                if any(item["name"].startswith(f"signed-local-release-{commit}")
                       for page in pages for item in page["artifacts"]):
                    raise ReleaseError("This run already produced a signature; recover it instead of signing again")
            run = rerun_failed(run, Path(directory) / "handoff/sign-retry.json", commit, SIGN_WORKFLOW, actor,
                               all_jobs=True, guard=signing_guard)
        return completed(run, commit, SIGN_WORKFLOW, actor) if wait else run
