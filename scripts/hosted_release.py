"""Select the exact jobs and artifacts of one hosted run, including after partial reruns.

A partial rerun repeats failed jobs. GitHub copies every other job, with its steps, into the new attempt
with a new job ID and attempt number. So the latest attempt decides whether a job succeeded.
The artifact API names neither the job nor the attempt of an upload. Each producer therefore records the
immutable ID in a step named `gihon-id-ID-ok`, which is the producer protocol of Gihon. Artifact names,
upload times and job times select nothing. All errors are ValueError.
"""

import hashlib
import os
from pathlib import PurePosixPath
import re
import shutil
import stat
import subprocess
import tempfile
import zipfile

from products import ATTESTATION_ARTIFACT, SDK_ARTIFACT

REPOSITORY = "reyamira/terminal-engine"
CI_WORKFLOW = ".github/workflows/ci.yml"
WORKER_IDENTITY = "gihon-worker-v1"
WORKER_TOKEN = re.compile(r"gihon-worker-([a-z0-9]+(?:-[a-z0-9]+)*)")
# Machine identities are part of the trusted workflow, including matrix children and skipped jobs.
PLATFORM_JOBS = tuple((worker,) for worker in (
    "preflight", "native-linux-arm64", "native-macos-arm64", "native-linux-musl-x64", "gpu-metal"))
OPTIONAL_PLATFORM_JOBS = (("native-macos-x64",),)
RELEASE_JOBS = (*PLATFORM_JOBS, *( (worker,) for worker in (
    "contracts", "native-linux-x64", "source", "gpu-vulkan")))

# Existing signed records and hosted runs retain their original identities. Never rewrite their claims.
NATIVE_PLATFORM = "platforms / Native C and installed Python / "
HISTORICAL_WORKERS = {
    "preflight": ("Select checks and validate inputs",),
    "native-linux-arm64": (NATIVE_PLATFORM + "ubuntu-24.04-arm",),
    "native-macos-arm64": (NATIVE_PLATFORM + "blacksmith-6vcpu-macos-15", NATIVE_PLATFORM + "macos-15"),
    "native-linux-musl-x64": (NATIVE_PLATFORM + "Alpine x86_64 musl",),
    "native-macos-x64": (NATIVE_PLATFORM + "macos-15-intel",),
    "gpu-metal": ("portable / metal / native compile and link",),
    "contracts": ("contracts / Selected engine, remote, binding and operation contracts",),
    "native-linux-x64": ("native / Seven installed SDKs / Linux x86_64 glibc",),
    "source": ("portable / Independent source consumer",),
    "gpu-vulkan": ("gpu / vulkan / native compile and link",),
    "attest-native": ("Sign the seven exact tested Linux SDK packages",),
    "archives": ("archives / Build verified browser and GNU/Linux archives",),
}


def worker_id(job):
    """Read one stable identity, independent of human titles and reusable workflow prefixes."""
    tokens = [match[1] for part in job["name"].split(" / ")
              if (match := WORKER_TOKEN.fullmatch(part))]
    require(len(tokens) <= 1, "Ambiguous hosted worker identity")
    return tokens[0] if tokens else None


def worker_protocol(jobs):
    return any(worker_id(job) is not None for job in jobs)


def optional_platform_jobs(jobs):
    """A selected Intel worker must succeed, even if skipped or absent from the latest rerun."""
    if worker_protocol(jobs):
        selected = {worker_id(job) for job in jobs}
    else:
        selected = {worker for worker, names in HISTORICAL_WORKERS.items()
                    if any(job["name"] in names for job in jobs)}
    return tuple(choices for choices in OPTIONAL_PLATFORM_JOBS if any(worker in selected for worker in choices))


MIB = 1024 * 1024
# Stable producer identity, artifact name prefix, maximum download and extracted size.
PACKAGE = ("native-linux-x64", SDK_ARTIFACT, 1024 * MIB)
ATTESTATION = ("attest-native", ATTESTATION_ARTIFACT, 16 * MIB)
BROWSER = ("archives", "browser-gnu-linux-X64-", 256 * MIB)
MAX_FILES = 64
UPLOAD_STEP = re.compile(r"gihon-id-([1-9][0-9]*)-ok")
DOWNLOAD_SECONDS = 900


def require(condition, message):
    if not condition:
        raise ValueError(message)


def require_source(run, commit, modes):
    """Accept only an upstream main dispatch of ci.yml at this exact commit. Return its mode."""
    require(re.fullmatch(r"[0-9a-f]{40}", commit), "Expected exact source commit")
    require(type(run["id"]) is int and run["id"] > 0
            and type(run["run_attempt"]) is int and run["run_attempt"] > 0,
            "Expected a positive hosted run ID and attempt")
    mode, _, tested = run["display_title"].partition(" / ")
    tested, request_marker, request = tested.partition(" / request ")
    request_valid = not request_marker or re.fullmatch(
        r"(?:[0-9a-f]{32}|[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})", request)
    require(run["path"] == CI_WORKFLOW and run["event"] == "workflow_dispatch"
            and run["head_branch"] == "main" and run["head_sha"] == commit and tested == commit and request_valid
            and run["repository"]["full_name"] == REPOSITORY
            and (run["head_repository"] or {}).get("full_name") == REPOSITORY and mode in modes,
            f"Require a ci.yml {' or '.join(modes)} dispatch on main at this exact commit")
    return mode


def require_success(run):
    require(run["status"] == "completed" and run["conclusion"] == "success",
            "The hosted run did not complete successfully; rerun its failed jobs first")


def listed(pages, key):
    items = [item for page in pages for item in page[key]]
    require(items and len(items) == pages[0]["total_count"], f"Incomplete hosted list of {key}")
    return items


def successful_job(jobs, choices, run):
    """Select the latest execution of one authenticated worker, never an older successful execution."""
    label = " or ".join(choices)
    if worker_protocol(jobs):
        attempts = [job for job in jobs if worker_id(job) in choices]
    else:
        historical = {name for worker in choices for name in HISTORICAL_WORKERS.get(worker, ())}
        attempts = [job for job in jobs if job["name"] in historical]
    require(attempts, f"Missing hosted worker: {label}")
    require(all(type(job["run_attempt"]) is int and job["run_attempt"] > 0 for job in attempts),
            f"Invalid hosted job attempt: {label}")
    latest = max(job["run_attempt"] for job in attempts)
    current = [job for job in attempts if job["run_attempt"] == latest]
    require(len(current) == 1, f"Ambiguous hosted job: {label}")
    job, = current
    require(type(job["id"]) is int and job["id"] > 0
            and type(job["run_id"]) is int and job["run_id"] == run["id"]
            and job["head_sha"] == run["head_sha"] and latest <= run["run_attempt"],
            f"Hosted job belongs to another run, attempt or commit: {label}")
    require(job["status"] == "completed" and job["conclusion"] == "success",
            f"Hosted job did not succeed: {label}")
    return job


def job_artifact(run, jobs, artifacts, producer):
    """Return the only artifact that the successful execution of this producer recorded."""
    name, prefix, limit = producer
    job = successful_job(jobs, (name,), run)
    markers = [step for step in job.get("steps") or () if UPLOAD_STEP.fullmatch(step["name"])]
    require(markers and all(step["conclusion"] == "success" for step in markers)
            and len({step["name"] for step in markers}) == len(markers),
            f"Hosted job has no valid record of its uploads: {name}")
    recorded = {int(UPLOAD_STEP.fullmatch(step["name"])[1]) for step in markers}
    # A job can also upload other artifacts. The prefix selects this one among the recorded IDs.
    found = [artifact for artifact in artifacts if artifact["id"] in recorded and artifact["name"].startswith(prefix)]
    require(len(found) == 1, f"Expected one recorded hosted artifact: {prefix}ATTEMPT")
    artifact, = found
    name = artifact["name"]
    attempt = re.fullmatch(r"[1-9][0-9]*", name.removeprefix(prefix))
    require(attempt and int(attempt[0]) <= job["run_attempt"], f"Hosted artifact names a wrong attempt: {name}")
    source = artifact["workflow_run"]
    require((source["id"], source["head_sha"]) == (run["id"], run["head_sha"]),
            f"Hosted artifact belongs to another run or commit: {name}")
    require(not artifact["expired"], f"Hosted artifact expired: {name}")
    require(re.fullmatch(r"sha256:[0-9a-f]{64}", artifact["digest"] or ""), f"Hosted artifact has no digest: {name}")
    require(0 < artifact["size_in_bytes"] <= limit, f"Hosted artifact exceeds its size limit: {name}")
    return artifact


def download(artifact, destination, producer):
    """Download one artifact by ID, check its recorded digest, then extract its plain files."""
    _, _, limit = producer
    label = f"{artifact['name']} ({artifact['id']})"
    with tempfile.TemporaryFile(dir=destination.parent) as stream:
        subprocess.run(["gh", "api", f"repos/{REPOSITORY}/actions/artifacts/{artifact['id']}/zip"],
                       stdout=stream, check=True, timeout=DOWNLOAD_SECONDS)
        stream.seek(0)
        require(os.fstat(stream.fileno()).st_size == artifact["size_in_bytes"]
                and "sha256:" + hashlib.file_digest(stream, "sha256").hexdigest() == artifact["digest"],
                f"Downloaded artifact differs from its recorded size or digest: {label}")
        with zipfile.ZipFile(stream) as archive:
            items = archive.infolist()
            require(0 < len(items) <= MAX_FILES and sum(item.file_size for item in items) <= limit,
                    f"Artifact exceeds its extraction limits: {label}")
            for item in items:
                name = item.filename
                require(PurePosixPath(name).name == name and "\\" not in name
                        and stat.S_IFMT(item.external_attr >> 16) in (0, stat.S_IFREG),
                        f"Artifact contains more than plain files: {label}")
            destination.mkdir()
            for item in items:
                # Mode "xb" rejects duplicate names.
                with archive.open(item) as source, (destination / item.filename).open("xb") as target:
                    shutil.copyfileobj(source, target)
    print(f"Downloaded hosted artifact {label}, {artifact['digest']}")
