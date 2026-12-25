#!/usr/bin/env bash
# First job of .github/workflows/release.yml. Usage: scripts/prepare-release.sh VERSION
# Select or make the release commit, push it as branch release/vVERSION, and write it to GITHUB_OUTPUT.
# The branch keeps the commit on GitHub. main does not change.
set -euo pipefail

die() { printf '::error::%s\n' "$*" >&2; exit 1; }
version=$1
email='41898282+github-actions[bot]@users.noreply.github.com'
crates=$(<scripts/release-crates.txt)
state=$(scripts/release-state.sh "$version")
read -r _ public _ <<< "$state"
if [[ $public == - ]]; then public=''; fi

if [[ -n $public ]] && git fetch --quiet --no-tags origin "$public"; then
    echo "::warning::$version is already public in part. This run continues its commit $public, not the newest main."
    git checkout --quiet --detach "$public"
    [[ -f scripts/build-release.sh ]] || die "$version was released before this workflow existed."
else
    python3 - "$version" <<'PYTHON'
import re, subprocess, sys, tomllib
from pathlib import Path

new, number = sys.argv[1], r"\d+\.\d+\.\d+"
old = re.escape(tomllib.loads(Path("Cargo.toml").read_text())["package"]["version"])
rules = {
    # Package versions and exact pins of path dependencies. A lock entry with a source is not local.
    "Cargo.toml": [rf'^(version = "){old}(?="$)', rf'^(.*\bpath = .*\bversion = "=){old}(?=")',
                   rf'^(.*\bversion = "=){old}(?=".*\bpath = )'],
    "Cargo.lock": [rf'^(name = "terminal-engine[\w-]*"\nversion = "){old}(?="\n(?!source))'],
    "package.json": [rf'^(  "version": "){old}(?=")'],
    # Install examples and links. Other version numbers in the documentation are history.
    ".md": [rf'^((?:terminal-engine|libghostty-vt)[\w-]* = .*"=){number}(?=")', rf"(published version `){number}(?=`)",
            rf"(terminal-engine/blob/v){number}(?=/)", rf"(`terminal-engine-[\w-]+` ){number}\b"],
}
names = subprocess.check_output(
    ["git", "ls-files", "-z", "*Cargo.toml", "*Cargo.lock", "crates/wasm/package.json", "README.md", "docs/*.md",
     "crates/*.md", "website/content/quickstart.md"], text=True)
for path in map(Path, names.split("\0")[:-1]):
    text = before = path.read_text()
    for rule in rules[".md" if path.suffix == ".md" else path.name]:
        text = re.sub(rule, lambda match: match[1] + new, text, flags=re.MULTILINE)
    if text != before:
        path.write_text(text)
PYTHON
    # The same main commit and version always give the same release commit, also in a rerun.
    # main can already have this version. The commit is then empty.
    date=$(git log -1 --format=%cI)
    GIT_AUTHOR_DATE=$date GIT_COMMITTER_DATE=$date git -c user.name='github-actions[bot]' \
        -c user.email="$email" -c commit.gpgsign=false \
        commit --quiet --all --allow-empty --message "Release v$version"
    [[ -z $public || $(git rev-parse HEAD) == "$public" ]] ||
        die "Commit $public of $version is gone, and this run cannot make it again. Re-run all jobs of the first run."
fi

# Stop unless exactly the listed crates are publishable, and they and the npm package have this version.
found=$({
    cargo metadata --no-deps --format-version=1 |
        jq -r '.packages[] | select(.publish != []) | "\(.name) \(.version)"'
    jq -r '"\(.name) \(.version)"' crates/wasm/package.json
} | sort)
expected=$(printf '%s\n' "$crates" @reyamira/terminal-engine | sed "s/\$/ $version/" | sort)
[[ $found == "$expected" ]] || die "Every published package must have version $version. Found: ${found//$'\n'/, }"

commit=$(git rev-parse HEAD)
branch=refs/heads/release/v$version
old=$(git ls-remote origin "$branch" | cut -f 1)
# Public crates decide the commit. Before that, an older run must not undo a newer one.
if [[ -z $public && -n $old && $old != "$commit" ]]; then
    git fetch --quiet --no-tags origin "$branch"
    [[ $(git log -1 --format='%ce %s' "$old") == "$email Release v$version" ]] ||
        die "Branch release/v$version has commit $old, which this workflow did not make. The branch is unchanged."
    git merge-base --is-ancestor "$old^" "$commit^" ||
        die "A newer run prepared $version from $(git rev-parse "$old^"). Continue that run. The branch is unchanged."
fi
# The lease refuses the push if the branch changed after this check.
git push --quiet --force-with-lease="$branch:$old" origin "$commit:$branch"
echo "commit=$commit" >> "$GITHUB_OUTPUT"
echo "Release commit: $commit"
