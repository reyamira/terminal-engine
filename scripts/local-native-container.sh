#!/usr/bin/env bash
# Provision once, warm download caches, then run the native gate without a network.
set -euo pipefail

# Download preparation follows dependency inputs, not unrelated source commits.
native_download_inputs() {
    {
        git ls-files -z -- Cargo.lock Cargo.toml '**/Cargo.lock' '**/Cargo.toml' \
            '.cargo/config*' '**/.cargo/config*' \
            crates/native/libghostty-vt-sys/native/inputs.rs \
            'crates/bindings/typescript/package*.json' | xargs -0 sha256sum
        sha256sum "$1" | cut -d ' ' -f1
    } | sha256sum | cut -d ' ' -f1
}

usage() {
    printf '%s\n' \
        'Usage: bash scripts/local-native-container.sh --prepare' \
        '       bash scripts/local-native-container.sh ABS_TEMP_ROOT' \
        'Requires Docker on Linux x86_64. --prepare installs tools and downloads only.' \
        'ABS_TEMP_ROOT must contain native/ and private/ from local-native.sh.' \
        'TE_LOCAL_NATIVE_CACHE_ROOT overrides ~/.cache/terminal-engine/local-native.' \
        'TE_LOCAL_NATIVE_CPUS falls back to TE_LOCAL_JOBS, then 2; TE_LOCAL_NATIVE_MEMORY defaults to 16g.' \
        'A build also needs the Gihon program that scripts/gihon.py selects. It must be static for the image.'
}

if [[ ${1:-} == --warm ]]; then
    (($# == 1)) || exit 2
    mkdir -p "$HOME" "$CARGO_HOME" "$CARGO_TARGET_DIR" "$ZIG_GLOBAL_CACHE_DIR/p" \
        "$npm_config_cache" "$DOTNET_CLI_HOME" "$NUGET_PACKAGES" "$GOCACHE" /cache/sources "$ZIG_GLOBAL_CACHE_DIR/tmp"
    pins=crates/native/libghostty-vt-sys/native/inputs.rs
    commit=$(sed -n 's/^pub const GHOSTTY_COMMIT: &str = "\([^"]*\)";.*/\1/p' "$pins")
    checksum=$(sed -n 's/^pub const ARCHIVE_SHA256: &str = "\([^"]*\)";.*/\1/p' "$pins")
    archive=/cache/sources/ghostty-$commit.tar.gz
    if [[ ! -f $archive ]]; then
        curl --fail --location --retry 3 --connect-timeout 30 --max-time 600 \
            "https://codeload.github.com/ghostty-org/ghostty/tar.gz/$commit" -o "$archive.part"
        mv -- "$archive.part" "$archive"
    fi
    printf '%s  %s\n' "$checksum" "$archive" | sha256sum --check -
    cargo fetch --locked --target x86_64-unknown-linux-gnu --manifest-path crates/c/Cargo.toml
    temporary=$(mktemp -d "$ZIG_GLOBAL_CACHE_DIR/tmp/prepare.XXXXXXXX")
    trap 'rm -rf -- "$temporary"' EXIT
    mkdir "$temporary/ghostty" "$temporary/typescript" "$temporary/expanded"
    tar -xzf "$archive" --strip-components=1 -C "$temporary/ghostty"
    # Fetch mode resolves packages only. It does not compile Ghostty.
    (cd "$temporary/ghostty" && zig build --fetch=all)
    # Zig 0.17 caches normalized archives; --system needs their expanded source trees.
    for package in "$ZIG_GLOBAL_CACHE_DIR"/p/*.tar.gz; do
        [[ -f $package ]] || continue
        name=${package##*/}
        name=${name%.tar.gz}
        if [[ ! -d $ZIG_GLOBAL_CACHE_DIR/p/$name ]]; then
            tar -xzf "$package" -C "$temporary/expanded"
            mv -- "$temporary/expanded/$name" "$ZIG_GLOBAL_CACHE_DIR/p/$name"
        fi
    done
    cp crates/bindings/typescript/package.json "$temporary/typescript/"
    npm install --prefix "$temporary/typescript" --ignore-scripts --no-audit --no-fund --prefer-offline
    native_download_inputs /runner.sh > /cache/prepared-inputs.part
    mv -- /cache/prepared-inputs.part /cache/prepared-inputs
    exit 0
fi

if [[ ${1:-} == --run ]]; then
    (($# == 1)) || exit 2
    pins=crates/native/libghostty-vt-sys/native/inputs.rs
    commit=$(sed -n 's/^pub const GHOSTTY_COMMIT: &str = "\([^"]*\)";.*/\1/p' "$pins")
    export GHOSTTY_SOURCE_ARCHIVE=/cache/sources/ghostty-$commit.tar.gz
    export GHOSTTY_ZIG_SYSTEM_DIR=$ZIG_GLOBAL_CACHE_DIR/p
    export CARGO_NET_OFFLINE=true npm_config_offline=true
    export SOURCE_DATE_EPOCH=$(git show -s --format=%ct HEAD)
    exec bash scripts/local-native.sh --container /release
fi

[[ $# != 1 || ( $1 != --help && $1 != -h ) ]] || { usage; exit 0; }
(($# == 1)) || { usage >&2; exit 2; }
prepare=false
if [[ $1 == --prepare ]]; then
    prepare=true
elif [[ $1 != /* || ! -d $1/native || ! -d $1/private ]]; then
    usage >&2
    exit 2
else
    release=$(realpath -- "$1")
    # Check the program before any long step. The container checks the same digest again.
    selection=$(python3 -B -c '
import sys
sys.path.insert(0, sys.argv[1])
from gihon import trusted_program
print(*trusted_program(), sep="\t")
' "$(dirname -- "${BASH_SOURCE[0]}")")
    IFS=$'\t' read -r gihon gihon_sha256 <<< "$selection"
fi
[[ $(uname -s):$(uname -m) == Linux:x86_64 ]] || { echo 'Native releases require Linux x86_64.' >&2; exit 2; }
command -v docker >/dev/null || { echo 'Install Docker before preparing native release tools.' >&2; exit 2; }
root=$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
dockerfile=$root/scripts/local-native.Dockerfile
# Content identity keeps old caches reusable and separates every tool-image revision.
version=$(cat "$dockerfile" "$root/scripts/local-native-container.sh" "$root/scripts/local_native_source.py" | sha256sum)
version=${version%% *}
image=terminal-engine-local-native:$version
cache_root=${TE_LOCAL_NATIVE_CACHE_ROOT:-${XDG_CACHE_HOME:-$HOME/.cache}/terminal-engine/local-native}
[[ ! -L $cache_root/$version ]] || { echo 'Native tool cache must not be a symlink.' >&2; exit 2; }
mkdir -p -- "$cache_root/$version"
cache=$(realpath -- "$cache_root/$version")
[[ ! -L $cache/.lock && ( ! -e $cache/.lock || -f $cache/.lock ) ]] || { echo 'Native cache lock must be a regular file.' >&2; exit 2; }
exec 9>>"$cache/.lock"
flock 9
cpus=${TE_LOCAL_NATIVE_CPUS:-${TE_LOCAL_JOBS:-2}}
memory=${TE_LOCAL_NATIVE_MEMORY:-16g}
[[ $cpus =~ ^[1-9][0-9]*$ ]] || { echo 'TE_LOCAL_NATIVE_CPUS must be a positive integer.' >&2; exit 2; }
[[ $memory =~ ^[1-9][0-9]*[mMgG]$ ]] || { echo 'TE_LOCAL_NATIVE_MEMORY must use an integer m or g suffix.' >&2; exit 2; }

snapshot=$(mktemp -d)
client=''
# The Docker daemon owns the container, so ending this process group does not stop it.
remove_container() {
    if [[ -s $snapshot/container ]]; then docker rm --force "$(<"$snapshot/container")" >/dev/null 2>&1 || true; fi
}
cleanup() {
    trap '' HUP INT TERM
    if [[ -n $client ]]; then
        remove_container
        kill "$client" 2>/dev/null || true
        wait "$client" || true
        # The client can write the container ID while it stops.
        remove_container
    fi
    rm -rf -- "$snapshot"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
# Bash runs a trap during `wait`, but not while a foreground command runs.
run_container() {
    local status=0
    rm -f -- "$snapshot/container"
    "${runner[@]}" --cidfile "$snapshot/container" "$@" &
    client=$!
    wait "$client" || status=$?
    client=''
    return "$status"
}
mkdir "$snapshot/context" "$snapshot/work"
if ! docker image inspect "$image" >/dev/null 2>&1; then
    # An empty build context prevents source, private records and credentials entering image layers.
    docker build --platform linux/amd64 --file "$dockerfile" --tag "$image" "$snapshot/context"
fi
# Fetch a shallow object graph, not the user's Git configuration, hooks or worktree.
# Disabling templates also excludes any host-provided init hooks.
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
head=$(git -C "$root" rev-parse HEAD)
git -c init.templateDir= init --quiet "$snapshot/work"
git -C "$snapshot/work" -c protocol.file.allow=always fetch --quiet --no-tags --depth=1 "$root" "$head"
git -C "$snapshot/work" checkout --quiet --detach FETCH_HEAD
rm -- "$snapshot/work/.git/FETCH_HEAD"

# Keep unchanged bytes and modes in place so Cargo does not rebuild a fresh
# checkout on every run. The cache lock covers synchronization and all builds.
# Only this owned source directory is synchronized; private inputs never enter it.
[[ ! -L $cache/work ]] || { echo 'Native source cache must not be a symlink.' >&2; exit 2; }
python3 -B "$root/scripts/local_native_source.py" "$snapshot/work" "$cache/work"
prepared_inputs=$(cd "$snapshot/work" && native_download_inputs "$root/scripts/local-native-container.sh")

# Seed source-only inputs when available. Never import host-linked build products or credentials.
mkdir -p "$cache/sources" "$cache/zig/p"
pins=$snapshot/work/crates/native/libghostty-vt-sys/native/inputs.rs
commit=$(sed -n 's/^pub const GHOSTTY_COMMIT: &str = "\([^"]*\)";.*/\1/p' "$pins")
checksum=$(sed -n 's/^pub const ARCHIVE_SHA256: &str = "\([^"]*\)";.*/\1/p' "$pins")
if [[ ! -f $cache/sources/ghostty-$commit.tar.gz && -f $root/target/sources/ghostty.tar.gz ]]; then
    actual=$(sha256sum "$root/target/sources/ghostty.tar.gz")
    if [[ ${actual%% *} == "$checksum" ]]; then
        cp --reflink=auto -- "$root/target/sources/ghostty.tar.gz" "$cache/sources/ghostty-$commit.tar.gz"
    fi
fi
if [[ ! -f $cache/seeded-zig-sources && -d $root/target/sources/deps ]]; then
    cp -a --reflink=auto -- "$root/target/sources/deps/." "$cache/zig/p/"
    touch "$cache/seeded-zig-sources"
fi
runner=(docker run --rm --init --platform linux/amd64 --read-only --cap-drop ALL
    --security-opt no-new-privileges --user "$(id -u):$(id -g)" --pids-limit 1024
    --cpus "$cpus" --memory "$memory" --memory-swap "$memory"
    --tmpfs /tmp:rw,exec,nosuid,nodev,size=4g,mode=1777
    --mount "type=bind,src=$cache/work,dst=/work"
    --mount "type=bind,src=$cache,dst=/cache"
    --mount "type=bind,src=$root/scripts/local-native-container.sh,dst=/runner.sh,readonly"
    --env "CARGO_BUILD_JOBS=$cpus" --env "TE_LOCAL_JOBS=$cpus" --workdir /work)
if [[ -n ${TE_RELEASE_RUN:-} ]]; then runner+=(--label "terminal-engine.release-run=$TE_RELEASE_RUN"); fi
if [[ ! -f $cache/prepared-inputs || $(<"$cache/prepared-inputs") != "$prepared_inputs" ]]; then
    # This networked phase sees no private baselines, output directories or host credentials.
    run_container --network bridge "$image" bash /runner.sh --warm
fi
printf 'Native tool image: %s\nNative cache: %s\n' "$image" "$cache" >&2
if [[ $prepare == true ]]; then exit 0; fi
run_container --network none \
    --mount "type=bind,src=$gihon,dst=/opt/gihon/gihon,readonly" \
    --env TE_GIHON=/opt/gihon/gihon --env "TE_GIHON_SHA256=$gihon_sha256" \
    --mount "type=bind,src=$release/private,dst=/release/private" \
    --mount "type=bind,src=$release/native,dst=/release/native" \
    "$image" bash /runner.sh --run
