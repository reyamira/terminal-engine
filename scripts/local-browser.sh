#!/usr/bin/env bash
# Build verified browser release files locally. Never publish or change tool defaults.
set -euo pipefail
export LC_ALL=C
umask 022
root=$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
if (($# != 1)) || [[ $1 != /* ]]; then
    echo 'Usage: bash scripts/local-browser.sh ABS_OUTPUT_ROOT' >&2
    exit 2
fi
[[ $(uname -s):$(uname -m) == Linux:x86_64 ]] || { echo 'Browser release builds require Linux x86_64.' >&2; exit 2; }
output=$1/browser
commit=$(git rev-parse HEAD)
version=$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["package"]["version"])')
[[ -z $(git status --porcelain --untracked-files=all) ]] || { echo 'Browser release builds require a clean source checkout.' >&2; exit 1; }
if [[ -e $output || -L $output ]]; then
    exec python3 scripts/local_browser.py validate "$output" --commit "$commit" --version "$version"
fi
# Optional reuse of unchanged outputs with your own trusted private Gihon program. The release checks stay the same.
gihon=()
for option in '' _SHA256 _STORE _BASE _RESUME _RECOVER _CHECKPOINT_LOG; do
    variable=TE_BROWSER_GIHON$option
    [[ -n ${!variable:-} ]] || continue
    option=${option,,}
    gihon+=("--gihon${option//_/-}" "${!variable}")
done
pins=${TE_BROWSER_GIHON_BASE:+b}${TE_BROWSER_GIHON_RESUME:+s}${TE_BROWSER_GIHON_RECOVER:+r}
if ((${#gihon[@]})) && [[ -z ${TE_BROWSER_GIHON:-} || -z ${TE_BROWSER_GIHON_SHA256:-} || ${#pins} -gt 1 ]]; then
    echo 'The TE_BROWSER_GIHON_* options need TE_BROWSER_GIHON and _SHA256, and at most one of _BASE, _RESUME and _RECOVER.' >&2
    exit 2
fi
jobs=${TE_LOCAL_JOBS:-$(python3 -c 'import os; print(min(8, max(1, len(os.sched_getaffinity(0)) // 2)))')}
[[ $jobs =~ ^[1-9][0-9]*$ ]] || { echo 'TE_LOCAL_JOBS must be a positive integer.' >&2; exit 2; }
# Keep browser compilation independent of the concurrently running native container.
export CARGO_TARGET_DIR=$root/target/local-browser-rust1.96.0-glibc2.28
export ZIG_GLOBAL_CACHE_DIR=$root/target/local-browser-zig-cache
export CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=$jobs RUSTUP_TOOLCHAIN=1.96.0
export TERMINAL_ENGINE_GLIBC=2.28 SOURCE_DATE_EPOCH=0
unset DOCS_RS GHOSTTY_SOURCE_DIR CARGO_BUILD_TARGET TE_CI_VT TE_CI_VT_MANIFEST_SHA256
unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS LIBGHOSTTY_VT_SYS_CPU LIBGHOSTTY_VT_SYS_OPTIMIZE
for variable in ${!CARGO_PROFILE_@}; do unset "$variable"; done
cache=$root/target/local-browser-tools
downloads=$cache/downloads
mkdir -p "$downloads" "$CARGO_TARGET_DIR" "$ZIG_GLOBAL_CACHE_DIR"
# Serialize this lane's generated WASM files and its persistent target cache.
exec 9>"$root/target/local-browser-build.lock"
flock 9
# Recheck after taking the lock: another local invocation may have completed.
if [[ -e $output || -L $output ]]; then
    exec python3 scripts/local_browser.py validate "$output" --commit "$commit" --version "$version"
fi
if ! rustup run 1.96.0 rustc --version >/dev/null 2>&1; then
    rustup toolchain install 1.96.0 --profile minimal --no-self-update
fi
if ! rustup target list --toolchain 1.96.0 --installed | grep -qx wasm32-unknown-unknown; then
    rustup target add --toolchain 1.96.0 wasm32-unknown-unknown
fi
# Select actual tool binaries, not a host-default toolchain or shell alias.
rust_bin=$(dirname -- "$(rustup which --toolchain 1.96.0 rustc)")
export PATH=$rust_bin:$PATH
[[ $(rustc --version) == 'rustc 1.96.0 '* ]] || { echo 'Unexpected Rust release toolchain.' >&2; exit 1; }
fetch() {
    local url=$1 destination=$2 checksum=$3
    if [[ ! -f $destination ]]; then
        curl --fail --location --retry 2 --connect-timeout 30 --max-time 300 "$url" --output "$destination.download"
        mv -- "$destination.download" "$destination"
    fi
    printf '%s  %s\n' "$checksum" "$destination" | sha256sum --check - >&2
}
# Node's workflow contract is major 24; use a checksum-pinned fallback when absent.
if [[ $(node -p 'process.versions.node.split(".")[0]' 2>/dev/null || true) != 24 ]]; then
    node_name=node-v24.12.0-linux-x64
    fetch "https://nodejs.org/dist/v24.12.0/$node_name.tar.xz" "$downloads/$node_name.tar.xz" \
        bdebee276e58d0ef5448f3d5ac12c67daa963dd5e0a9bb621a53d1cefbc852fd
    if [[ ! -x $cache/$node_name/bin/node || ! -x $cache/$node_name/bin/npm ]]; then
        rm -rf -- "$cache/$node_name"
        tar -xJf "$downloads/$node_name.tar.xz" -C "$cache"
    fi
    export PATH=$cache/$node_name/bin:$PATH
fi
[[ $(node -p 'process.versions.node.split(".")[0]') == 24 ]] || { echo 'Expected Node 24.' >&2; exit 1; }
# npm must belong to the selected Node installation, not an unrelated PATH entry.
node_bin=$(dirname -- "$(command -v node)")
[[ -x $node_bin/npm ]] || { echo 'The selected Node installation must include npm.' >&2; exit 1; }
export PATH=$node_bin:$PATH
zig_version=$(sed -n 's/^pub const ZIG_VERSION: &str = "\([^"]*\)";.*/\1/p' crates/native/libghostty-vt-sys/native/inputs.rs)
[[ $zig_version == 0.17.1 ]] || { echo 'Update the local Zig checksum together with the native input pin.' >&2; exit 1; }
if [[ $("${ZIG:-zig}" version 2>/dev/null || true) != "$zig_version" ]]; then
    zig_name=zig-x86_64-linux-$zig_version
    fetch "https://ziglang.org/download/$zig_version/$zig_name.tar.xz" "$downloads/$zig_name.tar.xz" \
        3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a
    if [[ ! -x $cache/$zig_name/zig ]]; then
        rm -rf -- "$cache/$zig_name"
        tar -xJf "$downloads/$zig_name.tar.xz" -C "$cache"
    fi
    export ZIG=$cache/$zig_name/zig
else
    export ZIG=$(command -v "${ZIG:-zig}")
fi
[[ $("$ZIG" version) == "$zig_version" ]] || { echo 'Unexpected Zig release compiler.' >&2; exit 1; }
# cargo-zigbuild invokes Zig through PATH; the native build also reads ZIG.
export PATH=$node_bin:$rust_bin:$(dirname -- "$ZIG"):$PATH
source_commit=$(sed -n 's/^pub const GHOSTTY_COMMIT: &str = "\([^"]*\)";.*/\1/p' crates/native/libghostty-vt-sys/native/inputs.rs)
source_sha=$(sed -n 's/^pub const ARCHIVE_SHA256: &str = "\([^"]*\)";.*/\1/p' crates/native/libghostty-vt-sys/native/inputs.rs)
export GHOSTTY_SOURCE_ARCHIVE=${GHOSTTY_SOURCE_ARCHIVE:-$root/target/sources/ghostty.tar.gz}
if [[ ! -f $GHOSTTY_SOURCE_ARCHIVE ]]; then
    export GHOSTTY_SOURCE_ARCHIVE=$downloads/ghostty-$source_commit.tar.gz
fi
fetch "https://codeload.github.com/ghostty-org/ghostty/tar.gz/$source_commit" "$GHOSTTY_SOURCE_ARCHIVE" "$source_sha"
if [[ -z ${GHOSTTY_ZIG_SYSTEM_DIR:-} && -d $root/target/sources/deps ]]; then
    export GHOSTTY_ZIG_SYSTEM_DIR=$root/target/sources/deps
fi
# Keep compiler-tool builds separate from both product targets.
export PATH=$node_bin:$rust_bin:$cache/bin:$root/target/browser-tools/bin:$root/target/linux-tools/bin:$PATH
if [[ $(cargo-zigbuild --version 2>/dev/null || true) != 'cargo-zigbuild 0.25.0' ]]; then
    CARGO_TARGET_DIR=$root/target/local-browser-tool-build cargo install cargo-zigbuild \
        --version 0.25.0 --locked --root "$cache" --force
    export PATH=$cache/bin:$PATH
fi
bindgen=$root/target/wasm-bindgen-0.2.130
if [[ $("$bindgen/bin/wasm-bindgen" --version 2>/dev/null || true) != 'wasm-bindgen 0.2.130' ]]; then
    CARGO_TARGET_DIR=$root/target/local-browser-tool-build cargo install wasm-bindgen-cli \
        --bin wasm-bindgen --version 0.2.130 --locked --root "$bindgen" --force
fi
[[ $(cargo-zigbuild --version) == 'cargo-zigbuild 0.25.0' ]]
[[ $("$bindgen/bin/wasm-bindgen" --version) == 'wasm-bindgen 0.2.130' ]]
[[ $(node -p 'process.versions.node.split(".")[0]') == 24 ]]
[[ $(rustc --version) == 'rustc 1.96.0 '* ]]
mkdir -p -- "$1"
stage=$(mktemp -d "$1/.browser.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
python3 scripts/package-browser.py artifacts --release-version "$version" --output "$stage" "${gihon[@]}"
[[ $(git rev-parse HEAD) == "$commit" && -z $(git status --porcelain --untracked-files=all) ]] || {
    echo 'Source changed during the browser build; refusing the release export.' >&2
    exit 1
}
python3 scripts/local_browser.py validate "$stage" --commit "$commit" --version "$version"
mv -- "$stage" "$output"
trap - EXIT
printf 'Verified local browser release files: %s\n' "$output"
