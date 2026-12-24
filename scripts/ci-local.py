#!/usr/bin/env python3
"""Run offline CI checks, preview routing, and optionally run selected browser checks or act's plan job."""

import argparse
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
import ci
from gihon import PREPARED, trusted_program

ROOT = Path(__file__).resolve().parent.parent


def run(*args, cwd=ROOT, env=None, capture=False):
    return subprocess.run(args, cwd=cwd, env=env, check=True,
                          stdout=subprocess.PIPE if capture else None).stdout


def git(*args, cwd=ROOT, env=None):
    return run("git", *args, cwd=cwd, env=env, capture=True)


def resolve_base(value):
    if value is None:
        try:
            return git("merge-base", "HEAD", "refs/heads/main").decode().strip()
        except subprocess.CalledProcessError:
            value = "HEAD"
    return git("rev-parse", "--verify", "--end-of-options", value + "^{commit}").decode().strip()


def changed_paths(base):
    return os.fsdecode(git("diff", "--no-renames", "--name-only", "-z", base, "--")).split("\0")[:-1]


def act_plan(base, image, cache):
    act = shutil.which("act") or shutil.which("act", path=str(ROOT / "target/ci-tools/bin"))
    if act is None:
        raise ValueError("Install nektos/act and a local Docker engine before using --act-plan.")
    if image == "-self-hosted" or image.startswith("-"):
        raise ValueError("--image must name a container image, not a host runner or option.")
    docker_host = os.environ.get("DOCKER_HOST", "")
    if docker_host and not docker_host.startswith("unix://"):
        raise ValueError("--act-plan permits only a local Unix Docker socket.")
    if not (PREPARED / "trust.json").is_file():
        raise ValueError("Prepare Gihon with scripts/gihon.py --prepare-source PATH before using --act-plan.")
    record = json.loads((PREPARED / "trust.json").read_text())
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="terminal-engine-ci-") as temporary:
        temporary = Path(temporary)
        home = temporary / "home"
        home.mkdir()
        # Do not load host credentials, dotenv files, Git configuration, or any .actrc.
        env = {
            "PATH": os.environ.get("PATH", os.defpath),
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(home / "config"),
            "XDG_CACHE_HOME": str(cache),
            "DOCKER_CONFIG": str(home / "docker"),
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_TERMINAL_PROMPT": "0",
        }
        if docker_host:
            env["DOCKER_HOST"] = docker_host
        workspace = temporary / "workspace"
        run("git", "init", "--quiet", str(workspace), cwd=temporary, env=env)
        head = git("rev-parse", "HEAD").decode().strip()
        run("git", "fetch", "--quiet", "--no-tags", "--depth=1", str(ROOT), base, head,
            cwd=workspace, env=env)
        run("git", "read-tree", head, cwd=workspace, env=env)
        # Copy only tracked worktree files. Never copy .git/config or untracked secrets.
        tracked = os.fsdecode(git("ls-files", "-z")).split("\0")[:-1]
        for name in tracked:
            source, destination = ROOT / name, workspace / name
            if not source.exists() and not source.is_symlink():
                continue
            if not source.resolve().is_relative_to(ROOT):
                raise ValueError(f"Tracked path leaves the checkout: {name}")
            destination.parent.mkdir(parents=True, exist_ok=True)
            if source.is_symlink():
                destination.symlink_to(os.readlink(source))
            else:
                shutil.copy2(source, destination)
        run("git", "add", "--force", "--all", cwd=workspace, env=env)
        tree = git("write-tree", cwd=workspace, env=env).decode().strip()
        synthetic = git("-c", "user.name=Local CI", "-c", "user.email=local-ci@localhost",
                        "commit-tree", tree, "-p", head, "-m", "Local CI worktree snapshot",
                        cwd=workspace, env=env).decode().strip()
        run("git", "update-ref", "refs/heads/local-ci", synthetic, cwd=workspace, env=env)
        run("git", "symbolic-ref", "HEAD", "refs/heads/local-ci", cwd=workspace, env=env)
        run("git", "remote", "add", "origin", "https://github.com/local/terminal-engine.git",
            cwd=workspace, env=env)
        # Give the plan job the program that this checkout prepared. The job never builds or downloads one here.
        prepared = workspace / PREPARED.relative_to(ROOT)
        prepared.mkdir(parents=True)
        shutil.copy2(trusted_program(PREPARED / "gihon", record["sha256"])[0], prepared / "gihon")
        shutil.copy2(PREPARED / "trust.json", prepared / "trust.json")
        repository = {"full_name": "local/terminal-engine", "name": "terminal-engine",
                      "owner": {"login": "local"}, "fork": True, "default_branch": "main"}
        event = temporary / "pull-request.json"
        event.write_text(json.dumps({
            "action": "synchronize", "number": 1, "repository": repository,
            "pull_request": {
                "number": 1, "head": {"sha": synthetic, "ref": "local-ci", "repo": repository},
                "base": {"sha": base, "ref": "main", "repo": repository},
            },
        }))
        command = [
            act, "pull_request", "--directory", str(workspace),
            "--workflows", str(workspace / ".github/workflows/ci.yml"), "--job", "plan",
            "--eventpath", str(event), "--platform", "ubuntu-24.04=" + image,
            "--container-architecture", "linux/amd64", "--container-daemon-socket", "-",
            "--network", "bridge", "--action-offline-mode", "--pull=false", "--rm",
            "--action-cache-path", str(cache / "actions"),
            "--no-cache-server",
            # The snapshot has no other ignored file than the prepared program.
            "--use-gitignore=false",
            "--secret-file", os.devnull, "--var-file", os.devnull,
            "--env-file", os.devnull, "--input-file", os.devnull,
            "--secret", "GITHUB_TOKEN=", "--env", "GH_TOKEN=",
        ]
        print("Running only the local PR plan job:", shlex.join(command), flush=True)
        print("Offline action mode reuses cached actions; missing inputs can still download.", flush=True)
        run(*command, cwd=temporary, env=env)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("paths", nargs="*", help="preview these repository-relative paths instead of the tracked diff")
    parser.add_argument("--base", help="local commit/ref for the diff (default: merge-base with local main, else HEAD)")
    parser.add_argument("--act-plan", action="store_true", help="also run only the Linux plan job with nektos/act")
    parser.add_argument("--browser", action="store_true",
                        help="also build and run selected WASM and browser host checks with installed local tools")
    parser.add_argument("--image", default="ghcr.io/catthehacker/ubuntu:act-24.04",
                        help="act Linux runner image; a local digest-pinned image is recommended")
    parser.add_argument("--cache-dir", type=Path,
                        default=Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")) / "terminal-engine/ci-local",
                        help="persistent local action and workflow caches")
    args = parser.parse_args()
    if args.paths and (args.act_plan or args.browser):
        parser.error("explicit paths preview routing only; use --base with --act-plan or --browser")
    lint = shutil.which("actionlint")
    if lint is None:
        parser.error("Install actionlint first. The default checks require no network or credentials.")
    run(lint, *(str(path) for path in sorted((ROOT / ".github/workflows").glob("*.yml"))))
    run(sys.executable, "-B", "scripts/test-ci.py")
    base = resolve_base(args.base)
    paths = args.paths if args.paths else changed_paths(base)
    print(f"Diff base: {base}")
    print("Changed paths (both sides of renames):")
    for path in paths:
        print("  " + repr(path))
    selected = ci.affected(paths)
    print("Selected checks: " + (", ".join(sorted(selected)) or "none"), flush=True)
    # The same build-free checks the CI plan job runs for this selection.
    checks = []
    if "privacy" in selected:
        checks += [["scripts/test-artifact-sensitive.py"], ["scripts/test-artifact-privacy.py"]]
    if "release" in selected:
        checks.append(["scripts/test-release-tools.py"])
    if "browser" in selected:
        checks.append(["scripts/package-browser.py", "check"])
    # The hosted source job runs this inventory before it packages and builds.
    if "source" in selected:
        checks.append(["scripts/source_inventory.py", "check"])
    for check in checks:
        run(sys.executable, "-B", *check)
    browser_scopes = selected & ci.BROWSER_SCOPES
    if args.browser and browser_scopes:
        run("bash", "scripts/check-browser.sh", ",".join(sorted(browser_scopes)))
    if args.act_plan:
        act_plan(base, args.image, args.cache_dir.expanduser().resolve())


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"ci-local: {error}", file=sys.stderr)
        sys.exit(1)
