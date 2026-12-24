#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage: scripts/check-gpu-portability.sh <prepare|check|build|hardware> [options]

  prepare --target TRIPLE  Install Rust and target std in the project cache only.
  check [--target TRIPLE]  Compile Rust and native VT dependencies without linking.
  build                   Compile and link the portable examples for this host.
  hardware --backend NAME Build and run the real Metal or DX12 hardware smoke.

Options:
  --target TRIPLE   Windows GNU/MSVC or macOS x86_64/aarch64 (check/prepare only).
  --backend NAME    metal or dx12 (hardware only; must match the host OS).
  --offline        Require cached Cargo, source archive and Zig system packages.
Native check builds use Debug to avoid release optimization; build/hardware use ReleaseFast.
Override this with LIBGHOSTTY_VT_SYS_OPTIMIZE.

Uses CARGO_TARGET_DIR (default: target/gpu-portability) for build/native caches.
Uses GHOSTTY_SOURCE_ARCHIVE, GHOSTTY_SOURCE_DIR and GHOSTTY_ZIG_SYSTEM_DIR overrides.
Cross checks do not link executables, run them, or prove GPU hardware support.
These consumers cover replay/host transports and rendering, not owned PTYs.
The Linux-only native-offscreen and vulkan-interop features are not portable checks.
USAGE
}

fail() { printf 'error: %s\n' "$*" >&2; exit 1; }
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
mode=${1:-}
case "$mode" in
  -h|--help|'') usage; exit 0 ;;
  prepare|check|build|hardware) shift ;;
  *) usage >&2; fail "unknown mode: $mode" ;;
esac
target=
backend=
offline=false
while (($#)); do
  case "$1" in
    --target|--backend)
      (($# >= 2)) || fail "missing value for $1"
      if [[ $1 == --target ]]; then target=$2; else backend=$2; fi
      shift 2 ;;
    --offline) offline=true; shift ;;
    -h|--help) usage; exit 0 ;;
    *) fail "unknown option: $1" ;;
  esac
done
[[ -z $target || $mode == check || $mode == prepare ]] || fail '--target is only valid for check or prepare'
[[ -z $backend || $mode == hardware ]] || fail '--backend is only valid for hardware'
[[ $mode != prepare || -n $target ]] || fail 'prepare requires --target'
case "$target" in
  ''|x86_64-pc-windows-gnu|x86_64-pc-windows-msvc|aarch64-pc-windows-msvc|x86_64-apple-darwin|aarch64-apple-darwin) ;;
  *) fail "unsupported portable target: $target" ;;
esac
# Git Bash puts its own link.exe first on startup. Restore initialized MSVC tools.
if [[ ${OS:-} == Windows_NT && -n ${VCToolsInstallDir:-} ]]; then
  msvc_bin=$(python3 -B scripts/gpu-producer.py msvc-bin)
  msvc_bin=$(cygpath -u "$msvc_bin")
  export PATH="$msvc_bin:$PATH"
fi

export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$root/target/gpu-portability"}
mkdir -p "$CARGO_TARGET_DIR"
CARGO_TARGET_DIR=$(cd "$CARGO_TARGET_DIR" && pwd)
export CARGO_TARGET_DIR
cache=$CARGO_TARGET_DIR/portability
# Pin the private toolchain to the active compiler, not a moving stable channel.
release=$(rustc -vV | sed -n 's/^release: //p')
local_rustup=$cache/rustup
if [[ $mode == prepare ]]; then
  [[ $offline == false ]] || fail 'prepare needs network access'
  RUSTUP_HOME="$local_rustup" rustup toolchain install "$release" --profile minimal --target "$target" --no-self-update
  printf 'Prepared %s with Rust %s under %s. No global toolchain changed.\n' "$target" "$release" "$local_rustup"
  exit 0
fi

cargo_command=(cargo)
host=$(rustc -vV | sed -n 's/^host: //p')
if [[ -n $target && ! -d $(rustc --print target-libdir --target "$target") ]]; then
  if [[ -d $local_rustup/toolchains/$release-$host/lib/rustlib/$target/lib ]]; then
    export RUSTUP_HOME=$local_rustup RUSTUP_TOOLCHAIN=$release
    # Select explicit binaries too, so this also works without rustup proxies.
    RUSTC=$(rustup which --toolchain "$release" rustc)
    export RUSTC
    cargo_command=(rustup run "$release" cargo)
  else
    fail "target std is missing; run: scripts/check-gpu-portability.sh prepare --target $target"
  fi
fi
case "$mode:$backend:$host" in
  hardware:metal:*-apple-darwin|hardware:dx12:*-pc-windows-*) ;;
  hardware:*) fail 'hardware requires --backend metal on macOS or --backend dx12 on Windows' ;;
esac

if [[ -z ${TE_CI_VT:-} ]]; then
  inputs=crates/native/libghostty-vt-sys/native/inputs.rs
  zig_version=$(sed -n 's/^pub const ZIG_VERSION: &str = "\([^"]*\)";.*/\1/p' "$inputs")
  [[ -n $zig_version ]] || fail 'cannot read the pinned Zig version'
  zig=${ZIG:-zig}
  [[ $("$zig" version) == "$zig_version" ]] || fail "portable VT builds require Zig $zig_version"
  if [[ $offline == true ]]; then
    [[ -n ${GHOSTTY_ZIG_SYSTEM_DIR:-} && -d $GHOSTTY_ZIG_SYSTEM_DIR ]] || fail '--offline requires GHOSTTY_ZIG_SYSTEM_DIR with cached Zig packages'
  fi
fi
# Share the immutable archive between feature sets. The build script verifies its checksum.
if [[ -z ${TE_CI_VT:-} && -z ${GHOSTTY_SOURCE_DIR:-} && -z ${GHOSTTY_SOURCE_ARCHIVE:-} ]]; then
  commit=$(sed -n 's/^pub const GHOSTTY_COMMIT: &str = "\([^"]*\)";.*/\1/p' "$inputs")
  [[ -n $commit ]] || fail 'cannot read the pinned Ghostty revision'
  mkdir -p "$cache"
  export GHOSTTY_SOURCE_ARCHIVE=$cache/ghostty-$commit.tar.gz
  if [[ ! -f $GHOSTTY_SOURCE_ARCHIVE ]]; then
    [[ $offline == false ]] || fail "source archive is not cached: $GHOSTTY_SOURCE_ARCHIVE"
    download=$(mktemp "$cache/ghostty-download.XXXXXX")
    trap 'rm -f -- "$download"' EXIT
    curl --fail --location --retry 2 --retry-max-time 120 --connect-timeout 15 \
      --speed-limit 10240 --speed-time 20 --max-time 300 \
      "https://codeload.github.com/ghostty-org/ghostty/tar.gz/$commit" --output "$download"
    # Keep only a verified archive. macOS has no sha256sum.
    if command -v sha256sum >/dev/null; then digest=(sha256sum); else digest=(shasum -a 256); fi
    actual=$("${digest[@]}" < "$download")
    [[ ${actual%% *} == "$(sed -n 's/^pub const ARCHIVE_SHA256: &str = "\([^"]*\)";.*/\1/p' "$inputs")" ]] ||
      fail 'the downloaded Ghostty source has a wrong checksum'
    mv "$download" "$GHOSTTY_SOURCE_ARCHIVE"
    trap - EXIT
  fi
fi
args=(--release --locked --no-default-features --example gpu_portability)
if [[ $offline == true ]]; then
  args+=(--offline)
fi
if [[ $mode == check ]]; then
  # Cross checks need code generation, not costly native release optimization.
  export LIBGHOSTTY_VT_SYS_OPTIMIZE=${LIBGHOSTTY_VT_SYS_OPTIMIZE:-Debug}
  [[ -z $target ]] || args+=(--target "$target")
  command=check
else
  command=build
fi
printf 'Compilation coverage: %s (%s). Hardware is not tested by compilation.\n' "${target:-$host}" "$command"
# Keep the GPU-only consumer separate from the CPU+GPU rebind consumer.
"${cargo_command[@]}" "$command" "${args[@]}" --features render-gpu
"${cargo_command[@]}" "$command" "${args[@]}" --features render-cpu,render-gpu
if [[ $mode == hardware ]]; then
  printf 'Running real %s hardware checks on this host.\n' "$backend"
  "${cargo_command[@]}" run "${args[@]}" --features render-cpu,render-gpu -- --backend "$backend"
else
  printf 'Compilation passed. No GPU hardware check ran.\n'
fi
