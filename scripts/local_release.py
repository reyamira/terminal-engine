"""Join the local release graph and accept its artifacts with a fail-closed receipt.

Gihon schedules, stops, resumes and reuses every check and build. A complete manifest proves that all of them
succeeded for this commit. This module then validates the exact bytes independently and records them.
"""

import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile

import release as driver
import release_checks
from gihon_history import build_recorded
from local_release_state import private_directory, sync_directory

# The archive of each artifact product contains these directories.
DIRECTORIES = {"native": ("native", "private"), "browser": ("browser",)}
# The native build has its own job limit. The other two products share a second one.
PARALLEL_PRODUCTS = 3
CONTAINER_LABEL = "terminal-engine.release-run"


def source(commit=None):
    head = driver.git("rev-parse", "HEAD").decode().strip()
    if commit is not None and (not re.fullmatch(r"[0-9a-f]{40}", commit) or commit != head):
        raise driver.ReleaseError("Local release requires the exact full candidate commit at HEAD")
    if driver.git("status", "--porcelain", "--untracked-files=all"):
        raise driver.ReleaseError("Local release requires a clean checkout, including untracked files")
    return head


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


def products(inputs):
    """Declare the artifact stages.

    Each stage runs products of another Gihon graph, which declares and reuses the compilation. Here, only the exact
    commit and the accepted baselines select a result, and stage_artifacts validates its files.

    Those products cannot move into this graph. Gihon gives all products of one run the same environment, but the
    native build runs in a container without a network, and the browser build needs other tools on PATH than the host
    checks. Hosted jobs run the same products, so their declarations exist only once.
    """
    def stage(name, priority, settings):
        return {"tracked": ["scripts/local-release-stage.sh", f"scripts/local-{name}.sh"], "commit_bound": True,
                "priority": priority, "toolchain": f"pinned by scripts/local-{name}.sh", "target": "linux-x86_64",
                "settings": settings, "command": ["bash", "scripts/local-release-stage.sh", name, *DIRECTORIES[name]]}

    # The native build takes longest. The host checks can reject the candidate before the browser build starts.
    return {"native": stage("native", 10, {"baselines": json.dumps(inputs, sort_keys=True)}),
            "browser": stage("browser", -1, {})}


def stage_artifacts(root, stage, receipt):
    """Validate the contents of one stage and return the digests of all its files."""
    artifacts = {name: inventory(root / name) for name in DIRECTORIES[stage]}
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
    if {name: inventory(root / name) for name in DIRECTORIES[stage]} != artifacts:
        raise driver.ReleaseError(f"The {stage} release artifacts changed during validation")
    return artifacts


def validate_artifacts(root, receipt):
    """Validate both stages and return the digests of all their files."""
    artifacts = {}
    for stage in DIRECTORIES:
        artifacts |= stage_artifacts(root, stage, receipt)
    driver.private_artifacts([root / area for area in ("native", "browser")])
    return artifacts


def accepted_candidate(receipt, current):
    """Return True if the trusted index changed only to accept this exact release as its latest baseline.

    The index then vouches for the saved candidate baseline, and that archive records the upgrade evidence of
    both older baselines. Artifact validation checks all of them, so the receipt alone proves nothing here.
    """
    built, private = receipt.get("native_inputs"), receipt["artifacts"].get("private")
    return (isinstance(built, dict) and isinstance(private, dict) and "baseline.tar.gz" in private
            and current["first"] == built.get("first")
            and current["latest"] == {"version": receipt["version"], "commit": receipt["commit"],
                                      "sha256": private["baseline.tar.gz"]})


def validate_receipt(directory, commit=None, accepted=False, *, archives=None):
    """Validate all recorded output bytes and source identity without building or networking.

    With accepted, the trusted baseline index can already name this release as its latest baseline.
    """
    driver.native_python_prerequisites()
    directory = Path(directory).absolute()
    if directory.is_symlink() or directory.resolve() != directory or not directory.is_dir():
        raise driver.ReleaseError(f"Missing or unsafe local release directory: {directory}")
    if any(path.name not in {"receipt.json", "native", "browser", "private", "handoff"} or path.is_symlink()
           for path in directory.iterdir()):
        raise driver.ReleaseError("Local release root contains unexpected or unsafe files")
    receipt = driver.load(directory / "receipt.json")
    if not isinstance(receipt, dict):
        raise driver.ReleaseError("Local release receipt must be an object")
    head = source(commit)
    version, _ = driver.packages()
    artifacts = receipt.get("artifacts")
    if (receipt.get("schema") != 2 or receipt.get("kind") != "local-release"
            or receipt.get("commit") != head or receipt.get("version") != version
            or not isinstance(receipt.get("baseline"), str) or not isinstance(artifacts, dict)
            or artifacts.keys() != {name for names in DIRECTORIES.values() for name in names}):
        raise driver.ReleaseError("Invalid, incomplete, or mismatched local release receipt")
    driver.parse_version(receipt["baseline"])
    inputs = native_inputs()
    if receipt.get("native_inputs") != inputs and not (accepted and accepted_candidate(receipt, inputs)):
        raise driver.ReleaseError("Trusted native baseline inputs changed")
    if archives is None:
        driver.check_receipt(receipt.get("check"), version, receipt["baseline"], head)
    else:
        driver.check_receipt(receipt.get("check"), version, receipt["baseline"], head, archives=archives)
    if validate_artifacts(directory, receipt) != artifacts:
        raise driver.ReleaseError("Completed release artifacts changed")
    return receipt


def publish(gihon, pin, directory, receipt):
    """Extract and validate the artifacts of one manifest, then create the complete output in one step."""
    directory.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f".{directory.name}.", dir=directory.parent) as temporary:
        archives, staged = Path(temporary, "archives"), Path(temporary, "release")
        gihon.recover(pin, tuple(DIRECTORIES), archives)
        staged.mkdir(mode=0o700)
        for stage, names in DIRECTORIES.items():
            with tarfile.open(archives / stage, "r:") as archive:
                if {name.split("/", 1)[0] for name in archive.getnames()} != set(names):
                    raise driver.ReleaseError(f"Unexpected {stage} producer output")
                archive.extractall(staged, filter="tar")
        receipt["artifacts"] = validate_artifacts(staged, receipt)
        for path in (staged / "private").rglob("*"):
            if not path.is_symlink():
                path.chmod(0o700 if path.is_dir() else 0o600)
        (staged / "private").chmod(0o700)
        driver.save(staged / "receipt.json", receipt)
        staged.rename(directory)
        sync_directory(directory.parent)


@contextlib.contextmanager
def owned_containers():
    """Remove the native containers of this checkout that outlived their Docker client.

    The driver lock allows one release for each checkout, so a container that exists before the build is stale.
    """
    run = hashlib.sha256(os.fsencode(driver.ROOT)).hexdigest()[:16]
    os.environ["TE_RELEASE_RUN"] = run  # The native launcher labels its containers with this value.

    def remove():
        containers = subprocess.run(["docker", "ps", "-aq", "--no-trunc", "--filter", f"label={CONTAINER_LABEL}={run}"],
                                    stdout=subprocess.PIPE, text=True).stdout.split()
        if containers:
            subprocess.run(["docker", "rm", "--force", *containers], stdout=subprocess.DEVNULL)

    remove()
    try:
        yield
    finally:
        remove()


def local(baseline, output=None, commit=None):
    driver.require_identified_inputs()
    head = source(commit)
    driver.native_python_prerequisites()
    jobs = os.environ.get("TE_LOCAL_JOBS", str(min(8, max(1, (os.cpu_count() or 1) // 2))))
    if not jobs.isdecimal() or not 1 <= int(jobs) <= 256:
        raise driver.ReleaseError("TE_LOCAL_JOBS must be an integer from 1 through 256")
    version, manifests = driver.packages()
    directory = Path(output or driver.ROOT / "target/local-release" / head).absolute()
    if directory.is_symlink() or directory.resolve() != directory:
        raise driver.ReleaseError("Local release output must not use symlinks")
    if directory.is_relative_to(driver.ROOT):
        if subprocess.run(["git", "check-ignore", "-q", str(directory)], cwd=driver.ROOT).returncode:
            raise driver.ReleaseError("Local release output inside the checkout must be Git-ignored")
    if (directory / "receipt.json").exists():
        private_directory(directory)
        if validate_receipt(directory, head, accepted=True)["baseline"] != baseline:
            raise driver.ReleaseError("Local release output belongs to a different registry baseline")
    else:
        if directory.exists() and any(directory.iterdir()):
            raise driver.ReleaseError("Refusing to overwrite unrecorded local release output")
        os.environ["TE_LOCAL_JOBS"] = jobs
        inputs = native_inputs()
        release_checks.prepare()
        graph = {**release_checks.products(version, manifests, baseline), **products(inputs)}
        with owned_containers(), driver.graph(graph, head, jobs=int(jobs)) as gihon:
            pin = build_recorded(gihon, driver.STATE / "pins.json", jobs=PARALLEL_PRODUCTS)["digest"]
            source(head)
            if native_inputs() != inputs:
                raise driver.ReleaseError("Trusted baseline inputs changed during local build")
            check = driver.record_checks(gihon, pin, version, baseline, head, linux=True)
            publish(gihon, pin, directory, {
                "schema": 2, "kind": "local-release", "commit": head, "version": version, "baseline": baseline,
                "native_inputs": inputs, "check": check})
    print(f"Completed local release: {version}, {head}\nReceipt: {directory / 'receipt.json'}")
    return {"directory": str(directory), "receipt": driver.load(directory / "receipt.json")}


def prepare(baseline, output=None, commit=None):
    """Prepare or recover the exact local candidate without uploading or dispatching."""
    return local(baseline, output, commit)
