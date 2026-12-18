#!/usr/bin/env bash
# Build and run every seed corpus for a bounded public-API property smoke.
# Usage: bash fuzz/smoke.sh [RUNS] (default: 64; maximum: 4096)
# Coverage-guided runs remain on demand:
# cargo +nightly fuzz run --release --fuzz-dir fuzz terminal_ingest -- -max_len=16384 -timeout=2 -rss_limit_mb=1024 -max_total_time=30
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd -- "$here/.." && pwd)
runs=${1:-64}
if [[ ! "$runs" =~ ^[0-9]+$ ]] || (( runs < 1 || runs > 4096 )); then
  echo 'RUNS must be from 1 through 4096' >&2
  exit 2
fi
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$repo/target/graphics}
export GHOSTTY_SOURCE_ARCHIVE=${GHOSTTY_SOURCE_ARCHIVE:-$repo/target/sources/ghostty.tar.gz}
export GHOSTTY_ZIG_SYSTEM_DIR=${GHOSTTY_ZIG_SYSTEM_DIR:-$repo/target/sources/deps}
# Coverage instrumentation makes this locked Cargo build useful for short smoke
# runs too. Use cargo-fuzz for sanitizer selection and longer campaigns.
export RUSTFLAGS="${RUSTFLAGS:-} -Cpasses=sancov-module -Cllvm-args=-sanitizer-coverage-level=4 -Cllvm-args=-sanitizer-coverage-inline-8bit-counters -Cllvm-args=-sanitizer-coverage-pc-table -Cllvm-args=-sanitizer-coverage-trace-compares --cfg fuzzing"
target_triple=$(rustc +nightly -vV | sed -n 's/^host: //p')
# An explicit target keeps coverage flags away from host build scripts.
cargo +nightly build --locked --release --target "$target_triple" --manifest-path "$here/Cargo.toml" --bins -j "${FUZZ_BUILD_JOBS:-4}"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
for target in terminal_ingest remote_protocol recording_document persistence wasm_replay; do
  mkdir -p "$work/$target" "$here/artifacts/$target"
  # Writable mutations stay temporary; source seeds remain reproducible.
  "$CARGO_TARGET_DIR/$target_triple/release/$target" "$work/$target" "$here/corpus/$target" \
    -runs="$runs" -seed=1 -max_total_time=5 -max_len=16384 -timeout=2 \
    -rss_limit_mb=1024 -dict="$here/terminal.dict" -artifact_prefix="$here/artifacts/$target/"
done
