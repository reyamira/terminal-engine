#!/usr/bin/env bash
set -euo pipefail
binding_root=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$binding_root/../.." && pwd)
usage() {
    cat <<'HELP'
Usage: run-language-proof.sh python [GENERATOR_OPTIONS...]
       run-language-proof.sh go|node SDK_PREFIX
Run a native client against a real local PTY.

python  Generate the client with generate-bindings.sh options. With --remote, --device or
        --directory, also build a private host with Cargo and run the remote contracts.
        run-device-proof.sh covers device clients.
go      Package the module of an extracted --directory C SDK, then test it as a consumer.
        Requires go and a C compiler.
node    Package an extracted --directory C SDK, then install and test the archive.
        Requires node, npm and a C++ compiler. npm can download the pinned TypeScript compiler.

Two variables with absolute executable paths add contracts to go and node:
  REMOTE_FIXTURE  the remote_python example of terminal-engine-bindings, for remote clients
  DEVICE_BIN      terminal-engine-device with the directory feature, for device clients
crates/c/run-proof.sh tests the C SDK. Proofs require /bin/sh and POSIX PTYs.
HELP
}
language=${1:-}
case $language in
    --help|-h) usage; exit 0 ;;
    python) shift ;;
    go|node) [[ $# == 2 && -f $2/BUILD.json ]] || { usage >&2; exit 2; }; sdk=$(cd "$2" && pwd) ;;
    *) usage >&2; exit 2 ;;
esac
export PYTHON=${PYTHON:-python3}
unset LD_LIBRARY_PATH LD_PRELOAD
source "$root/scripts/verification-workspace.sh"

prove_python() {
    local generated profile=release previous='' argument
    generated=$("$binding_root/generate-bindings.sh" "$@" python)
    export PYTHONPATH=$generated/python${PYTHONPATH:+:$PYTHONPATH}
    "$PYTHON" "$binding_root/python/proof.py"
    "$PYTHON" "$binding_root/python/contracts.py"
    "$PYTHON" -c 'import sys, terminal_engine_bindings as te; sys.exit(not hasattr(te, "RemoteClient"))' || return 0
    for argument in "$@"; do
        [[ $previous != --profile ]] || profile=$argument
        previous=$argument
    done
    source "$root/scripts/native-build-env.sh"
    te_native_build_env "$root"
    local flags=(--locked --manifest-path "$binding_root/Cargo.toml" --features remote --example remote_python)
    [[ $profile != release ]] || flags+=(--release)
    cargo build "${flags[@]}" >&2
    # Do not inherit Cargo's loader paths into the foreign client.
    "$CARGO_TARGET_DIR/$profile/examples/remote_python" "$PYTHON" "$binding_root/python/remote-proof.py"
}

prove_go() {
    local work=$TE_VERIFY_WORK
    local archive module=$work/terminal-engine-go name=github.com/reyamira/terminal-engine/sdk/go
    archive=$("$PYTHON" "$binding_root/go/package.py" "$sdk" "$work")
    tar -xzf "$archive" -C "$work"
    mkdir "$work/consumer"
    cp "$binding_root/go/proof.go" "$work/consumer/main.go"
    printf 'module example.invalid/proof\n\ngo 1.23\n\nrequire %s v0.0.0\nreplace %s => "%s"\n' \
        "$name" "$name" "$module" > "$work/consumer/go.mod"
    # The installed module supplies its own headers and library, without a download.
    unset CGO_CFLAGS CGO_CPPFLAGS CGO_LDFLAGS
    export GOTOOLCHAIN=local GOPROXY=off GOSUMDB=off GOENV=off GOWORK=off CGO_ENABLED=1
    export LD_LIBRARY_PATH=$module/lib
    cd "$work/consumer"
    go test "$name"
    go build -trimpath -o proof .
    ./proof local "$sdk/schema.json"
    [[ -z ${REMOTE_FIXTURE:-} ]] || "$REMOTE_FIXTURE" ./proof remote "$sdk/schema.json"
    [[ -z ${DEVICE_BIN:-} ]] || "$PYTHON" "$binding_root/device-fixture.py" ./proof device "$sdk/schema.json"
}

prove_node() {
    TMPDIR=$TE_VERIFY_WORK bash "$binding_root/typescript/package.sh" "$sdk" "$TE_VERIFY_WORK"
}

case $language in
    python) te_verify_run "$root" language-proof prove_python "$@" ;;
    go) te_verify_run "$root" language-proof prove_go ;;
    node) te_verify_run "$root" language-proof prove_node ;;
esac
