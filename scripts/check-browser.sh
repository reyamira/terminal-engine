#!/usr/bin/env bash
# Run actual WASM and loopback host contracts, without creating release packages.
set -euo pipefail
root=$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
if [[ ${1:-} != --producer ]]; then
    scopes=${1:-}
    if (($# != 1)); then
        echo 'Usage: bash scripts/check-browser.sh wasm,host|wasm|host' >&2
        exit 2
    fi
    exec python3 -B "$root/scripts/ci.py" local "$scopes"
fi
shift
if (($# != 1)); then
    echo 'Usage: bash scripts/check-browser.sh wasm,host|wasm|host' >&2
    exit 2
fi
wasm=false
host=false
IFS=, read -ra scopes <<< "$1"
for scope in "${scopes[@]}"; do
    case $scope in
        wasm) wasm=true ;;
        host) host=true ;;
        *) echo "Unknown browser check scope: $scope" >&2; exit 2 ;;
    esac
done
if [[ $wasm == false && $host == false ]]; then
    echo 'Select at least one browser check scope: wasm or host.' >&2
    exit 2
fi
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$root/target/browser-check/cargo}
export CARGO_PROFILE_DEV_DEBUG=${CARGO_PROFILE_DEV_DEBUG:-0}
export CARGO_PROFILE_TEST_DEBUG=${CARGO_PROFILE_TEST_DEBUG:-0}
source "$root/scripts/native-build-env.sh"
te_native_build_env "$root"

if [[ $wasm == true ]]; then
    bindgen=$root/target/wasm-bindgen-0.2.130/bin/wasm-bindgen
    if [[ ! -x $bindgen ]] || [[ $("$bindgen" --version) != 'wasm-bindgen 0.2.130' ]]; then
        echo 'Install wasm-bindgen-cli 0.2.130 into target/wasm-bindgen-0.2.130 first.' >&2
        exit 2
    fi
    workspace=$(mktemp -d "${TMPDIR:-/tmp}/terminal-engine-browser-contracts.XXXXXXXX")
    trap 'rm -rf -- "$workspace"' EXIT
    mkdir -p "$workspace/example"
    cp "$root/crates/wasm/package.json" "$workspace/package.json"
    cp "$root/crates/wasm/example/"*.js "$workspace/example/"
    cp -R "$root/crates/wasm/checks" "$workspace/checks"
    (
        te_native_rustflags "$root" wasm32-unknown-unknown
        module=(cargo build --locked --target wasm32-unknown-unknown --manifest-path "$root/crates/wasm/Cargo.toml" "${TE_NATIVE_CARGO_FLAGS[@]}")
        for variant in base webgpu; do
            features=()
            output=pkg
            name=terminal_engine_wasm
            if [[ $variant == webgpu ]]; then
                features=(--features webgpu)
                output=pkg-webgpu
                name=terminal_engine_webgpu
            fi
            te_native_timed "browser $variant build" "${module[@]}" "${features[@]}"
            te_native_timed "browser $variant bindings" "$bindgen" --target web --remove-name-section --out-dir "$workspace/example/$output" --out-name "$name" \
                "$CARGO_TARGET_DIR/wasm32-unknown-unknown/debug/terminal_engine_wasm.wasm"
        done
    )
    te_native_timed 'browser JavaScript contracts' npm --prefix "$workspace" run check
fi
if [[ $host == true ]]; then
    te_native_rustflags "$root"
    te_native_timed 'browser host contracts' cargo test --locked --manifest-path crates/wasm/host/Cargo.toml --features iroh --lib --bins "${TE_NATIVE_CARGO_FLAGS[@]}"
fi
