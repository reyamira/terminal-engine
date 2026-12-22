#!/usr/bin/env bash
# Check the current SDK and all its clients. Then replay the clients of a saved
# baseline, unchanged, against the current library.
#
# TE_SDK_BASELINE=ARCHIVE       Replay this trusted baseline. ARCHIVE.sha256 must be next to it.
# TE_SDK_SAVE_BASELINE=ARCHIVE  After all checks pass, save the SDK and its compiled clients to
#                               ARCHIVE and ARCHIVE.sha256. Neither file can exist before.
set -euo pipefail
baseline=${TE_SDK_BASELINE:-}
[[ -z $baseline || $baseline == /* ]] || baseline=$PWD/$baseline
save=${TE_SDK_SAVE_BASELINE:-}
[[ -z $save || $save == /* ]] || save=$PWD/$save
root=$(cd -P "$(dirname "$0")/.." && pwd)
cd "$root"
for path in ${save:+"$save" "$save.sha256"}; do
    [[ ! -e $path ]] || { echo "Refusing to replace a saved baseline: $path" >&2; exit 2; }
done
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$root/target/graphics}
[[ $CARGO_TARGET_DIR == /* ]] || CARGO_TARGET_DIR=$root/$CARGO_TARGET_DIR
# Use local native inputs if they exist. Otherwise the build fetches the pinned ones.
if [[ -z ${GHOSTTY_SOURCE_DIR:-} && -f $root/target/sources/ghostty.tar.gz ]]; then
    export GHOSTTY_SOURCE_ARCHIVE=${GHOSTTY_SOURCE_ARCHIVE:-$root/target/sources/ghostty.tar.gz}
fi
if [[ -d $root/target/sources/deps ]]; then
    export GHOSTTY_ZIG_SYSTEM_DIR=${GHOSTTY_ZIG_SYSTEM_DIR:-$root/target/sources/deps}
fi
export PYTHONDONTWRITEBYTECODE=1 DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1
unset PYTHONOPTIMIZE LD_PRELOAD LD_LIBRARY_PATH
tools=$root/target/native-language-toolchain
if [[ -x $tools/dotnet/dotnet && -z ${DOTNET_ROOT:-} ]]; then export DOTNET_ROOT=$tools/dotnet; fi
if [[ -x $tools/jdk/bin/java && -z ${JAVA_HOME:-} ]]; then export JAVA_HOME=$tools/jdk; fi
export PATH="${DOTNET_ROOT:+$DOTNET_ROOT:}${JAVA_HOME:+$JAVA_HOME/bin:}$tools/kotlinc/bin:$PATH"
export JNA_JAR=${JNA_JAR:-$tools/downloads/jna-5.18.1.jar}
[[ -f $JNA_JAR ]] || { echo 'Set JNA_JAR to a JNA runtime jar.' >&2; exit 1; }
JNA_JAR=$(realpath "$JNA_JAR")
if [[ -z ${PYTHON:-} && -x $root/target/python-tools/bin/python ]]; then
    PYTHON=$root/target/python-tools/bin/python
fi
export PYTHON=${PYTHON:-python3}
PYTHON=$(command -v "$PYTHON")
[[ $PYTHON == /* ]] || PYTHON=$root/$PYTHON
"$PYTHON" -c 'import build, packaging, setuptools, tomllib, wheel'
for tool in cc cargo zig go swift java kotlinc node npm tsc dotnet vim ldd; do
    command -v "$tool" >/dev/null || { echo "Missing required tool: $tool" >&2; exit 1; }
done
dotnet --version
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
candidate=$work/candidate
next=$work/next
checks=$work/checks
mkdir "$candidate" "$next" "$checks"

# Reject a bad baseline before the long builds.
saved=''
if [[ -n $baseline ]]; then
    saved=$("$PYTHON" -I scripts/native-sdk-baseline.py open "$baseline" "$work/baseline")
fi

library=lib/libterminal_engine_interop.so.1
unpack() {
    tar -xzf "$1" --strip-components=1 -C "$2"
    (cd "$2" && sha256sum --check --quiet SHA256SUMS)
}
# Simulate a later compatible SDK: other code generation, a newer ABI minor and
# more declarations. Today's clients must accept it, or their baseline is useless.
archive=$(TE_SDK_COMPAT_BUILD=0 bash crates/c/package.sh --directory)
unpack "$archive" "$candidate"
cp -a "$candidate/." "$next/"
TE_SDK_COMPAT_BUILD=1 bash crates/c/build-library.sh release directory "$next/$library"
"$PYTHON" -I crates/c/contract/next-sdk.py "$next/schema.json"
"$PYTHON" -I crates/c/schema.py check "$next/$library" "$next/schema.json" --baseline "$candidate/schema.json"
"$PYTHON" - "$candidate/schema.json" <<'PY'
import json, sys
from pathlib import Path
contract = json.loads(Path('crates/c/schema.json').read_text())
methods = {(m['owner'], m['name']) for m in contract['methods']}
# ABI 1.2 started with these counts. Later additions can only increase them.
if len(methods) != len(contract['methods']) or len(methods) < 148 or len(contract['types']) < 107:
    sys.exit('Incomplete or duplicate SDK declarations')
if json.loads(Path(sys.argv[1]).read_text()) != contract:
    sys.exit('The packaged SDK does not have the full contract')
print(f"Full SDK: {len(methods)} methods, {len(contract['types'])} types")
PY
"${CC:-cc}" -std=c11 -I"$candidate/include" -fsyntax-only crates/c/abi-contract.c
bash crates/c/run-proof.sh --archive "$archive" ${saved:+--baseline "$saved/sdk"}

cargo build --offline --locked --release -p terminal-engine-bindings --example remote_python --features remote
cargo build --offline --locked --release -p terminal-engine-remote --bin terminal-engine-device --features directory
export REMOTE_FIXTURE=$CARGO_TARGET_DIR/release/examples/remote_python
export DEVICE_BIN=$CARGO_TARGET_DIR/release/terminal-engine-device

languages=(c python swift kotlin typescript go csharp)
# Compile a client against the candidate. Run it with the candidate and the next library.
check() {
    local script=$root/crates/bindings/$1/check.sh
    if [[ $1 == c ]]; then script=$root/crates/c/check.sh; fi
    mkdir "$checks/$1"
    bounded "$script" "$candidate" "$checks/$1" "$next"
}
# Run a saved client with the candidate library. Nothing compiles here.
replay() { bounded scripts/replay-native-client.sh "$saved/clients/$1" "$candidate"; }
# Bound the entire run, including compiler and child processes.
bounded() { timeout --kill-after=10s 300s bash "$@"; }
run_all() {
    local job=$1 failed=0 i names pids=()
    shift
    names=("$@")
    ((${#names[@]})) || { echo "No clients to $job" >&2; return 1; }
    for i in "${!names[@]}"; do
        "$job" "${names[i]}" >"$work/$job-${names[i]}.log" 2>&1 &
        pids+=("$!")
    done
    for i in "${!names[@]}"; do
        if wait "${pids[i]}"; then
            echo "PASS $job ${names[i]}"
        else
            echo "FAIL $job ${names[i]}" >&2
            cat "$work/$job-${names[i]}.log" >&2
            failed=1
        fi
    done
    return "$failed"
}
failed=0
run_all check "${languages[@]}" || failed=1
if [[ -n $saved ]]; then
    # A baseline has every language that its own gate required.
    clients=("$saved"/clients/*/)
    clients=("${clients[@]%/}")
    run_all replay "${clients[@]##*/}" || failed=1
fi
((failed == 0)) || exit 1
if [[ -n $save ]]; then
    "$PYTHON" -I scripts/native-sdk-baseline.py save "$candidate" "$checks" "$save" "${languages[@]}"
fi
