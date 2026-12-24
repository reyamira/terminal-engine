"""One durable release transaction across local checks, hosted trust and public registries."""

import argparse
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import shutil
import sys
import tempfile
import uuid

import release as driver

DEFAULT_STATE = Path.home() / ".local/state/terminal-engine/release-records/ship"


def add_commands(commands, version_argument):
    for name in ("ship", "resume"):
        command = commands.add_parser(name, help=("prepare and ship an exact current main candidate" if name == "ship"
                                                  else "resume the frozen candidate; reconcile only if main moved"))
        command.add_argument("version", type=version_argument)
        command.add_argument("--approve-sha256", type=sha256_argument,
                             help="approve this exact public bundle digest for signing")
        command.add_argument("--read-only", action="store_true", help="inspect remote state without external changes")
        if name == "ship":
            command.add_argument("--baseline", type=version_argument, help="registry baseline; default accepted latest native baseline")
            command.add_argument("--approve-commit", type=commit_argument,
                                 help="explicitly authorize the frozen candidate generated from this exact pushed main SHA")
            command.add_argument("--apple-runner", choices=("blacksmith", "github"), help="default: blacksmith")
            command.add_argument("--intel-macos", action="store_true", default=None,
                                 help="include the optional Intel macOS hosted target")
    abandon = commands.add_parser("abandon", help="retain an unpublished attempt and allow a new candidate of this version")
    abandon.add_argument("version", type=version_argument)
    abandon.add_argument("--commit", type=commit_argument, required=True, help="exact abandoned candidate commit")


def sha256_argument(value):
    if not re.fullmatch(r"[0-9a-f]{64}", value):
        raise argparse.ArgumentTypeError("Expected a full lowercase SHA256 digest")
    return value


def commit_argument(value):
    if not re.fullmatch(r"[0-9a-f]{40}", value):
        raise argparse.ArgumentTypeError("Expected a full lowercase source commit SHA")
    return value


def canonical_digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def state_directory(version):
    driver.parse_version(version)
    root = Path(os.environ.get("TE_SHIP_STATE_ROOT", DEFAULT_STATE)).expanduser().absolute()
    if root.is_symlink() or root.resolve() != root:
        raise driver.ReleaseError("Ship state must not use symbolic links")
    return root / version


def active_directory(root):
    pointer = root / "active.json"
    if not pointer.exists():
        return root
    record = driver.load(pointer)
    relative = record.get("attempt", "") if isinstance(record, dict) else ""
    if not re.fullmatch(r"attempts/[0-9a-f]{32}", relative):
        raise driver.ReleaseError("Invalid active release attempt")
    directory = root / relative
    if directory.is_symlink() or directory.resolve() != directory:
        raise driver.ReleaseError("Active release attempt must not use symbolic links")
    return directory


@contextlib.contextmanager
def candidate_lock(directory):
    from local_release_state import private_directory
    private_directory(directory)
    if directory.is_symlink() or directory.resolve() != directory:
        raise driver.ReleaseError("Ship state directory must not use symbolic links")
    if directory.stat().st_mode & 0o077:
        raise driver.ReleaseError("Ship state directory must be private (mode 0700)")
    with (directory / "lock").open("a") as stream:
        try:
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise driver.ReleaseError("Another release coordinator owns this version") from error
        yield


def store(directory, record):
    from local_release_state import save
    save(directory / "state.json", record)


def current_actor(commit):
    from local_handoff import trusted_context
    return trusted_context(commit, require_actor=True)


def require_current_candidate(record):
    if driver.clean_pushed_main() != record["commit"]:
        raise driver.ReleaseError("Release source is no longer the current pushed main tip")
    actor = current_actor(record["commit"])
    if actor != record["actor"]:
        raise driver.ReleaseError("Release actor differs from the durable candidate owner")
    if "frozen" in record:
        verify_frozen(record)
    if "signed" in record:
        saved_assets(record)
    return actor


def source_is_current(record):
    try:
        return driver.clean_pushed_main() == record["commit"]
    except (driver.ReleaseError, subprocess.CalledProcessError):
        return False


def load_state(directory, version):
    record = driver.load(directory / "state.json")
    if (not isinstance(record, dict) or record.get("schema") != 1 or record.get("kind") != "release-coordinator"
            or record.get("repository") != driver.REPOSITORY or record.get("version") != version
            or not re.fullmatch(r"[0-9a-f]{40}", record.get("commit", ""))
            or not isinstance(record.get("actor"), str) or not record["actor"]
            or record.get("directory") != str(directory / "candidate")):
        raise driver.ReleaseError("Invalid durable release candidate identity")
    driver.parse_version(record["baseline"])
    if "frozen" in record:
        frozen = record["frozen"]
        if (record.get("candidate_sha256") != canonical_digest(frozen)
                or any(record[key] != frozen.get(key) for key in ("commit", "version", "baseline", "actor"))):
            raise driver.ReleaseError("Frozen release candidate identity changed")
    return record


def initial_state(args, directory):
    import local_native_inputs
    # Version preparation is deliberately outside the release transaction: only the operator can commit and push it.
    current, _ = driver.packages()
    commit = driver.clean_pushed_main()
    if current != args.version:
        if args.read_only:
            raise driver.ReleaseError("No candidate exists for this version")
        driver.prepare(args.version)
        driver.packages(args.version)
        raise driver.ReleaseError("Prepared version files. Review, commit and push them, then run ship again")
    if args.approve_commit is not None and args.approve_commit != commit:
        raise driver.ReleaseError("Explicit release intent must name the exact current pushed main SHA")
    baseline = args.baseline or local_native_inputs.fingerprint()["latest"]["version"]
    driver.parse_version(baseline)
    actor = current_actor(commit)
    record = {"schema": 1, "kind": "release-coordinator", "repository": driver.REPOSITORY,
              "version": args.version, "commit": commit, "baseline": baseline, "actor": actor,
              "directory": str(directory / "candidate"), "status": "preparing",
              "platform_options": {"apple_runner": args.apple_runner or "blacksmith", "intel_macos": bool(args.intel_macos)}}
    if args.approve_commit:
        record["intent"] = {"method": "explicit-commit", "commit": commit, "version": args.version, "actor": actor}
    store(directory, record)
    return record


def copy_crates(directory, receipt):
    output = directory / "crates"
    output.mkdir(mode=0o700, exist_ok=True)
    records = {}
    for name, item in sorted(receipt["check"]["archives"].items()):
        source = Path(item["path"])
        destination = output / source.name
        if destination.exists():
            if destination.is_symlink() or driver.digest_file(destination) != item["sha256"]:
                raise driver.ReleaseError("Durable registry archive conflicts with the checked candidate")
        else:
            with tempfile.NamedTemporaryFile(dir=output, delete=False) as stream:
                temporary = Path(stream.name)
                try:
                    with source.open("rb") as incoming:
                        shutil.copyfileobj(incoming, stream)
                    stream.flush()
                    os.fsync(stream.fileno())
                    if driver.digest_file(temporary) != item["sha256"]:
                        raise driver.ReleaseError("Checked registry archive changed while freezing")
                    os.replace(temporary, destination)
                finally:
                    temporary.unlink(missing_ok=True)
        driver.archive_info(destination, name, receipt["version"], receipt["commit"])
        records[name] = {"path": str(destination), "sha256": item["sha256"]}
    driver.save(output / "archives.json", records)
    return records


def freeze_candidate(directory, record, receipt, frozen):
    identity = {"commit": record["commit"], "version": record["version"], "baseline": record["baseline"],
                "actor": record["actor"], "receipt_sha256": driver.digest_file(Path(record["directory"]) / "receipt.json"),
                "bundle": str(frozen["bundle"]), "bundle_sha256": frozen["bundle_sha256"],
                "manifest_sha256": frozen["manifest_sha256"], "artifacts": receipt["artifacts"],
                "crates": copy_crates(directory, receipt)}
    if "frozen" in record and record["frozen"] != identity:
        raise driver.ReleaseError("This version already has a different frozen release candidate")
    record["frozen"] = identity
    record["candidate_sha256"] = canonical_digest(identity)
    record["status"] = "frozen"
    store(directory, record)
    return identity


def verify_frozen(record):
    frozen = record["frozen"]
    if canonical_digest(frozen) != record["candidate_sha256"]:
        raise driver.ReleaseError("Frozen release identity changed")
    directory = Path(record["directory"])
    if driver.digest_file(directory / "receipt.json") != frozen["receipt_sha256"]:
        raise driver.ReleaseError("Frozen local release receipt changed")
    if driver.digest_file(Path(frozen["bundle"])) != frozen["bundle_sha256"]:
        raise driver.ReleaseError("Frozen public signing bundle changed")
    from local_release import inventory
    for area, expected in frozen["artifacts"].items():
        if inventory(directory / area) != expected:
            raise driver.ReleaseError(f"Frozen {area} release bytes changed")
    for name, item in frozen["crates"].items():
        path = Path(item["path"])
        if path.is_symlink() or driver.digest_file(path) != item["sha256"]:
            raise driver.ReleaseError(f"Frozen registry archive changed: {name}")
        driver.archive_info(path, name, record["version"], record["commit"])


def approve(directory, record, supplied=None):
    expected = record["frozen"]["bundle_sha256"]
    if supplied is not None and supplied != expected:
        raise driver.ReleaseError(f"Approval digest differs from the frozen public bundle: {expected}")
    approval = {"actor": record["actor"], "commit": record["commit"], "bundle_sha256": expected,
                "candidate_sha256": record["candidate_sha256"]}
    if "approval" in record:
        if record["approval"] != approval:
            raise driver.ReleaseError("Saved approval does not identify the exact frozen candidate")
        return
    require_current_candidate(record)
    intent = record.get("intent")
    if intent is not None and intent != {"method": "explicit-commit", "commit": record["commit"],
                                         "version": record["version"], "actor": record["actor"]}:
        raise driver.ReleaseError("Saved release intent differs from this candidate")
    if supplied is None and intent is None:
        print(f"Candidate {record['version']} at {record['commit']}\nPublic bundle SHA256: {expected}", flush=True)
        if not sys.stdin.isatty():
            raise driver.ReleaseError(f"Exact digest approval required: release.py resume {record['version']} --approve-sha256 {expected}")
        if input("To approve signing and publication, enter the full bundle SHA256: ").strip() != expected:
            raise driver.ReleaseError("Release candidate was not approved")
    record["approval"] = approval
    store(directory, record)


def signed_assets(signed):
    assets = {}
    for path in sorted(signed.rglob("*")):
        if path.is_symlink() or not (path.is_dir() or path.is_file()):
            raise driver.ReleaseError("Signed release contains an unsafe asset")
        if path.is_file():
            if path.name in assets:
                raise driver.ReleaseError(f"Signed asset names collide: {path.name}")
            assets[path.name] = path
    if not assets:
        raise driver.ReleaseError("Signed release has no public assets")
    return assets


def freeze_signed(directory, record, signed):
    assets = signed_assets(signed)
    identity = {name: {"path": str(path), "sha256": driver.digest_file(path)} for name, path in assets.items()}
    if "signed" in record and record["signed"] != identity:
        raise driver.ReleaseError("Signed release assets changed after publication intent")
    record["signed"] = identity
    store(directory, record)
    return assets


def saved_assets(record):
    assets = {}
    for name, item in record.get("signed", {}).items():
        path = Path(item["path"])
        if path.name != name or path.is_symlink() or driver.digest_file(path) != item["sha256"]:
            raise driver.ReleaseError(f"Frozen signed asset changed: {name}")
        assets[name] = path
    return assets


def npm_identity(record, assets):
    import npm_release
    name = npm_release.archive_name(record["version"])
    if name not in assets:
        raise driver.ReleaseError("Signed release has no exact npm package")
    path = assets[name]
    npm_release.require_identity(path, record["version"])
    with path.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha512").digest()
    import base64
    return {"sha256": driver.digest_file(path), "integrity": "sha512-" + base64.b64encode(digest).decode()}


def retry_npm_run(record, run, state, dispatch_path):
    import local_handoff
    import local_handoff_runs
    import npm_release
    workflow = ".github/workflows/publish-npm.yml"
    local_handoff_runs.require_run(run, record["commit"], workflow, record["actor"])
    pages = local_handoff.api(
        local_handoff.endpoint(f"actions/runs/{run['id']}/attempts/{run['run_attempt']}/jobs?per_page=100"),
        "--paginate", "--slurp")
    jobs = driver.hosted_release.listed(pages, "jobs")
    if not npm_release.safe_retry(jobs, state):
        raise driver.ReleaseError("npm publication may have started; reconcile its exact public bytes before retrying")

    def guard():
        require_current_candidate(record)
        current_run = local_handoff.api(local_handoff.endpoint(f"actions/runs/{run['id']}"))
        local_handoff_runs.require_run(current_run, record["commit"], workflow, record["actor"])
        if current_run["run_attempt"] != run["run_attempt"] or current_run["status"] != "completed":
            raise driver.ReleaseError("npm hosted attempt changed before retry; resume to reconcile")
        identity = npm_identity(record, saved_assets(record))
        current = npm_release.publication_state(record["version"], identity["sha256"], identity["integrity"])
        if current != state or not npm_release.safe_retry(jobs, current):
            raise driver.ReleaseError("npm registry state changed before retry; resume to reconcile")

    return local_handoff_runs.rerun_failed(
        run, dispatch_path.with_name(dispatch_path.stem + "-retry.json"), record["commit"], workflow,
        record["actor"], all_jobs=True, guard=guard)


def npm_publish(directory, record, assets, read_only=False, *, retry_failed=False):
    import local_handoff
    import local_handoff_runs
    import npm_release
    if driver.parse_version(record["version"])[3] is not None:
        return {"state": "not-applicable", "reason": "npm publishes stable releases only"}
    identity = npm_identity(record, assets)

    def observe():
        return npm_release.publication_state(record["version"], identity["sha256"], identity["integrity"])

    state = observe()
    if read_only:
        return {"state": state, **identity}
    if state == "superseded":
        raise driver.ReleaseError("A newer npm release is already latest; refusing to move it backwards")
    workflow = ".github/workflows/publish-npm.yml"
    publishing = directory / "npm-publish.json"
    # An interrupted publisher can finish while this coordinator is stopped. Wait before starting a tag repair.
    if state == "stale-latest" and publishing.exists():
        pending = local_handoff_runs.dispatch(
            publishing, record["commit"], workflow,
            {"tag": "v" + record["version"], "commit": record["commit"], "recover_latest": "false"}, record["actor"])
        if pending["status"] != "completed":
            local_handoff.gh("run", "watch", pending["id"], "--repo", driver.REPOSITORY)
            pending = local_handoff.api(local_handoff.endpoint(f"actions/runs/{pending['id']}"))
            local_handoff_runs.require_run(pending, record["commit"], workflow, record["actor"])
            if pending["status"] != "completed":
                raise driver.ReleaseError("Previous npm publisher has not finished; refusing a concurrent tag repair")
        state = observe()
    if state == "superseded":
        raise driver.ReleaseError("A newer npm release is already latest; refusing to move it backwards")
    if state != "published":
        require_current_candidate(record)
        repair = state == "stale-latest"
        dispatch_path = directory / ("npm-latest.json" if repair else "npm-publish.json")
        run = local_handoff_runs.dispatch(
            dispatch_path, record["commit"], workflow,
            {"tag": "v" + record["version"], "commit": record["commit"], "recover_latest": str(repair).lower()}, record["actor"])
        if retry_failed and run["status"] == "completed" and run["conclusion"] != "success":
            run = retry_npm_run(record, run, state, dispatch_path)
        run = local_handoff_runs.completed(run, record["commit"], workflow, record["actor"])
        record["npm_run"] = {"id": run["id"], "run_attempt": run["run_attempt"]}
        store(directory, record)
    npm_release.verify(record["version"], identity["sha256"], identity["integrity"])
    return {"state": "published", **identity}


def reconcile(directory, record):
    """Inspect public state using durable bytes, without depending on the checkout's new HEAD."""
    import registry_packages
    import release_publication
    result = {"version": record["version"], "commit": record["commit"], "read_only": True,
              "local_status": record["status"]}
    staged = Path(record["directory"]) / "handoff/stage.json"
    if staged.exists():
        transit = driver.load(staged)
        result["transit_cleanup"] = "verified" if transit.get("deleted") else "pending"
    if "frozen" not in record:
        result["remaining"] = "candidate preparation and verification"
        return result
    verify_frozen(record)
    result["crates"] = registry_packages.publish_archives(
        [Path(item["path"]) for item in record["frozen"]["crates"].values()], record["version"], record["commit"],
        state_directory=directory / "registries", guard=lambda: require_current_candidate(record), read_only=True)
    assets = saved_assets(record)
    if assets:
        result["github"] = release_publication.github_release(
            "v" + record["version"], record["commit"], assets, state_directory=directory / "github",
            guard=lambda: require_current_candidate(record), read_only=True)
        result["npm"] = npm_publish(directory, record, assets, read_only=True)
    else:
        result["remaining"] = "hosted signing and public release"
    if "next_version" in record:
        result["next_version"] = record["next_version"]
    return result


def continue_release(directory, record, approved_sha256=None, *, retry_failed=False):
    import local_handoff
    import local_native_inputs
    import local_release
    import registry_packages
    import release_publication
    require_current_candidate(record)
    output = Path(record["directory"])
    if "frozen" not in record:
        # Dispatch first; hosted platforms run while the independent local graph produces exact packages.
        platform = local_handoff.ensure_platform(
            directory, record["commit"], wait=False, retry_failed=retry_failed, **record["platform_options"])
        record["platform_run"] = platform["id"]
        store(directory, record)
        prepared = local_release.prepare(record["baseline"], output, record["commit"])
        receipt = prepared["receipt"]
        frozen = local_handoff.freeze(output, receipt)
        freeze_candidate(directory, record, receipt, frozen)
    verify_frozen(record)
    receipt = driver.load(output / "receipt.json")
    if "signed" not in record:
        platform = local_handoff.ensure_platform(
            directory, record["commit"], run_id=record.get("platform_run"), wait=True,
            retry_failed=retry_failed, **record["platform_options"])
        record["platform_run"] = platform["id"]
        record["platform_attempt"] = platform["run_attempt"]
        store(directory, record)
        approve(directory, record, approved_sha256)
        require_current_candidate(record)
        bundle = Path(record["frozen"]["bundle"])
        local_handoff.stage(output, receipt, bundle)
        signing = local_handoff.ensure_signing(
            output, receipt, bundle, platform["id"], record["approval"]["bundle_sha256"],
            wait=True, retry_failed=retry_failed)
        record["signing_run"] = {"id": signing["id"], "run_attempt": signing["run_attempt"]}
        store(directory, record)
        signed = directory / "signed"
        local_handoff.fetch(output, receipt, bundle, signing["id"], signed)
        freeze_signed(directory, record, signed)
    else:
        approve(directory, record, approved_sha256)
    verify_frozen(record)
    assets = saved_assets(record)
    guard = lambda: require_current_candidate(record)
    # A verified final draft exists before any immutable registry upload starts.
    github = release_publication.github_release(
        "v" + record["version"], record["commit"], assets, state_directory=directory / "github", guard=guard)
    record["github"] = github
    record["status"] = "publishing"
    store(directory, record)
    record["crates"] = registry_packages.publish_archives(
        [Path(item["path"]) for item in record["frozen"]["crates"].values()], record["version"], record["commit"],
        state_directory=directory / "registries", guard=guard)
    store(directory, record)
    record["github"] = release_publication.github_release(
        "v" + record["version"], record["commit"], assets, state_directory=directory / "github", guard=guard, publish=True)
    if not record["github"]["published"] or not record["github"]["complete"]:
        raise driver.ReleaseError("Final GitHub release is not fully published and verified")
    store(directory, record)
    record["npm"] = npm_publish(directory, record, assets, retry_failed=retry_failed)
    store(directory, record)
    guard()
    record["baseline_retention"] = local_native_inputs.accept_release(output, receipt, archives=record["frozen"]["crates"])
    record["status"] = "complete"
    store(directory, record)
    # Complete public and private receipts must survive before reversible transit cleanup starts.
    guard()
    local_handoff.cleanup(output, receipt, Path(record["frozen"]["bundle"]))
    record["transit_cleanup"] = "verified"
    store(directory, record)
    print(f"Shipped and verified {record['version']} at {record['commit']}\nState: {directory / 'state.json'}")


def prepare_next_version(directory, record):
    """Continue after a completed release. A failure here never changes the published result."""
    import next_version
    try:
        next_version.advance(record, lambda: store(directory, record))
    except (driver.ReleaseError, OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        print(f"Warning: {record['version']} is published and verified, but the next version is not ready: {error}\n"
              f"Correct the cause, then run: release.py resume {record['version']}", file=sys.stderr)
        return
    if "next_version" in record:
        # Standard output of `resume` holds only JSON.
        print(f"Next version: {json.dumps(record['next_version'], sort_keys=True)}", file=sys.stderr)


def abandon_candidate(root, directory, record, commit):
    import local_handoff
    import npm_release
    import release_publication
    from local_release_state import private_directory, save
    if record["commit"] != commit:
        raise driver.ReleaseError("Abandon must name the exact saved candidate commit")
    if record["status"] in ("publishing", "complete") or (directory / "github").exists() or (directory / "registries").exists():
        raise driver.ReleaseError("Publication may have started; the version cannot be abandoned")
    actor = current_actor(driver.clean_pushed_main())
    if actor != record["actor"]:
        raise driver.ReleaseError("Only the candidate owner can abandon this attempt")
    output = Path(record["directory"])
    has_transit = any((output / "handoff" / name).exists() for name in ("upload.json", "stage.json", "sign.json"))
    if has_transit and "frozen" not in record:
        raise driver.ReleaseError("Transit has no durable frozen candidate identity; refusing to abandon")
    tag = "v" + record["version"]
    if release_publication.tag_commit(tag) is not None or release_publication.releases(tag) is not None:
        raise driver.ReleaseError("This version already has a remote tag or release; refusing to abandon")
    frozen_crates = record.get("frozen", {}).get("crates", {})
    _, manifests = driver.packages()
    names = set(driver.release_checks.published_names(manifests)) | set(frozen_crates)
    for name in names:
        expected = frozen_crates.get(name, {}).get("sha256")
        if driver.published(name, record["version"], record["commit"], expected) is not None:
            raise driver.ReleaseError("This version already has a published crate; refusing to abandon")
    if record["version"] in npm_release.registry_metadata().get("versions", {}):
        raise driver.ReleaseError("This version already exists on npm; refusing to abandon")
    if has_transit:
        abandoned = local_handoff.abandon_transit(
            output, driver.load(output / "receipt.json"), Path(record["frozen"]["bundle"]), allow_moved=True)
        if not abandoned.get("deleted"):
            raise driver.ReleaseError("Signing transit cleanup is not verified; refusing to abandon")
    attempt = "attempts/" + uuid.uuid4().hex
    private_directory(root / attempt)
    record["status"] = "abandoned"
    record["next_attempt"] = attempt
    store(directory, record)
    save(root / "active.json", {"schema": 1, "attempt": attempt})
    print(f"Retained abandoned candidate {commit}: {directory}\nRun ship {record['version']} to qualify a new candidate.")


def execute(args):
    root = state_directory(args.version)
    read_only = getattr(args, "read_only", False)
    if not root.exists() and args.command != "ship":
        raise driver.ReleaseError("No durable release attempt exists for this version")
    with candidate_lock(root):
        directory = active_directory(root)
        if not (directory / "state.json").exists() and (args.command != "ship" or read_only):
            raise driver.ReleaseError("No durable release attempt exists for this version")
        if (directory / "state.json").exists():
            record = load_state(directory, args.version)
            if args.command == "abandon":
                abandon_candidate(root, directory, record, args.commit)
                return
            if record["status"] == "abandoned":
                if args.command != "ship" or read_only:
                    print(json.dumps(reconcile(directory, record), indent=2, sort_keys=True))
                    return
                # Complete a crash between retaining the old attempt and switching its active pointer.
                from local_release_state import save
                if not re.fullmatch(r"attempts/[0-9a-f]{32}", record.get("next_attempt", "")):
                    raise driver.ReleaseError("Abandoned attempt has no safe successor identity")
                save(root / "active.json", {"schema": 1, "attempt": record["next_attempt"]})
                directory = active_directory(root)
                record = initial_state(args, directory)
            if args.command == "ship":
                if args.baseline is not None and args.baseline != record["baseline"]:
                    raise driver.ReleaseError("This version already belongs to a different baseline")
                for option in ("apple_runner", "intel_macos"):
                    if getattr(args, option) is not None and getattr(args, option) != record["platform_options"][option]:
                        raise driver.ReleaseError("Hosted platform selection differs from this durable release attempt")
                if args.approve_commit and record.get("intent") != {
                        "method": "explicit-commit", "commit": args.approve_commit, "version": args.version,
                        "actor": record["actor"]}:
                    raise driver.ReleaseError("Cannot add or change commit authorization on an existing release attempt")
        else:
            record = initial_state(args, directory)
        # The next version moves main. A completed release needs only inspection, not the frozen source tip.
        complete = record["status"] == "complete" and record.get("transit_cleanup") == "verified"
        if complete and not read_only:
            prepare_next_version(directory, record)
        if read_only or complete or not source_is_current(record):
            print(json.dumps(reconcile(directory, record), indent=2, sort_keys=True))
            return
        try:
            continue_release(directory, record, args.approve_sha256, retry_failed=args.command == "resume")
        except driver.ReleaseError:
            if source_is_current(record):
                raise
            print(json.dumps(reconcile(directory, record), indent=2, sort_keys=True))
            return
        prepare_next_version(directory, record)
