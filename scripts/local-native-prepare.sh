#!/usr/bin/env bash
# Fill the download caches of the native tool container. Compile nothing.
# Run it from the source tree. --inputs prints the identity of this step and its dependency inputs.
set -euo pipefail

# Follow dependency inputs and this script, not unrelated source commits or launcher changes.
download_inputs() {
    {
        git ls-files -z -- Cargo.lock Cargo.toml '**/Cargo.lock' '**/Cargo.toml' \
            '.cargo/config*' '**/.cargo/config*' \
            crates/native/libghostty-vt-sys/native/inputs.rs \
            'crates/bindings/typescript/package*.json' | xargs -0 sha256sum
        sha256sum "${BASH_SOURCE[0]}" | cut -d ' ' -f1
    } | sha256sum | cut -d ' ' -f1
}

if [[ $# == 1 && $1 == --inputs ]]; then
    download_inputs
    exit 0
fi
(($# == 0)) || { echo 'Usage: bash scripts/local-native-prepare.sh [--inputs]' >&2; exit 2; }

mkdir -p "$HOME" "$CARGO_HOME" "$CARGO_TARGET_DIR" "$ZIG_GLOBAL_CACHE_DIR/p" \
    "$npm_config_cache" "$DOTNET_CLI_HOME" "$NUGET_PACKAGES" "$GOCACHE" /cache/sources "$ZIG_GLOBAL_CACHE_DIR/tmp"
pins=crates/native/libghostty-vt-sys/native/inputs.rs
commit=$(sed -n 's/^pub const GHOSTTY_COMMIT: &str = "\([^"]*\)";.*/\1/p' "$pins")
checksum=$(sed -n 's/^pub const ARCHIVE_SHA256: &str = "\([^"]*\)";.*/\1/p' "$pins")
archive=/cache/sources/ghostty-$commit.tar.gz
if [[ ! -f $archive ]]; then
    curl --fail --location --retry 3 --connect-timeout 15 --speed-limit 10240 --speed-time 30 --max-time 600 \
        "https://codeload.github.com/ghostty-org/ghostty/tar.gz/$commit" -o "$archive.part"
    printf '%s  %s\n' "$checksum" "$archive.part" | sha256sum --check -
    mv -- "$archive.part" "$archive"
fi
printf '%s  %s\n' "$checksum" "$archive" | sha256sum --check -
cargo fetch --locked --target x86_64-unknown-linux-gnu --manifest-path crates/c/Cargo.toml
temporary=$(mktemp -d "$ZIG_GLOBAL_CACHE_DIR/tmp/prepare.XXXXXXXX")
trap 'rm -rf -- "$temporary"' EXIT
mkdir "$temporary/ghostty" "$temporary/typescript" "$temporary/expanded"
tar -xzf "$archive" --strip-components=1 -C "$temporary/ghostty"
# Fetch mode resolves packages only. It does not compile Ghostty.
# Zig has no time limit for a stalled download. Another attempt continues with the packages that it already saved.
for attempt in 1 2 3; do
    if (cd "$temporary/ghostty" && timeout 200 zig build --fetch=all); then break; fi
    ((attempt < 3)) || { echo 'Cannot download the Zig packages of Ghostty.' >&2; exit 1; }
done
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
npm install --prefix "$temporary/typescript" --ignore-scripts --no-audit --no-fund --prefer-offline \
    --fetch-timeout=60000 --fetch-retries=2
download_inputs > /cache/prepared-inputs.part
mv -- /cache/prepared-inputs.part /cache/prepared-inputs
