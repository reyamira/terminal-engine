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
  --backend NAME    metal (physical Apple Silicon) or dx12 (Windows hardware only).
  --offline        Require cached Cargo, source archive and Zig system packages.
Native check builds use Debug to avoid release optimization; build/hardware use ReleaseFast.
Override this with LIBGHOSTTY_VT_SYS_OPTIMIZE.

Uses CARGO_TARGET_DIR (default: target/gpu-portability) for build/native caches.
Uses GHOSTTY_SOURCE_ARCHIVE, GHOSTTY_SOURCE_DIR and GHOSTTY_ZIG_SYSTEM_DIR overrides.
Cross checks do not link executables, run them, or prove GPU hardware support.
These consumers cover replay/host transports and rendering, not owned PTYs.
The Linux-only native-offscreen and vulkan-interop features are not portable checks.
Metal acceptance requires native arm64 macOS, a physical Mac model, no detected VMM,
and Xcode command-line tools with Swift and a macOS SDK. It selects the native Apple
Metal device explicitly. VM indicators must be readable; missing evidence fails closed.
Host checks are not hardware attestation. Confirm bare-metal rental independently.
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
metal_adapter=
case "$mode:$backend:$host" in
  hardware:metal:aarch64-apple-darwin) ;;
  hardware:dx12:*-pc-windows-*) ;;
  hardware:*) fail 'hardware requires --backend metal on native Apple Silicon macOS or --backend dx12 on Windows' ;;
esac
if [[ $mode == hardware && $backend == metal ]]; then
  [[ $(uname -s) == Darwin && $(uname -m) == arm64 ]] || fail 'Metal acceptance requires native arm64 macOS, not Rosetta'
  [[ $(sysctl -n hw.optional.arm64) == 1 ]] || fail 'Apple Silicon capability is missing'
  vmm=$(sysctl -n kern.hv_vmm_present) || fail 'cannot read the VMM indicator; physical hardware is unverified'
  [[ $vmm == 0 ]] || fail 'virtual machines cannot pass physical Metal acceptance'
  model=$(sysctl -n hw.model) || fail 'cannot read the Mac hardware model'
  [[ $model =~ ^(Mac|MacBookAir|MacBookPro|Macmini|iMac|MacPro)[0-9]+,[0-9]+$ ]] || fail "not a recognized physical Mac model: $model"
  printf 'Physical-host preflight: architecture=arm64 model=%s vmm_present=%s\n' "$model" "$vmm"
  sw_vers
  sysctl machdep.cpu.brand_string hw.ncpu hw.memsize
  printf 'Developer directory: %s\n' "$(xcode-select -p)"
  xcrun --sdk macosx --show-sdk-version
  xcrun swift --version
  # Query Metal itself, not system_profiler text or a runner label. Do not record
  # system serial numbers, hardware UUIDs or full system_profiler output.
  metal_adapter=$(xcrun --sdk macosx swift - <<'SWIFT'
import Foundation
import Metal
import Darwin

func reject(_ reason: String) -> Never {
    FileHandle.standardError.write(Data("error: \(reason)\n".utf8))
    exit(1)
}

let devices = MTLCopyAllDevices()
guard devices.count == 1, let device = devices.first else {
    reject("expected one native Apple Silicon Metal device; found \(devices.count)")
}
guard device.name.range(of: "^Apple M[0-9]+( (Pro|Max|Ultra))?$", options: .regularExpression) != nil,
      device.hasUnifiedMemory, !device.isRemovable, device.registryID != 0,
      device.supportsFamily(.mac2) else {
    reject("Metal device is not a built-in Apple Silicon hardware GPU: \(device.name)")
}
let evidence: [String: Any] = [
    "native_metal_device": device.name,
    "registry_id": String(device.registryID),
    "unified_memory": device.hasUnifiedMemory,
    "removable": device.isRemovable,
    "low_power": device.isLowPower,
    "metal_mac2": device.supportsFamily(.mac2),
    "max_buffer_length": device.maxBufferLength,
    "recommended_max_working_set_size": device.recommendedMaxWorkingSetSize
]
let data = try JSONSerialization.data(withJSONObject: evidence, options: [.sortedKeys])
FileHandle.standardError.write(data)
FileHandle.standardError.write(Data("\n".utf8))
print(device.name)
SWIFT
  ) || fail 'native Apple Silicon Metal preflight failed'
fi

inputs=crates/native/libghostty-vt-sys/native/inputs.rs
zig_version=$(sed -n 's/^pub const ZIG_VERSION: &str = "\([^"]*\)";.*/\1/p' "$inputs")
[[ -n $zig_version ]] || fail 'cannot read the pinned Zig version'
zig=${ZIG:-zig}
[[ $("$zig" version) == "$zig_version" ]] || fail "portable VT builds require Zig $zig_version"
# Share the immutable archive between feature sets. The build script verifies its checksum.
if [[ -z ${GHOSTTY_SOURCE_DIR:-} && -z ${GHOSTTY_SOURCE_ARCHIVE:-} ]]; then
  commit=$(sed -n 's/^pub const GHOSTTY_COMMIT: &str = "\([^"]*\)";.*/\1/p' "$inputs")
  [[ -n $commit ]] || fail 'cannot read the pinned Ghostty revision'
  mkdir -p "$cache"
  export GHOSTTY_SOURCE_ARCHIVE=$cache/ghostty-$commit.tar.gz
  if [[ ! -f $GHOSTTY_SOURCE_ARCHIVE ]]; then
    [[ $offline == false ]] || fail "source archive is not cached: $GHOSTTY_SOURCE_ARCHIVE"
    download=$(mktemp "$cache/ghostty-download.XXXXXX")
    trap 'rm -f -- "$download"' EXIT
    curl --fail --location --retry 2 --connect-timeout 30 --max-time 300 \
      "https://codeload.github.com/ghostty-org/ghostty/tar.gz/$commit" --output "$download"
    mv "$download" "$GHOSTTY_SOURCE_ARCHIVE"
    trap - EXIT
  fi
fi
args=(--release --locked --no-default-features --example gpu_portability)
if [[ $offline == true ]]; then
  [[ -n ${GHOSTTY_ZIG_SYSTEM_DIR:-} && -d $GHOSTTY_ZIG_SYSTEM_DIR ]] || fail '--offline requires GHOSTTY_ZIG_SYSTEM_DIR with cached Zig packages'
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
  printf 'Hardware acceptance toolchain:\n'
  rustc -vV
  cargo --version
  "$zig" version
  printf 'Running real %s hardware checks on this host.\n' "$backend"
  smoke_args=(--backend "$backend")
  [[ -z $metal_adapter ]] || smoke_args+=(--adapter "$metal_adapter")
  "${cargo_command[@]}" run "${args[@]}" --features render-cpu,render-gpu -- "${smoke_args[@]}"
  printf 'Hardware acceptance passed: backend=%s. See the adapter and rendering pass JSON above.\n' "$backend"
else
  printf 'Compilation passed. No GPU hardware check ran.\n'
fi
