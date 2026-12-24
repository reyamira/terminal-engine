#!/usr/bin/env bash
# Gihon producer for the Linux engine, remote, binding and operation contracts.
set -euo pipefail

requested=${1:-}
[[ $requested != all ]] || requested=core,remote,bindings,operations
if [[ $# != 1 || ! $requested =~ ^(core|remote|bindings|operations)(,(core|remote|bindings|operations))*$ ]]; then
    echo 'Usage: bash scripts/behavior-producer.sh all|GROUP[,GROUP...] (core, remote, bindings, operations)' >&2
    exit 2
fi
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
source scripts/native-build-env.sh
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-target/behavior/cargo}
te_native_build_env "$PWD"
# Without debug information, build scripts and tests share dependencies, so Ghostty builds once.
export RUSTUP_TOOLCHAIN=1.96.0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
export LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast

selected() {
    [[ ,$requested, == *,"$1",* ]]
}

# Usage: run_modules LABEL CARGO_ARGUMENT... -- FILTER...
run_modules() {
    local label=$1 filter tests
    local -a target=()
    shift
    while [[ $1 != -- ]]; do
        target+=("$1")
        shift
    done
    shift
    # libtest accepts a filter that matches nothing. A renamed module must not drop its tests.
    tests=$(te_native_timed "$label build and list" cargo test --locked "${target[@]}" -- --list)
    for filter in "$@"; do
        if [[ $tests != *"$filter"* ]]; then
            echo "No $label test matches: $filter" >&2
            return 1
        fi
    done
    te_native_timed "$label tests" cargo test --locked "${target[@]}" -- "$@"
}

# Keep one feature graph per group. Cargo merges the features of packages built together:
# with bindings, remote tests would use sharded PTY I/O instead of their dedicated workers.
if selected core; then
    core=(-p terminal-engine --features "history-store,automation,render-cpu")
    # Build the library and the real external-host target together. Filters belong
    # only to the library: applying them to host would silently skip its contracts.
    te_native_timed 'core build' cargo test --locked --no-run "${core[@]}" --lib --test host
    # Input, transport, service lifetime, views, durable replay and CPU raster output.
    run_modules core "${core[@]}" --lib -- \
        interaction:: transport::pty::group:: runtime::attachment:: \
        runtime::scheduler::service:: runtime::session::transport:: runtime::session::view:: \
        runtime::session::resources:: automation::sequence:: fresh_prompt primary_prompt_state \
        program_timeline_captures document:: observation::recording:: \
        cpu_renders_independent_view_and_rejects_texture \
        cpu_only_auto_falls_back_but_explicit_gpu_fails \
        cpu_pixels_apply_faint_over_color_and_replace_transparent_retained_rows \
        typography_cpu_pixels_follow_baseline_offset_and_cell_spacing \
        detached_cpu_output_matches_live_search_and_images_after_source_drop
    te_native_timed 'host integration' cargo test --locked "${core[@]}" --test host
    # Exercise the safe wrapper itself, not just engine callers of that wrapper.
    run_modules 'VT wrapper' -p terminal-engine-vt --features osc-context,auto-png --lib -- \
        terminal::tests:: effect::tests:: render::tests:: snapshot::tests:: paste::tests::
fi

if selected remote; then
    remote=(-p terminal-engine-remote --features "device,delivery-store")
    suites=(--test providers --test reliability --test supervisor --test recovery)
    # Compile the library tests and suites in parallel. Run them separately, because
    # the module filters must not reach the complete suites.
    te_native_timed 'remote build' cargo test --locked --no-run "${remote[@]}" --lib "${suites[@]}"
    # Embedded sessions, delivery receipts, device leases and provider isolation.
    run_modules 'remote library' "${remote[@]}" --lib -- \
        host:: delivery:: device::broker:: device::registry:: target:: server:: mobility:: collaboration::
    te_native_timed 'remote suites' cargo test --locked "${remote[@]}" "${suites[@]}"
fi

if selected bindings; then
    te_native_timed 'bindings build and tests' cargo test --locked -p terminal-engine-bindings --features device --lib
fi

if selected operations; then
    # Persistent socket contracts.
    run_modules operations -p terminal-engine-operations --no-default-features --features persistent --lib -- persistent::
fi
