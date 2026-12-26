#!/usr/bin/env bash
# Build and run every seed corpus for a bounded public-API property smoke.
# Usage: bash fuzz/smoke.sh [RUNS] (default: 64; maximum: 4096)
# ASan campaign on a supported host:
# FUZZ_SANITIZER=address FUZZ_SECONDS=30 bash fuzz/smoke.sh 4096
# Rust is instrumented; native Zig code is not ASan-instrumented.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd -- "$here/.." && pwd)
runs=${1:-64}
if [[ ! "$runs" =~ ^[0-9]+$ ]] || (( runs < 1 || runs > 4096 )); then
  echo 'RUNS must be from 1 through 4096' >&2
  exit 2
fi
export GHOSTTY_SOURCE_ARCHIVE=${GHOSTTY_SOURCE_ARCHIVE:-$repo/target/sources/ghostty.tar.gz}
export GHOSTTY_ZIG_SYSTEM_DIR=${GHOSTTY_ZIG_SYSTEM_DIR:-$repo/target/sources/deps}
seconds=${FUZZ_SECONDS:-5}
if [[ ! "$seconds" =~ ^[0-9]+$ ]] || (( seconds < 1 || seconds > 30 )); then
  echo 'FUZZ_SECONDS must be from 1 through 30' >&2
  exit 2
fi
sanitizer_flags=()
case "${FUZZ_SANITIZER:-none}" in
  none) ;;
  address) sanitizer_flags=(-Zsanitizer=address -Cforce-frame-pointers=yes) ;;
  *) echo 'FUZZ_SANITIZER must be none or address' >&2; exit 2 ;;
esac
# Coverage remains portable; AddressSanitizer is opt-in on supported targets.
export RUSTFLAGS="${RUSTFLAGS:-} ${sanitizer_flags[*]} -Cpasses=sancov-module -Cllvm-args=-sanitizer-coverage-level=4 -Cllvm-args=-sanitizer-coverage-inline-8bit-counters -Cllvm-args=-sanitizer-coverage-pc-table -Cllvm-args=-sanitizer-coverage-trace-compares --cfg fuzzing"
target_triple=$(rustc +nightly -vV | sed -n 's/^host: //p')

run_smoke() {
  # An explicit target keeps coverage flags away from host build scripts.
  cargo +nightly build --locked --release --target "$target_triple" --manifest-path "$here/Cargo.toml" --bins -j "${FUZZ_BUILD_JOBS:-4}"
  local output="$repo/target/fuzz-smoke/artifacts" target corpus
  for target in terminal_ingest remote_protocol recording_document persistence wasm_replay; do
    corpus=$TE_VERIFY_WORK/corpus/$target
    mkdir -p "$corpus" "$output/$target"
    # Writable mutations stay temporary; source seeds remain reproducible.
    "$CARGO_TARGET_DIR/$target_triple/release/$target" "$corpus" "$here/corpus/$target" \
      -runs="$runs" -seed=1 -max_total_time="$seconds" -max_len=16384 -timeout=2 \
      -rss_limit_mb=1024 -dict="$here/terminal.dict" -artifact_prefix="$output/$target/"
  done
}

source "$repo/scripts/verification-workspace.sh"
te_verify_run "$repo" fuzz-smoke run_smoke
