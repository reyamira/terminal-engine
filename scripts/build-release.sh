#!/usr/bin/env bash
# Build the six release packages in the container of release.Dockerfile. Nothing is published.
# Usage: scripts/build-release.sh [VERSION]
# Output: target/release-files/VERSION with SHA256SUMS. VERSION must be the version of this checkout, its default.
# Requires Linux x86-64, git and docker. Works on any branch. Gihon builds only files that Git tracks.
#        scripts/build-release.sh --check VERSION DIR
# Stop unless DIR has exactly the six packages and their SHA256SUMS.
set -euo pipefail

die() { printf 'build-release: %s\n' "$*" >&2; exit 1; }
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
check=''
if [[ ${1:-} == --check ]]; then check=$3; shift; fi
found=$(sed -n '0,/^version = "/s/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml")
version=${1:-$found}
names=(
    "reyamira-terminal-engine-$version.tgz"
    "terminal-engine-browser-host-$version-x86_64-unknown-linux-gnu.tar.gz"
    "terminal-engine-c-$version-x86_64-unknown-linux-gnu-directory.tar.gz"
    "terminal-engine-go-$version-x86_64-unknown-linux-gnu.tar.gz"
    "terminal-engine-node-$version-x86_64-unknown-linux-gnu.tgz"
    "terminal_engine_bindings-$version+directory-py3-none-linux_x86_64.whl"
)
check_files() (
    cd -- "$1"
    [[ $(printf '%s\n' * | sort) == "$(printf '%s\n' "${names[@]}" SHA256SUMS | sort)" ]] || die "Wrong files: $(echo *)"
    sha256sum -- "${names[@]}" | cmp - SHA256SUMS
)
if [[ -n $check ]]; then check_files "$check"; exit; fi

cd -- "$root"
[[ $version == "$found" ]] || die "This checkout has version $found, not $version."
cache=${TE_RELEASE_CACHE:-$PWD/target/release-cache} files=$PWD/target/release-files/$version
common=$(git rev-parse --path-format=absolute --git-common-dir)
# BUILD.json names the commit, but only if the tracked files have no other changes.
commit=''
if [[ -z $(git status --porcelain --untracked-files=no) ]]; then commit=$(git rev-parse HEAD); fi

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
rm -rf -- "$files.new"
mkdir -p -- "$cache/home" "${files%/*}"
docker build --platform linux/amd64 --iidfile "$tmp/image" - < scripts/release.Dockerfile
image=$(<"$tmp/image")
# Rootless Docker maps container root to the account that owns the bind mounts.
security=$(docker info --format '{{json .SecurityOptions}}')
user="$(id -u):$(id -g)"
if [[ $security == *'"name=rootless"'* ]]; then user=0:0; fi
# A linked worktree needs the common Git directory at its original path.
docker run --rm --init --user "$user" --env "VERSION=$version" --env "TOOL_IMAGE=$image" \
    --env "RELEASE_COMMIT=$commit" --volume "$PWD:/work:ro" --volume "$common:$common:ro" \
    --volume "$cache:/cache" --volume "${files%/*}:/files" \
    "$image" gihon --store /cache/gihon build --local --jobs 6 \
    --product c --product python --product node --product go --product npm --product host \
    --output "/files/$version.new"
cd -- "$files.new"
# Gihon accepts no + in a file name, but pip requires it.
mv -- "terminal_engine_bindings-$version"{_,+}directory-py3-none-linux_x86_64.whl
sha256sum -- "${names[@]}" > SHA256SUMS
check_files .
# Only complete files get the final name.
rm -rf -- "$files"
mv -- "$files.new" "$files"
printf '%s\n' "$files"
