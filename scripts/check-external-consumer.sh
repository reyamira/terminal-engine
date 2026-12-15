#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
source=$root
features=automation,render-cpu,render-gpu,vulkan-interop
usage() {
  printf '%s\n' 'Usage: scripts/check-external-consumer.sh [--source DIRECTORY] [--features LIST]' \
    'Builds an independent locked consumer without workspace patches.' \
    'Uses cached Cargo dependencies and native inputs only.' \
    'Use --features "" for the pure Rust build.'
}
while (($#)); do
  case "$1" in
    --source|--features)
      (($# >= 2)) || { usage >&2; exit 2; }
      if [[ $1 == --source ]]; then source=$2; else features=$2; fi
      shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
  esac
done
source=$(cd -- "$source" && pwd)
case ",$features," in
  *,session,*|*,pty,*|*,shared-io,*|*,png,*|*,accessibility,*|*,render-cpu,*|*,render-gpu,*|*,automation,*|*,recording,*|*,recognition,*|*,persistence,*|*,native-offscreen,*)
    [[ -n ${GHOSTTY_SOURCE_ARCHIVE:-}${GHOSTTY_SOURCE_DIR:-} && -d ${GHOSTTY_ZIG_SYSTEM_DIR:-} ]] || {
      printf 'Native features require GHOSTTY_SOURCE_ARCHIVE or GHOSTTY_SOURCE_DIR, plus GHOSTTY_ZIG_SYSTEM_DIR.\n' >&2
      exit 2
    } ;;
esac
if [[ -n ${GHOSTTY_SOURCE_ARCHIVE:-} ]]; then
  GHOSTTY_SOURCE_ARCHIVE=$(realpath -- "$GHOSTTY_SOURCE_ARCHIVE")
  export GHOSTTY_SOURCE_ARCHIVE
fi
for variable in GHOSTTY_SOURCE_DIR GHOSTTY_ZIG_SYSTEM_DIR; do
  if [[ -n ${!variable:-} ]]; then
    printf -v "$variable" '%s' "$(cd -- "${!variable}" && pwd)"
    export "${variable?}"
  fi
done
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$root/target/external-consumer"}
mkdir -p "$CARGO_TARGET_DIR"
CARGO_TARGET_DIR=$(cd -- "$CARGO_TARGET_DIR" && pwd)
export CARGO_TARGET_DIR
consumer=$(mktemp -d)
trap 'rm -rf -- "$consumer"' EXIT
mkdir "$consumer/src"
# TOML accepts literal paths. Reject its delimiter instead of changing path meaning.
[[ $source != *"'"* && $source != *$'\n'* ]] || { printf 'Unsupported source path.\n' >&2; exit 2; }
cat > "$consumer/Cargo.toml" <<EOF
[package]
name = "terminal-engine-external-check"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

[dependencies]
terminal-engine = { path = '$source', default-features = false }

[features]
EOF
for feature in session pty shared-io png schema accessibility render-cpu render-gpu automation recording recognition persistence native-offscreen vulkan-interop; do
  printf '%s = ["terminal-engine/%s"]\n' "$feature" "$feature" >> "$consumer/Cargo.toml"
done
cat > "$consumer/src/main.rs" <<'EOF'
fn main() {
    let _ = terminal_engine::Intelligence::default();
    #[cfg(any(feature = "session", feature = "pty", feature = "shared-io", feature = "png", feature = "accessibility", feature = "render-cpu", feature = "render-gpu", feature = "automation", feature = "recording", feature = "recognition", feature = "persistence", feature = "native-offscreen"))]
    let _ = terminal_engine::Session::replay(terminal_engine::SessionOptions::default());
    #[cfg(feature = "render-cpu")]
    let _ = terminal_engine::headless::Renderer::new(Default::default());
    #[cfg(feature = "render-gpu")]
    let _ = std::mem::size_of::<terminal_engine::wgpu_renderer::GpuRenderer>();
    #[cfg(all(feature = "vulkan-interop", target_os = "linux"))]
    let _ = std::mem::size_of::<terminal_engine::dmabuf::wgpu::Texture>();
}
EOF
# Reuse dependency versions, then add only this consumer's lock entry.
cp "$source/Cargo.lock" "$consumer/Cargo.lock"
cargo metadata --manifest-path "$consumer/Cargo.toml" --offline --format-version 1 > /dev/null
args=(--manifest-path "$consumer/Cargo.toml" --release --locked --offline)
[[ -z $features ]] || args+=(--features "$features")
cargo build "${args[@]}"
printf 'External consumer built: %s\n' "${features:-pure Rust}"
