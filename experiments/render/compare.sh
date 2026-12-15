#!/usr/bin/env bash
# Linux: build first, then measure each renderer in a fresh process.
set -euo pipefail
cd -P "$(dirname "$0")/../.."
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/render-build}"
export EGL_PLATFORM="${EGL_PLATFORM:-surfaceless}"
unset DISPLAY WAYLAND_DISPLAY
out=target/render-comparison
mkdir -p "$out"
pairs=(control vello cosmic sugarloaf)
scale=false
if [[ ${1:-} == --scale ]]; then
    scale=true
    pairs=(cosmic sugarloaf)
    shift
fi
if (($#)); then pairs=("$@"); fi
for pair in "${pairs[@]}"; do
    manifest=experiments/render/$pair/Cargo.toml
    cargo build --release --locked --manifest-path "$manifest"
    cargo tree --locked --manifest-path "$manifest" --prefix none -e normal --no-dedupe --depth 1 > "$out/$pair.dependencies"
    stat --format='binary_bytes=%s' "$CARGO_TARGET_DIR/release/render-$pair" >> "$out/$pair.dependencies"
done
for pair in "${pairs[@]}"; do
    for mode in cpu gpu; do
        path=$out/$pair-$mode
        echo "== $pair $mode =="
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER="/usr/bin/time -f user_s=%U,system_s=%S,max_rss_kib=%M" \
            cargo run -q --locked --release --manifest-path "experiments/render/$pair/Cargo.toml" \
            -- "$mode" "$path.png" 2>&1 | tee "$path.log"
        if [[ $pair == cosmic || $pair == sugarloaf ]]; then
            runner=(cargo run -q --locked --release --manifest-path "experiments/render/$pair/Cargo.toml" -- "$mode")
            "${runner[@]}" fidelity 2>&1 | tee "$path.fidelity"
            if "$scale"; then
                "${runner[@]}" scale 2>&1 | tee "$path.scale"
            fi
        fi
    done
    if command -v magick >/dev/null; then
        # Normalize native cell heights for side-by-side inspection only.
        magick "$out/$pair-cpu.png" "$out/$pair-gpu.png" -resize '800x528!' +append "$out/$pair.png"
        if [[ $pair == cosmic || $pair == sugarloaf ]]; then
            magick "$out/$pair-cpu.png" "$out/$pair-gpu.png" -compose difference -composite \
                -format 'CPU vs GPU: peak=%[fx:maxima*255] mean=%[fx:mean*255]\n' info: | tee "$out/$pair.diff"
        fi
    fi
done
