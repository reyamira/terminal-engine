"""Open the pull request for the next patch version after a verified stable release.

GitHub merges it when the protected checks pass. Nothing here waits for them, bypasses a rule or
changes the checkout's branch and files. Repeating a call continues or refreshes the same pull request.
"""

import contextlib
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib

import release as driver


def next_patch(version):
    """Return the patch version after a stable release, or None for a release candidate."""
    major, minor, patch, candidate = driver.parse_version(version)
    return None if candidate is not None else f"{major}.{minor}.{patch + 1}"


def remote_heads(branch):
    """Read the current server tips of main and this branch. The branch may not exist."""
    main, head = "refs/heads/main", f"refs/heads/{branch}"
    rows = driver.git("ls-remote", "--exit-code", "origin", main, head).decode().splitlines()
    commits = {reference: commit for commit, reference in map(str.split, rows)}
    return commits[main], commits.get(head)


def main_version(commit):
    driver.git("fetch", "--quiet", "--no-tags", "origin", "refs/heads/main")
    return tomllib.loads(driver.git("show", f"{commit}:Cargo.toml").decode())["package"]["version"]


@contextlib.contextmanager
def worktree(commit):
    """Yield a temporary checkout, so that the maintainer's checkout stays clean."""
    with tempfile.TemporaryDirectory(prefix="terminal-engine-next-") as temporary:
        path = Path(temporary).resolve() / "checkout"
        driver.git("worktree", "add", "--quiet", "--detach", str(path), commit)
        try:
            yield path
        finally:
            driver.git("worktree", "remove", "--force", str(path))


def commit_version(base, version, published):
    """Commit the ordinary version preparation of this exact main commit."""
    with worktree(base) as checkout:
        # Its progress must not mix with the JSON that `resume` prints. Errors use stderr.
        subprocess.run([sys.executable, "-B", "scripts/release.py", "prepare", version, "--published", published],
                       cwd=checkout, stdout=subprocess.DEVNULL, check=True)
        driver.git("-C", str(checkout), "commit", "--quiet", "--all", "-m", f"Prepare Terminal Engine {version}")
        return driver.git("-C", str(checkout), "rev-parse", "HEAD").decode().strip()


def advance(record, save):
    """Request the merge of the next patch version. SAVE persists RECORD before each remote change."""
    from local_handoff import api, endpoint, gh
    version = next_patch(record["version"])
    if version is None:
        return
    if api("user").get("login") != record["actor"]:
        raise driver.ReleaseError("The authenticated GitHub actor differs from the release owner")
    branch = f"release/{version}"
    owner = driver.REPOSITORY.partition("/")[0]
    # Read pull requests before main. A merge between both reads then shows the new version on main.
    pulls = api(endpoint(f"pulls?state=all&base=main&head={owner}:{branch}&per_page=100"))
    base, remote = remote_heads(branch)
    saved = record.get("next_version", {})
    current = main_version(base)
    if current != record["version"]:
        record["next_version"] = {**saved, "state": "complete", "main_version": current}
        save()
        return
    pull = next((item for item in pulls if item["state"] == "open"), None)
    if pulls and pull is None:
        raise driver.ReleaseError(f"{pulls[0]['html_url']} is closed, but main still has {current}. "
                                  "Reopen it, or prepare another version yourself")
    if remote is not None and remote not in (saved.get("commit"), saved.get("replaces")):
        raise driver.ReleaseError(f"Branch {branch} has commits that this release did not create")
    pushed = remote is None or remote != saved["commit"] or saved["base"] != base
    if pushed:
        saved = {"version": version, "base": base, "commit": commit_version(base, version, current),
                 "replaces": remote, "state": "preparing"}
        record["next_version"] = saved
        save()
        # The lease refuses a concurrent change of the branch. An empty value means that it must not exist.
        driver.git("push", "--quiet", f"--force-with-lease=refs/heads/{branch}:{remote or ''}",
                   "origin", f"{saved['commit']}:refs/heads/{branch}")
    if pull is None:
        # GitHub refuses a second open pull request for one branch, so a repeated request is safe.
        pull = api(endpoint("pulls"), "--method", "POST", "--raw-field", "base=main", "--raw-field", f"head={branch}",
                   "--raw-field", f"title=Prepare Terminal Engine {version}",
                   "--raw-field", f"body=Terminal Engine {current} is published and verified. "
                                  f"This change prepares {version}. It merges after the required checks pass.")
    saved["pull_request"] = pull["html_url"]
    save()
    if pushed or not pull.get("auto_merge"):
        gh("pr", "merge", pull["number"], "--repo", driver.REPOSITORY, "--auto", "--squash",
           "--match-head-commit", saved["commit"])
    # Checks that passed before can merge it at once. Otherwise a moved main needs a new base.
    merged = api(endpoint(f"pulls/{pull['number']}"))["merged"]
    if not merged and remote_heads(branch)[0] != base:
        raise driver.ReleaseError(f"main moved while {version} was prepared")
    saved["state"] = "complete" if merged else "auto-merge"
    save()
