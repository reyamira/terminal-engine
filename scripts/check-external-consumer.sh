#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
source=$root
features=automation,document,render-cpu,render-gpu,vulkan-interop
acceptance=none
gpu=none
usage() {
  printf '%s\n' 'Usage: scripts/check-external-consumer.sh [--source DIRECTORY] [--features LIST] [--acceptance gizmo|terma|remote|all] [--gpu none|auto|required]' \
    'Builds an independent locked consumer without workspace patches.' \
    'Uses cached Cargo dependencies and native inputs only.' \
    'Use --features "" for the pure Rust build.' \
    '--acceptance runs real PTY and host contracts from the selected source bundle.' \
    'Gizmo uses CPU by default. GPU auto permits CPU; required needs a hardware GPU.' \
    'No acceptance mode requires a GUI or display server.'
}
while (($#)); do
  case "$1" in
    --source|--features|--acceptance|--gpu)
      (($# >= 2)) || { usage >&2; exit 2; }
      case "$1" in
        --source) source=$2 ;;
        --features) features=$2 ;;
        --acceptance) acceptance=$2 ;;
        --gpu) gpu=$2 ;;
      esac
      shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
  esac
done
case "$acceptance" in none|gizmo|terma|remote|all) ;; *) usage >&2; exit 2 ;; esac
case "$gpu" in none|auto|required) ;; *) usage >&2; exit 2 ;; esac
source=$(cd -- "$source" && pwd)
native_features=$features
[[ $acceptance == none ]] || native_features+=,pty
case ",$native_features," in
  *,session,*|*,pty,*|*,shared-io,*|*,png,*|*,accessibility,*|*,winit,*|*,render-cpu,*|*,render-gpu,*|*,automation,*|*,recording,*|*,document,*|*,interchange,*|*,history-store,*|*,recognition,*|*,persistence,*|*,native-offscreen,*)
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
# TOML accepts literal paths. Reject its delimiter instead of changing path meaning.
[[ $source != *"'"* && $source != *$'\n'* ]] || { printf 'Unsupported source path.\n' >&2; exit 2; }
write_manifest() {
  local directory=$1 name=$2
  mkdir -p "$directory/src"
  cat > "$directory/Cargo.toml" <<EOF
[package]
name = "$name"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

[dependencies]
EOF
}
lock_consumer() {
  local directory=$1
  # Reuse dependency versions, then add only this consumer's lock entry.
  cp -- "$source/Cargo.lock" "$directory/Cargo.lock"
  cargo metadata --manifest-path "$directory/Cargo.toml" --offline --format-version 1 > /dev/null
}
fixtures=$source/scripts/fixtures/external-consumer
check=$consumer/check
write_manifest "$check" terminal-engine-external-check
printf "terminal-engine = { path = '%s', default-features = false }\n\n[features]\n" "$source" >> "$check/Cargo.toml"
for feature in session pty shared-io png schema accessibility winit render-cpu render-gpu automation recording document interchange history-store recognition persistence native-offscreen vulkan-interop; do
  printf '%s = ["terminal-engine/%s"]\n' "$feature" "$feature" >> "$check/Cargo.toml"
done
cp -- "$fixtures/check.rs" "$check/src/main.rs"
lock_consumer "$check"
args=(--manifest-path "$check/Cargo.toml" --release --locked --offline)
[[ -z $features ]] || args+=(--features "$features")
cargo run "${args[@]}"
printf 'External consumer built: %s\n' "${features:-pure Rust}"

if [[ $acceptance == remote || $acceptance == all ]]; then
  directory=$consumer/remote
  write_manifest "$directory" terminal-engine-remote-consumer
  cat >> "$directory/Cargo.toml" <<EOF
terminal-engine = { path = '$source', default-features = false, features = ["document", "pty"] }
terminal-engine-remote = { path = '$source/crates/remote', features = ["history-store"] }
tempfile = "3"
tokio = { version = "1", features = ["macros", "rt", "time"] }
EOF
  cp -- "$fixtures/remote.rs" "$directory/src/main.rs"
  lock_consumer "$directory"
  cargo run --manifest-path "$directory/Cargo.toml" --release --locked --offline
fi

# Each application gets a separate Cargo graph. The Terma host cannot inherit
# Gizmo's rendering features, and neither consumer inherits workspace patches.
for style in gizmo terma; do
  [[ $acceptance == "$style" || $acceptance == all ]] || continue
  directory=$consumer/$style
  write_manifest "$directory" "terminal-engine-$style-consumer"
  if [[ $style == gizmo ]]; then
    cat >> "$directory/Cargo.toml" <<EOF
terminal-engine = { path = '$source', default-features = false, features = ["pty", "automation", "render-cpu", "render-gpu"] }
pollster = "0.4"
EOF
  else
    cat >> "$directory/Cargo.toml" <<EOF
terminal-engine = { path = '$source', default-features = false, features = ["automation", "schema", "shared-io"] }
terminal-engine-operations = { path = '$source/crates/operations', default-features = false }
serde = "1"
serde_json = "1"
EOF
  fi
  cp -- "$fixtures/$style.rs" "$directory/src/main.rs"
  cp -- "$fixtures/common.rs" "$directory/src/common.rs"
  lock_consumer "$directory"
  run=(cargo run --manifest-path "$directory/Cargo.toml" --release --locked --offline)
  [[ $style != gizmo ]] || run+=(-- "$gpu")
  "${run[@]}"
done
