"""Local release orchestration and fail-closed artifact receipt validation."""

import concurrent.futures
import contextlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess

import release as driver

STAGES = ("check", "native", "browser")
DIRECTORIES = {"native": ("native", "private"), "browser": ("browser",)}


def source(commit=None):
    head = driver.git("rev-parse", "HEAD").decode().strip()
    if commit is not None and (not re.fullmatch(r"[0-9a-f]{40}", commit) or commit != head):
        raise driver.ReleaseError("Local release requires the exact full candidate commit at HEAD")
    if driver.git("status", "--porcelain", "--untracked-files=all"):
        raise driver.ReleaseError("Local release requires a clean checkout, including untracked files")
    return head


def environment():
    result = subprocess.check_output([
        "bash", "-ec", 'source scripts/native-build-env.sh; te_native_build_env "$1"; env -0',
        "local-release", str(driver.ROOT),
    ], cwd=driver.ROOT)
    os.environ.update(dict(item.decode().split("=", 1) for item in result.split(b"\0") if item))


def atomic_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(f".{path.name}.partial")
    if temporary.is_symlink():
        raise driver.ReleaseError(f"Unsafe partial receipt: {temporary}")
    temporary.unlink(missing_ok=True)
    try:
        with temporary.open("x") as stream:
            json.dump(value, stream, indent=2, sort_keys=True)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
        sync_directory(path.parent)
    finally:
        temporary.unlink(missing_ok=True)


def sync_directory(path):
    descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def inventory(directory):
    if directory.is_symlink() or not directory.is_dir():
        raise driver.ReleaseError(f"Missing or unsafe release directory: {directory}")
    files = {}
    for path in sorted(directory.rglob("*")):
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            raise driver.ReleaseError(f"Unsupported release artifact: {path}")
        if path.is_file():
            files[path.relative_to(directory).as_posix()] = driver.digest_file(path)
        elif not any(path.iterdir()):
            raise driver.ReleaseError(f"Unexpected empty artifact directory: {path}")
    if not files:
        raise driver.ReleaseError(f"Empty release artifact directory: {directory}")
    return files


def native_inputs():
    from local_native_inputs import fingerprint
    return fingerprint()


def check_receipt(record, version, baseline, commit):
    if not isinstance(record, dict):
        raise driver.ReleaseError("Missing registry check receipt")
    fingerprint = record.get("fingerprint", "")
    if (record.get("schema") != 1 or not isinstance(fingerprint, str)
            or not re.fullmatch(r"[0-9a-f]{64}", fingerprint)
            or record.get("commit") != commit or record.get("version") != version
            or record.get("baseline") != baseline or record.get("completed") != list(driver.STAGES)):
        raise driver.ReleaseError("Incomplete or mismatched registry check receipt")
    directory = driver.STATE / "checks" / fingerprint
    if driver.load(directory / "receipt.json") != record:
        raise driver.ReleaseError("Registry check receipt changed")
    _, manifests = driver.packages(version)
    archives = driver.checked_archives(directory / "registry", version, manifests, commit, clean=True)
    if archives != record.get("archives"):
        raise driver.ReleaseError("Verified registry archives changed")


def stage_artifacts(root, stage, receipt):
    if stage == "native":
        if driver.load(root / "private/baseline-inputs.json") != receipt["native_inputs"]:
            raise driver.ReleaseError("Native output does not use the accepted baseline inputs")
        from local_native_inputs import validate_output
        validate_output(root, receipt["commit"], receipt["version"])
        payload = driver.native_payload(root / "native", receipt["version"], receipt["commit"])
        sealed = driver.load(root / "native/release-manifest.json")
        if not isinstance(sealed, dict) or sealed != {**payload, "compatibility": sealed.get("compatibility")}:
            raise driver.ReleaseError("Native release manifest does not match the exact tested payload")
    else:
        from local_browser import validate_output
        validate_output(root / "browser", receipt["commit"], receipt["version"])
    return {name: inventory(root / name) for name in DIRECTORIES[stage]}


def read_receipt(directory, commit=None, complete=False):
    directory = Path(directory).absolute()
    if directory.is_symlink() or directory.resolve() != directory or not directory.is_dir():
        raise driver.ReleaseError(f"Missing or unsafe local release directory: {directory}")
    if any(path.name not in {"receipt.json", ".receipt.json.partial", "native", "browser", "private", ".partial", "handoff"}
           or path.is_symlink() for path in directory.iterdir()):
        raise driver.ReleaseError("Local release root contains unexpected or unsafe files")
    receipt = driver.load(directory / "receipt.json")
    if not isinstance(receipt, dict):
        raise driver.ReleaseError("Local release receipt must be an object")
    head = source(commit)
    version, _ = driver.packages()
    completed = receipt.get("completed")
    if (receipt.get("schema") != 1 or receipt.get("kind") != "local-release"
            or receipt.get("commit") != head or receipt.get("version") != version
            or not isinstance(receipt.get("baseline"), str)
            or not isinstance(completed, list) or not all(isinstance(stage, str) for stage in completed)
            or len(completed) != len(set(completed))
            or any(stage not in STAGES for stage in completed)
            or completed != [stage for stage in STAGES if stage in completed]
            or (completed and completed[0] != "check")
            or (complete and completed != list(STAGES))):
        raise driver.ReleaseError("Invalid, incomplete, or mismatched local release receipt")
    driver.parse_version(receipt["baseline"])
    if receipt.get("native_inputs") != native_inputs():
        raise driver.ReleaseError("Trusted native baseline inputs changed")
    artifacts = receipt.get("artifacts")
    expected = {name for stage in completed if stage in DIRECTORIES for name in DIRECTORIES[stage]}
    if not isinstance(artifacts, dict) or artifacts.keys() != expected:
        raise driver.ReleaseError("Local release artifact stage coverage differs from its receipt")
    if "check" in completed:
        check_receipt(receipt.get("check"), version, receipt["baseline"], head)
    for stage in (stage for stage in completed if stage in DIRECTORIES):
        if stage_artifacts(directory, stage, receipt) != {name: artifacts[name] for name in DIRECTORIES[stage]}:
            raise driver.ReleaseError(f"Completed {stage} release artifacts changed")
    return receipt


def validate_receipt(directory, commit=None):
    """Validate all recorded output bytes and source identity without building or networking."""
    driver.native_python_prerequisites()
    receipt = read_receipt(directory, commit, complete=True)
    driver.private_artifacts([Path(directory) / area for area in ("native", "browser")])
    return receipt


def identity(receipt):
    return {key: receipt[key] for key in ("schema", "kind", "commit", "version", "baseline", "native_inputs")}


def record_producer(temporary, stage, receipt):
    """Checkpoint successful producer bytes, not validation or release approval."""
    if {path.name for path in temporary.iterdir()} != set(DIRECTORIES[stage]):
        raise driver.ReleaseError(f"Unexpected successful {stage} producer output")
    artifacts = {name: inventory(temporary / name) for name in DIRECTORIES[stage]}
    for name in DIRECTORIES[stage]:
        for path in (temporary / name).rglob("*"):
            if path.is_file():
                with path.open("rb") as stream:
                    os.fsync(stream.fileno())
        for path in sorted((temporary / name).rglob("*"), reverse=True):
            if path.is_dir():
                sync_directory(path)
        sync_directory(temporary / name)
    atomic_json(temporary / "producer.json", {"identity": identity(receipt), "artifacts": artifacts})
    sync_directory(temporary.parent)


def wait_producer(process, temporary, stage, receipt):
    result = process.wait()
    if result == 0:
        record_producer(temporary, stage, receipt)
    return result


def finish_producer(directory, stage, receipt):
    temporary = directory / ".partial" / stage
    marker = temporary / "producer.json"
    if marker.is_symlink():
        raise driver.ReleaseError(f"Unsafe successful {stage} producer checkpoint")
    intent = driver.load(marker)
    if (not isinstance(intent, dict) or intent.get("identity") != identity(receipt)
            or not isinstance(intent.get("artifacts"), dict)
            or set(intent["artifacts"]) != set(DIRECTORIES[stage])
            or any(path.name not in {*DIRECTORIES[stage], "producer.json", ".stage.json.partial"}
                   or path.is_symlink() for path in temporary.iterdir())):
        raise driver.ReleaseError(f"Incompatible successful {stage} producer checkpoint")
    artifacts = {name: inventory(temporary / name) for name in DIRECTORIES[stage]}
    if artifacts != intent["artifacts"]:
        raise driver.ReleaseError(f"Successful {stage} producer artifacts changed")
    source(receipt["commit"])
    if native_inputs() != receipt["native_inputs"]:
        raise driver.ReleaseError("Trusted baseline inputs changed during local build")
    if stage_artifacts(temporary, stage, receipt) != artifacts:
        raise driver.ReleaseError(f"Validated {stage} producer artifacts changed")
    atomic_json(temporary / "stage.json", intent)
    promote(directory, stage, receipt)


def promote(directory, stage, receipt):
    temporary = directory / ".partial" / stage
    marker = temporary / "stage.json"
    if marker.is_symlink():
        raise driver.ReleaseError(f"Unsafe pending {stage} transaction")
    intent = driver.load(marker)
    if (not isinstance(intent, dict) or intent.get("identity") != identity(receipt)
            or not isinstance(intent.get("artifacts"), dict)
            or set(intent["artifacts"]) != set(DIRECTORIES[stage])
            or any(path.name not in {*DIRECTORIES[stage], "stage.json", "producer.json"} or path.is_symlink()
                   for path in temporary.iterdir())):
        raise driver.ReleaseError(f"Incompatible pending {stage} release transaction")
    if (temporary / "producer.json").exists() and driver.load(temporary / "producer.json") != intent:
        raise driver.ReleaseError(f"Successful {stage} producer checkpoint changed")
    for name in DIRECTORIES[stage]:
        staged, final = temporary / name, directory / name
        if staged.exists() and final.exists():
            raise driver.ReleaseError(f"Conflicting pending release directory: {name}")
        path = final if final.exists() else staged
        if inventory(path) != intent["artifacts"][name]:
            raise driver.ReleaseError(f"Pending {stage} release artifacts changed")
    for name in DIRECTORIES[stage]:
        staged = temporary / name
        if staged.exists():
            os.replace(staged, directory / name)
            sync_directory(temporary)
            sync_directory(directory)
    if stage_artifacts(directory, stage, receipt) != intent["artifacts"]:
        raise driver.ReleaseError(f"Promoted {stage} release artifacts changed")
    receipt["artifacts"].update(intent["artifacts"])
    receipt["completed"] = [name for name in STAGES if name in {*receipt["completed"], stage}]
    atomic_json(directory / "receipt.json", receipt)
    shutil.rmtree(temporary)
    sync_directory(temporary.parent)


def recover(directory, receipt):
    partial = directory / ".partial"
    if partial.exists():
        if partial.is_symlink() or not partial.is_dir():
            raise driver.ReleaseError("Unsafe partial release directory")
        for path in partial.iterdir():
            if path.name not in DIRECTORIES or path.is_symlink() or not path.is_dir():
                raise driver.ReleaseError("Unexpected partial release state")
    for stage, names in DIRECTORIES.items():
        temporary = partial / stage
        if stage in receipt["completed"]:
            if temporary.exists():
                marker = temporary / "stage.json"
                if marker.is_symlink():
                    raise driver.ReleaseError(f"Unsafe completed {stage} transaction")
                intent = driver.load(marker)
                if (not isinstance(intent, dict) or intent.get("identity") != identity(receipt)
                        or intent.get("artifacts") != {name: receipt["artifacts"][name] for name in names}
                        or {path.name for path in temporary.iterdir()} not in (
                            {"stage.json"}, {"stage.json", "producer.json"})
                        or any(path.is_symlink() for path in temporary.iterdir())
                        or ((temporary / "producer.json").exists()
                            and driver.load(temporary / "producer.json") != intent)):
                    raise driver.ReleaseError(f"Unexpected completed {stage} transaction state")
                shutil.rmtree(temporary)
        elif (temporary / "stage.json").exists() or (temporary / "stage.json").is_symlink():
            promote(directory, stage, receipt)
        elif (temporary / "producer.json").exists() or (temporary / "producer.json").is_symlink():
            finish_producer(directory, stage, receipt)
        else:
            if any((directory / name).exists() for name in names):
                raise driver.ReleaseError(f"Unrecorded {stage} output has no recovery transaction")
            if temporary.exists():
                shutil.rmtree(temporary)


def local(baseline, output=None, commit=None):
    head = source(commit)
    driver.native_python_prerequisites()
    version, _ = driver.packages()
    directory = Path(output or driver.ROOT / "target/local-release" / head).absolute()
    if directory.is_symlink() or directory.resolve() != directory:
        raise driver.ReleaseError("Local release output must not use symlinks")
    if directory.is_relative_to(driver.ROOT):
        if subprocess.run(["git", "check-ignore", "-q", str(directory)], cwd=driver.ROOT).returncode:
            raise driver.ReleaseError("Local release output inside the checkout must be Git-ignored")
    environment()
    if (directory / "receipt.json").exists():
        receipt = read_receipt(directory, head)
        if receipt["baseline"] != baseline:
            raise driver.ReleaseError("Local release output belongs to a different registry baseline")
    else:
        if directory.exists():
            if any(path.name != ".receipt.json.partial" or not path.is_file() or path.is_symlink()
                   for path in directory.iterdir()):
                raise driver.ReleaseError("Refusing to overwrite unrecorded local release output")
        directory.mkdir(parents=True, exist_ok=True)
        receipt = {"schema": 1, "kind": "local-release", "commit": head, "version": version,
                   "baseline": baseline, "native_inputs": native_inputs(), "completed": [], "artifacts": {}}
        atomic_json(directory / "receipt.json", receipt)
    source(head)
    expected = receipt["check"]["fingerprint"] if "check" in receipt["completed"] else None
    driver.check(baseline, expected=expected)
    checked = driver.load(driver.STATE / "verified.json")
    check_receipt(checked, version, baseline, head)
    if "check" in receipt["completed"] and receipt["check"] != checked:
        raise driver.ReleaseError("Local release verification inputs changed; use a new output directory")
    receipt["check"] = checked
    if "check" not in receipt["completed"]:
        receipt["completed"].append("check")
        atomic_json(directory / "receipt.json", receipt)
    recover(directory, receipt)
    stages = [stage for stage in DIRECTORIES if stage not in receipt["completed"]]
    jobs = os.environ.get("TE_LOCAL_JOBS", str(min(8, max(1, (os.cpu_count() or 1) // 2))))
    if not jobs.isdecimal() or not 1 <= int(jobs) <= 256:
        raise driver.ReleaseError("TE_LOCAL_JOBS must be an integer from 1 through 256")
    env = dict(os.environ, TE_LOCAL_JOBS=jobs, CARGO_BUILD_JOBS=jobs)
    processes = {}
    failures = []
    pool = concurrent.futures.ThreadPoolExecutor(max_workers=2)
    try:
        futures = {}
        for stage in stages:
            source(head)
            temporary = directory / ".partial" / stage
            temporary.mkdir(parents=True)
            command = ["bash", f"scripts/local-{stage}.sh", str(temporary)]
            print("+ " + " ".join(command), flush=True)
            process = subprocess.Popen(command, cwd=driver.ROOT, env=env, start_new_session=True)
            processes[stage] = process
            futures[pool.submit(wait_producer, process, temporary, stage, receipt)] = stage
        for future in concurrent.futures.as_completed(futures):
            stage = futures[future]
            try:
                if future.result():
                    failures.append(f"{stage} build failed")
                    continue
                finish_producer(directory, stage, receipt)
            except (driver.ReleaseError, OSError, ValueError, KeyError) as error:
                failures.append(str(error))
    finally:
        for process in processes.values():
            if process.poll() is None:
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(process.pid, signal.SIGTERM)
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    with contextlib.suppress(ProcessLookupError):
                        os.killpg(process.pid, signal.SIGKILL)
                    process.wait()
        pool.shutdown(wait=True)
    if failures:
        raise driver.ReleaseError("; ".join(failures))
    validate_receipt(directory, head)
    print(f"Completed local release: {version}, {head}\nReceipt: {directory / 'receipt.json'}")
