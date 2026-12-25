#!/usr/bin/env bash
# Release every package as one version: crates.io, a GitHub release, then npm.
# Usage: scripts/release.sh [--dry-run] VERSION
# After a failure, run the same command again to continue.
# --dry-run checks and builds in a temporary worktree and publishes nothing.
# Requires Linux x86-64, git, docker, cargo and gh with credentials, curl, jq, openssl and python3.
set -euo pipefail

die() { printf 'release: %s\n' "$*" >&2; exit 1; }
say() { printf '\n==> %s\n' "$*" >&2; }
dry_run=false
if [[ ${1:-} == --dry-run ]]; then dry_run=true; shift; fi
number='(0|[1-9][0-9]*)'
[[ $# == 1 && $1 =~ ^$number\.$number\.$number$ ]] || die 'Usage: scripts/release.sh [--dry-run] VERSION'
version=$1 tag=v$1
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
root=$PWD work=$PWD cache=$PWD/target/release-cache files=$PWD/target/release-files/$version
# Each crate comes after the crates it depends on.
crates=(terminal-engine-vt-sys terminal-engine-vt terminal-engine-render-interop terminal-engine-glyphon
    terminal-engine terminal-engine-remote terminal-engine-operations)
npm=https://registry.npmjs.org

tmp=$(mktemp -d) hint=''
cleanup() {
    local status=$?
    if [[ $work != "$root" ]]; then git -C "$root" worktree remove --force "$work" || true; fi
    rm -rf -- "$tmp"
    if [[ $status != 0 && -n $hint ]]; then printf 'release: %s\n' "$hint" >&2; fi
}
trap cleanup EXIT

# Save a registry document as $tmp/body. Only HTTP 404 means absent. Any other error stops the release.
fetch() {
    local status
    status=$(curl --silent --show-error --retry 3 --max-time 60 --output "$tmp/body" --write-out '%{http_code}' "$1") ||
        die "Cannot reach $1"
    case $status in 200) ;; 404) return 1 ;; *) die "$1 returned HTTP $status" ;; esac
}
crate_exists() { fetch "https://index.crates.io/te/rm/$1" && grep -qF "\"vers\":\"$version\"" "$tmp/body"; }
npm_exists() { fetch "$npm/@reyamira%2fterminal-engine/$version"; }
npm_latest() { fetch "$npm/-/package/@reyamira%2fterminal-engine/dist-tags" && jq -r .latest "$tmp/body"; }
# Print true for a draft, false for a published release, and nothing if there is no release.
release_is_draft() {
    gh release view "$tag" --json isDraft --jq .isDraft 2> "$tmp/error" ||
        grep -q 'release not found' "$tmp/error" || die "$(<"$tmp/error")"
}

build() {
    say "Building $version in the release container"
    local image common
    common=$(git rev-parse --path-format=absolute --git-common-dir)
    rm -rf -- "$files"
    mkdir -p -- "$cache/home" "${files%/*}"
    docker build --platform linux/amd64 --iidfile "$tmp/image" - < scripts/release.Dockerfile
    image=$(<"$tmp/image")
    # A linked worktree needs the common Git directory at its original path.
    docker run --rm --init --user "$(id -u):$(id -g)" --env "VERSION=$version" --env "TOOL_IMAGE=$image" \
        --volume "$work:/work:ro" --volume "$common:$common:ro" --volume "$cache:/cache" --volume "${files%/*}:/files" \
        "$image" bash -euc '
            CARGO_TARGET_DIR=/cache/cargo/crates cargo package --workspace --exclude terminal-engine-bindings --locked
            gihon --store /cache/gihon build --local --jobs 6 --output "/files/$1"' build "${files##*/}"
    # Gihon accepts no + in a file name, but pip requires it.
    mv -- "$files/terminal_engine_bindings-$version"{_,+}directory-py3-none-linux_x86_64.whl
    (cd -- "$files" && sha256sum -- *) > "$tmp/SHA256SUMS"
    mv -- "$tmp/SHA256SUMS" "$files/"
}

[[ -z $(git status --porcelain) ]] || die 'Commit or remove local changes first.'
released=$(git ls-remote origin "refs/tags/$tag" "refs/tags/$tag^{}" | tail -n 1 | cut -f 1)
if [[ -n $released ]]; then
    [[ $dry_run == false ]] || die "$tag is already on GitHub."
    [[ $(git rev-parse HEAD) == "$released" ]] ||
        die "$tag is already on GitHub. To continue it: git fetch origin tag $tag && git switch --detach $tag"
    grep -qxF "version = \"$version\"" Cargo.toml || die "$tag does not contain version $version."
    say "Continuing $tag"
else
    latest=$(npm_latest)
    tags=$(git ls-remote origin 'refs/tags/v*' | sed -n 's|.*refs/tags/v\([0-9.]*\)$|\1|p')
    newest=$(printf '%s\n' "$latest" "$tags" | sort -V | tail -n 1)
    [[ $version != "$newest" && $(printf '%s\n' "$newest" "$version" | sort -V | tail -n 1) == "$version" ]] ||
        die "$version is not newer than $newest."
    git fetch --quiet origin main
    main=$(git rev-parse FETCH_HEAD)
    # A failed build can leave the release commit on top of main. Continue with that commit.
    [[ $(git rev-parse HEAD) == "$main" ||
        ($(git log -1 --format=%s) == "Release $tag" && $(git rev-parse HEAD^) == "$main") ]] ||
        die 'HEAD must be origin/main. To drop a release commit that is not public: git reset --keep origin/main'
    [[ -z $(git diff --name-only "$main" HEAD -- . ':!*Cargo.toml' ':!*Cargo.lock' ':!*package.json' ':!*.md') ]] ||
        die 'The local release commit changes other files. To drop it: git reset --keep origin/main'
    for crate in "${crates[@]}"; do
        ! crate_exists "$crate" || die "crates.io already has $crate $version, but GitHub has no tag $tag."
    done
    ! npm_exists || die "npm already has $version, but GitHub has no tag $tag."

    if [[ $dry_run == true ]]; then
        files+=-dry-run
        git worktree add --quiet --detach "$tmp/work" HEAD
        work=$tmp/work
        cd -- "$work"
    fi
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
    git diff --quiet || git commit --quiet --all --message "Release $tag" || { git restore .; die 'Cannot commit.'; }
    [[ $dry_run == true ]] ||
        hint='Nothing is public. To continue, run the command again. To undo the commit: git reset --keep origin/main'
    build
    if [[ $dry_run == true ]]; then say "Dry run finished. Nothing is public. Files: $files"; exit; fi

    say "Pushing main and $tag"
    hint='The push failed, or its answer was lost. Run the command again: it checks the tag on GitHub.'
    git push --atomic origin HEAD:refs/heads/main "HEAD:refs/tags/$tag"
fi
hint="$tag is on GitHub, but the release is not complete. Run the command again from this commit to continue."

draft=$(release_is_draft)
if [[ ! -f $files/SHA256SUMS ]]; then
    # npm can already have the published files, and a new build can differ from them.
    if [[ $draft == false ]]; then
        rm -rf -- "$files"
        gh release download "$tag" --dir "$files"
    else
        build
    fi
fi
(cd -- "$files" && sha256sum --check --strict --quiet SHA256SUMS) || die "Files are damaged. Delete $files first."

for crate in "${crates[@]}"; do
    if crate_exists "$crate"; then say "crates.io already has $crate $version"; continue; fi
    say "Publishing $crate $version"
    cargo publish --locked --no-verify --package "$crate" # The container already verified the packages.
done

say "Publishing the GitHub release"
if [[ -z $draft ]]; then
    gh release create "$tag" --draft --verify-tag --generate-notes --title "Terminal Engine $version"
fi
if [[ $draft != false ]]; then # A published release is immutable, so the draft must be complete.
    gh release upload "$tag" "$files"/* --clobber
    assets=$(gh release view "$tag" --json assets --jq '.assets[].name' | sort)
    [[ $assets == "$(cd -- "$files" && printf '%s\n' * | sort)" ]] ||
        die "The files of the draft differ from $files. Delete the other files from the draft first."
    gh release edit "$tag" --draft=false
fi

say "Publishing npm"
if ! npm_exists; then
    run=$(gh workflow run publish-npm.yml --ref main --raw-field "tag=$tag")
    [[ $run =~ /actions/runs/([0-9]+) ]] || die 'GitHub did not name the npm run. Wait for it, then run this again.'
    gh run watch "${BASH_REMATCH[1]}" --exit-status --compact --interval 10
fi
for ((attempt = 1; ; attempt++)); do # The public registry can show a new version late.
    if npm_exists && [[ $(npm_latest) == "$version" ]]; then break; fi
    ((attempt < 60)) || die "npm does not show $version as latest."
    sleep 5
done
npm_exists
integrity=sha512-$(openssl dgst -sha512 -binary "$files/reyamira-terminal-engine-$version.tgz" | base64 --wrap=0)
[[ $(jq -r .dist.integrity "$tmp/body") == "$integrity" ]] || die "npm has other contents for $version."
say "Released $version"
