#!/usr/bin/env python3
"""Statically verify imported local releases; never execute their payloads."""

import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import zipfile

sys.dont_write_bytecode = True
from release import LOCAL_STAGES, ReleaseError

REPOSITORY = "reyamira/terminal-engine"
WORKFLOW = f"{REPOSITORY}/.github/workflows/sign-local.yml"
PREDICATE_TYPE = "https://terminal-engine.dev/attestations/local-release/v1"
MAX_FILE = 512 * 1024 * 1024
MAX_TOTAL = 4 * 1024 * 1024 * 1024
MAX_MEMBERS = 50000
CI_WORKFLOW = ".github/workflows/ci.yml"
PLATFORM_MODES = ("platform", "full", "release")
NATIVE_PLATFORM = "platforms / Native C and installed Python / "
# Exact Actions job names. Each entry needs one successful job; the Apple provider is a dispatch choice.
PLATFORM_JOBS = (
    ("Select checks and validate inputs",),
    (NATIVE_PLATFORM + "ubuntu-24.04-arm",),
    (NATIVE_PLATFORM + "macos-15-intel",),
    (NATIVE_PLATFORM + "blacksmith-6vcpu-macos-15", NATIVE_PLATFORM + "macos-15"),
    (NATIVE_PLATFORM + "Alpine x86_64 musl",),
    ("portable / metal / native compile and link",),
)


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def subject_checksums(files):
    return "".join(f"{value}  {name}\n" for name, value in sorted(files.items()))


def verification_record(predicate):
    record = {
        "bundle_sha256": predicate["approval"]["bundle_sha256"],
        "public_manifest_sha256": predicate["public_manifest_sha256"],
        "source_commit": predicate["source"]["commit"], "asset_id": predicate["approval"]["asset_id"],
        "checks": ["archive safety and resource limits", "exact public allowlist and digests",
                   "native package identities and shared library", "browser archive metadata and static ELF target"],
        "local_validation_claims": "Not independently repeated by the hosted verifier",
    }
    if "artifact_privacy" in predicate:
        from artifact_privacy import POLICY_ID
        require(predicate["artifact_privacy"] == {"policy": POLICY_ID}, "Unknown artifact privacy policy")
        record["checks"].append("public artifact privacy: " + POLICY_ID)
    if "release_evidence" in predicate:
        evidence = predicate["release_evidence"]
        hosted = evidence["hosted_platforms"]
        record["checks"].append(f"hosted platform jobs: run {hosted['run_id']}, attempt {hosted['run_attempt']}")
        record["local_linux_checks"] = evidence["local_linux"]
    return record


def require(condition, message):
    if not condition:
        raise ValueError(message)


def safe_name(name):
    path = PurePosixPath(name)
    require(name and not path.is_absolute() and ".." not in path.parts
            and not any(character in name for character in ("\n", "\r", "\0", "\\"))
            and path.as_posix() == name.rstrip("/"),
            f"Unsafe archive path: {name}")
    return path


def members(archive, public=False):
    seen, regular, aliases, total = set(), set(), [], 0
    for count, item in enumerate(archive, 1):
        path = safe_name(item.name)
        require(path.as_posix() not in seen, f"Duplicate archive member: {item.name}")
        seen.add(path.as_posix())
        if item.issym() and not public:
            # Native SDKs use a same-directory SONAME alias. Never follow links.
            target = safe_name(item.linkname)
            require(len(target.parts) == 1, "Package alias must name a sibling")
            aliases.append((path.parent / target).as_posix())
        else:
            require(item.isfile() or (item.isdir() and not public), f"Non-regular archive member: {item.name}")
        if item.isfile():
            regular.add(path.as_posix())
        require(not item.mode & 0o6000, "Privileged archive file mode")
        total += item.size
        require(count <= MAX_MEMBERS and 0 <= item.size <= MAX_FILE and total <= MAX_TOTAL,
                "Archive exceeds import resource limits")
        if public:
            require((len(path.parts) == 1 and item.name == "public-manifest.json")
                    or (len(path.parts) == 2 and path.parts[0] in ("native", "browser")),
                    f"Unexpected public archive member: {item.name}")
        yield item
    require(all(target in regular for target in aliases), "Package alias must target a regular sibling")


def preflight(path):
    if path.name.endswith((".tar.gz", ".tgz")):
        with tarfile.open(path, "r:gz") as archive:
            for _ in members(archive):
                pass
    elif path.suffix in (".whl", ".jar", ".nupkg"):
        with zipfile.ZipFile(path) as archive:
            seen, total = set(), 0
            for count, item in enumerate(archive.infolist(), 1):
                name = safe_name(item.filename).as_posix()
                mode = item.external_attr >> 16
                require(name not in seen and not stat.S_ISLNK(mode)
                        and (stat.S_IFMT(mode) in (0, stat.S_IFREG, stat.S_IFDIR)),
                        "Duplicate or non-regular ZIP member")
                seen.add(name)
                total += item.file_size
                require(count <= MAX_MEMBERS and item.file_size <= MAX_FILE and total <= MAX_TOTAL,
                        "ZIP exceeds import resource limits")


def platform_coverage(names):
    """Require exactly one job for each platform that a local release cannot check."""
    for choices in PLATFORM_JOBS:
        require(sum(name in names for name in choices) == 1,
                f"Expected one hosted platform job: {' or '.join(choices)}")


def platform_evidence(run, pages, commit):
    """Accept only successful exact-commit platform jobs from a trusted main dispatch.

    A run can succeed with skipped jobs, so its conclusion alone proves no coverage.
    """
    require(re.fullmatch(r"[0-9a-f]{40}", commit), "Expected exact source commit")
    mode, _, tested = run["display_title"].partition(" / ")
    require(run["path"] == CI_WORKFLOW and run["event"] == "workflow_dispatch"
            and run["head_branch"] == "main" and run["head_sha"] == commit and tested == commit
            and run["repository"]["full_name"] == REPOSITORY
            and (run["head_repository"] or {}).get("full_name") == REPOSITORY and mode in PLATFORM_MODES,
            "Hosted platform evidence must be a ci.yml dispatch on main at this exact commit")
    require(run["status"] == "completed" and run["conclusion"] == "success",
            "The hosted platform run did not complete successfully")
    jobs = [job for page in pages for job in page["jobs"]]
    require(jobs and len(jobs) == pages[0]["total_count"], "Incomplete hosted platform job list")
    selected = {}
    for choices in PLATFORM_JOBS:
        label = " or ".join(choices)
        attempts = [job for job in jobs if job["name"] in choices]
        require(attempts, f"Missing hosted platform job: {label}")
        # A rerun can repeat only failed jobs. Judge the latest attempt of each job.
        latest = max(job["run_attempt"] for job in attempts)
        current = [job for job in attempts if job["run_attempt"] == latest]
        require(len(current) == 1, f"Ambiguous hosted platform job: {label}")
        job = current[0]
        require(job["run_id"] == run["id"] and job["head_sha"] == commit and latest <= run["run_attempt"],
                f"Hosted platform job belongs to another run or commit: {label}")
        require(job["status"] == "completed" and job["conclusion"] == "success",
                f"Hosted platform job did not succeed: {label}")
        selected[job["name"]] = job["id"]
    platform_coverage(selected)
    return {"repository": REPOSITORY, "workflow": CI_WORKFLOW, "commit": commit, "mode": mode,
            "run_id": run["id"], "run_attempt": run["run_attempt"], "jobs": selected}


def check_evidence(evidence, manifest, commit):
    """Bind the local claims to the public manifest and the hosted record to this source."""
    require(evidence["local_linux"] == manifest.get("local_checks") == list(LOCAL_STAGES),
            "Missing or incomplete local Linux check claims")
    hosted = evidence["hosted_platforms"]
    require(hosted["repository"] == REPOSITORY and hosted["workflow"] == CI_WORKFLOW
            and hosted["commit"] == commit and hosted["mode"] in PLATFORM_MODES,
            "Hosted platform evidence has a different source")
    platform_coverage(hosted["jobs"])


def public_payload(directory, commit):
    from release import native_payload, packages
    from local_browser import validate_output

    manifest = json.loads((directory / "public-manifest.json").read_text())
    require(manifest.get("schema") == 1 and manifest.get("repository") == REPOSITORY
            and manifest.get("commit") == commit, "Public manifest source mismatch")
    version = manifest["version"]
    packages(version)
    expected = manifest["files"]
    require(isinstance(expected, dict) and expected, "Missing public file digests")
    actual = {}
    for area in ("native", "browser"):
        for path in (directory / area).iterdir():
            require(path.is_file() and not path.is_symlink(), "Unexpected public payload entry")
            preflight(path)
            actual[f"{area}/{path.name}"] = sha256(path)
    require(actual == expected, "Public manifest files or digests differ")
    native = json.loads((directory / "native/release-manifest.json").read_text())
    calculated = native_payload(directory / "native", version, commit)
    require(all(native.get(key) == value for key, value in calculated.items()),
            "Native manifest differs from exact package contents")
    compatibility = native["compatibility"]
    require(compatibility.get("initial_stable_bootstrap") is False,
            "Imported releases cannot bootstrap stable compatibility")
    baselines = compatibility.get("baseline_sha256", {})
    require(set(baselines) == {"first", "latest"}
            and all(re.fullmatch(r"[0-9a-f]{64}", value) for value in baselines.values()),
            "Missing first/latest compatibility baseline digest claims")
    browser = validate_output(directory / "browser", commit, version)
    require({f"browser/{name}": digest for name, digest in browser.items()}
            == {name: digest for name, digest in actual.items() if name.startswith("browser/")},
            "Browser validator export differs")
    return manifest


def import_bundle(archive, digest, commit, output, asset_id, approver, platform_run, platform_jobs):
    from local_handoff import validate_bundle

    require(re.fullmatch(r"[0-9a-f]{40}", commit), "Expected exact source commit")
    require(0 < archive.stat().st_size <= MAX_TOTAL, "Public bundle exceeds import size limit")
    require(re.fullmatch(r"[0-9a-f]{64}", digest) and sha256(archive) == digest,
            "Public bundle SHA256 differs from approved digest")
    require(re.fullmatch(r"[1-9][0-9]*", asset_id), "Expected immutable release asset ID")
    require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9-]{0,38}", approver), "Expected trusted approving actor")
    require(not output.exists(), "Refusing to replace verifier output")
    hosted = platform_evidence(platform_run, platform_jobs, commit)
    output.mkdir(parents=True)
    with tarfile.open(archive, "r:gz") as bundle:
        for item in members(bundle, public=True):
            path = output / item.name
            path.parent.mkdir(exist_ok=True)
            with bundle.extractfile(item) as source, path.open("xb") as target:
                shutil.copyfileobj(source, target)
    manifest = public_payload(output, commit)
    validate_bundle(archive, manifest)
    evidence = {"local_linux": manifest.get("local_checks"), "hosted_platforms": hosted}
    check_evidence(evidence, manifest, commit)
    from artifact_privacy import POLICY_ID
    from release import private_artifacts
    private_artifacts([output / "native", output / "browser"])
    name = f"local-public-{commit}.tar.gz"
    shutil.copyfile(archive, output / name)
    subjects = {path.relative_to(output).as_posix(): sha256(path)
                for path in output.rglob("*") if path.is_file()}
    predicate = {
        "schema": 1, "origin": "local-linux", "verification": "hosted-static",
        "source": {"repository": REPOSITORY, "commit": commit, "ref": "refs/heads/main"},
        "approval": {"method": "workflow_dispatch", "actor": approver,
                     "asset_id": asset_id, "bundle_sha256": digest},
        "public_manifest_sha256": subjects["public-manifest.json"],
        "native_manifest_sha256": subjects["native/release-manifest.json"],
        "files": subjects,
        "artifact_privacy": {"policy": POLICY_ID},
        "release_evidence": evidence,
        "limitations": ["Local build host and maintainer are trusted; source-to-binary correspondence is not independently proven.",
                        "Local Linux checks are maintainer claims from the local host, not hosted results.",
                        "Hosted platform jobs tested the same source commit, not these package bytes.",
                        "Hosted verification does not execute payloads or repeat local runtime, compatibility, or hardware checks."],
    }
    (output / "local-origin.json").write_text(json.dumps(predicate, indent=2, sort_keys=True) + "\n")
    (output / "subjects.sha256").write_text(subject_checksums(subjects))
    (output / "verification.json").write_text(json.dumps(verification_record(predicate), indent=2, sort_keys=True) + "\n")
    return predicate


def verify_attestation(path, bundle, commit):
    require(re.fullmatch(r"[0-9a-f]{40}", commit), "Expected exact trusted commit")
    result = subprocess.run([
        "gh", "attestation", "verify", str(path), "--bundle", str(bundle), "--repo", REPOSITORY,
        "--predicate-type", PREDICATE_TYPE, "--source-digest", commit, "--source-ref", "refs/heads/main",
        "--signer-digest", commit, "--signer-workflow", WORKFLOW, "--deny-self-hosted-runners", "--format", "json",
    ], check=True, stdout=subprocess.PIPE, text=True)
    verified = json.loads(result.stdout)
    require(isinstance(verified, list) and verified, "No verified local-origin attestation")
    for entry in verified:
        statement = entry["verificationResult"]["statement"]
        predicate = statement["predicate"]
        require(statement["predicateType"] == PREDICATE_TYPE and predicate.get("schema") == 1
                and predicate.get("origin") == "local-linux" and predicate.get("verification") == "hosted-static"
                and predicate.get("source") == {"repository": REPOSITORY, "commit": commit, "ref": "refs/heads/main"},
                "Local attestation type, origin or source differs")
        approval = predicate["approval"]
        require(approval.get("method") == "workflow_dispatch"
                and isinstance(approval.get("actor"), str) and bool(approval["actor"])
                and re.fullmatch(r"[1-9][0-9]*", approval.get("asset_id", ""))
                and re.fullmatch(r"[0-9a-f]{64}", approval.get("bundle_sha256", "")),
                "Missing exact local approval binding")
        digest = sha256(path)
        require(any(subject.get("digest", {}).get("sha256") == digest for subject in statement["subject"]),
                "Verified statement does not bind this artifact")
        require(any(PurePosixPath(name).name == path.name and value == digest
                    for name, value in predicate["files"].items()), "Local predicate does not bind this artifact")
    require(all(entry["verificationResult"]["statement"]["predicate"] == predicate for entry in verified),
            "Ambiguous local-origin attestations")
    return predicate


def verify_signed(directory, commit, bundle_sha256):
    from local_handoff import validate_bundle

    require(re.fullmatch(r"[0-9a-f]{40}", commit)
            and re.fullmatch(r"[0-9a-f]{64}", bundle_sha256), "Expected exact source and bundle digests")
    archive = directory / f"local-public-{commit}.tar.gz"
    require(sha256(archive) == bundle_sha256, "Signed handoff differs from the approved bundle")
    predicate = verify_attestation(archive, directory / "attestation.jsonl", commit)
    require(predicate["approval"]["bundle_sha256"] == bundle_sha256,
            "Signed approval differs from expected public bundle digest")
    require(json.loads((directory / "local-origin.json").read_text()) == predicate,
            "Detached local predicate differs from verified attestation")
    files = {path.relative_to(directory).as_posix(): sha256(path)
             for path in directory.rglob("*") if path.is_file()}
    metadata = {"attestation.jsonl", "local-origin.json", "subjects.sha256", "verification.json"}
    require(set(files) == set(predicate["files"]) | metadata
            and all(files[name] == digest for name, digest in predicate["files"].items()),
            "Signed handoff file allowlist or digests differ")
    require(not any(path.is_symlink() for path in directory.rglob("*")), "Signed handoff contains links")
    require((directory / "subjects.sha256").read_text() == subject_checksums(predicate["files"]),
            "Detached subject checksums differ from verified attestation")
    require(json.loads((directory / "verification.json").read_text()) == verification_record(predicate),
            "Detached verification claims differ from verified attestation")
    require(predicate["public_manifest_sha256"] == files["public-manifest.json"]
            and predicate["native_manifest_sha256"] == files["native/release-manifest.json"],
            "Signed manifest digest fields differ from signed files")
    manifest = public_payload(directory, commit)
    validate_bundle(archive, manifest)
    # Older signatures did not claim the current privacy policy or combined evidence. Keep their original meaning.
    if "artifact_privacy" in predicate:
        from release import private_artifacts
        private_artifacts([directory / "native", directory / "browser"])
    if "release_evidence" in predicate:
        check_evidence(predicate["release_evidence"], manifest, commit)
    return predicate


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--asset-id", required=True)
    parser.add_argument("--approver", required=True)
    parser.add_argument("--platform-run", type=Path, required=True, help="Actions run JSON for the hosted platform checks")
    parser.add_argument("--platform-jobs", type=Path, required=True, help="slurped Actions job pages for every attempt of that run")
    args = parser.parse_args()
    try:
        predicate = import_bundle(args.archive, args.sha256, args.commit, args.output, args.asset_id, args.approver,
                                  json.loads(args.platform_run.read_text()), json.loads(args.platform_jobs.read_text()))
        print(json.dumps({"bundle_sha256": args.sha256, "public_manifest_sha256": predicate["public_manifest_sha256"]}))
    except (ReleaseError, OSError, ValueError, KeyError, TypeError, tarfile.TarError, zipfile.BadZipFile, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Local release verification failed: {error}\n")


if __name__ == "__main__":
    main()
