#!/usr/bin/env bash
# Check the current SDK and all its clients. Then replay the clients of a saved
# baseline, unchanged, against the current library.
#
# TE_SDK_BASELINE=ARCHIVE       Replay this trusted baseline. ARCHIVE.sha256 must be next to it.
# TE_SDK_SAVE_BASELINE=ARCHIVE  After all checks pass, save the SDK and its compiled clients to
#                               ARCHIVE and ARCHIVE.sha256. Neither file can exist before.
set -euo pipefail
usage() {
    cat <<'HELP'
Usage: bash scripts/check-native-sdks.sh
       bash scripts/check-native-sdks.sh prepare ABS_DIR
       bash scripts/check-native-sdks.sh clients ABS_DIR ABS_CHECKS LANGUAGE...
       bash scripts/check-native-sdks.sh save ABS_DIR ABS_CHECKS ABS_BASELINE

With no arguments, build and check all SDKs, then replay and save configured baselines.
prepare builds and validates candidate/, next/, remote_python and terminal-engine-device
in a new or empty ABS_DIR. The original SDK archive stays in Cargo's packages directory.
Set TE_SDK_STRESS=1 to include both normal and sanitizer stress checks.
clients checks only the selected languages, without Cargo or the build lock.
ABS_CHECKS must be new or empty. Each LANGUAGE/client contains its sealed client,
and LANGUAGE/check.log contains its check log.
save saves all seven clients through native-sdk-baseline.py.
ABS_DIR and ABS_CHECKS must be absolute paths outside the checkout.
Baseline environment variables apply only to the command with no arguments.
HELP
}
arguments=("$@")
phase=all
if (($#)); then phase=$1; shift; fi
case $phase in
    all) (($# == 0 && ${#arguments[@]} == 0)) || { usage >&2; exit 2; } ;;
    prepare) (($# == 1)) || { usage >&2; exit 2; } ;;
    clients) (($# >= 3)) || { usage >&2; exit 2; } ;;
    save) (($# == 3)) || { usage >&2; exit 2; } ;;
    --help|-h) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
esac
baseline=''
save=''
if [[ $phase == all ]]; then
    baseline=${TE_SDK_BASELINE:-}
    [[ -z $baseline || $baseline == /* ]] || baseline=$PWD/$baseline
    save=${TE_SDK_SAVE_BASELINE:-}
    [[ -z $save || $save == /* ]] || save=$PWD/$save
elif [[ $phase == save ]]; then
    save=$3
    [[ $save == /* ]] || { echo 'ABS_BASELINE must be absolute.' >&2; exit 2; }
fi
root=$(cd -P "$(dirname "$0")/.." && pwd)
cd "$root"
external_path() {
    [[ $1 == /* ]] || { echo "Expected an absolute path: $1" >&2; return 2; }
    local path
    path=$(realpath -m -- "$1") || return
    [[ $path != "$root" && $path != "$root/"* ]] ||
        { echo "The directory must be outside the checkout: $path" >&2; return 2; }
    printf '%s\n' "$path"
}
empty_directory() {
    mkdir -p -- "$1"
    [[ -z $(ls -A -- "$1") ]] || { echo "The directory must be empty: $1" >&2; return 2; }
}
inputs=''
checks=''
languages=(c python swift kotlin typescript go csharp)
if [[ $phase != all ]]; then
    inputs=$(external_path "$1")
    if [[ $phase != prepare ]]; then
        [[ -d $inputs ]] || { echo "Missing SDK inputs: $inputs" >&2; exit 2; }
        checks=$(external_path "$2")
    fi
    if [[ $phase == clients ]]; then
        shift 2
        languages=("$@")
        declare -A selected=()
        for language in "${languages[@]}"; do
            case $language in
                c|python|swift|kotlin|typescript|go|csharp) ;;
                *) echo "Unknown SDK language: $language" >&2; exit 2 ;;
            esac
            [[ ! ${selected[$language]+set} ]] ||
                { echo "Duplicate SDK language: $language" >&2; exit 2; }
            selected[$language]=1
        done
    elif [[ $phase == save ]]; then
        [[ -d $checks ]] || { echo "Missing SDK checks: $checks" >&2; exit 2; }
    fi
fi
for path in ${save:+"$save" "$save.sha256"}; do
    [[ ! -e $path && ! -L $path ]] ||
        { echo "Refusing to replace a saved baseline: $path" >&2; exit 2; }
done

# Only the producer initializes Cargo or takes the native build lock.
source "$root/scripts/native-build-env.sh"
if [[ $phase == all || $phase == prepare ]]; then
    te_native_build_env "$root"
    if [[ ! ${TE_BUILD_LOCK_FD:-} =~ ^[0-9]+$ ]] || [[ ! /dev/fd/${TE_BUILD_LOCK_FD:-} -ef $CARGO_TARGET_DIR/.terminal-engine-build.lock ]]; then
        if [[ $phase == all ]]; then export TE_SDK_BASELINE=$baseline TE_SDK_SAVE_BASELINE=$save; fi
        exec "${PYTHON:-python3}" "$root/scripts/build_lock.py" bash "$root/scripts/check-native-sdks.sh" "${arguments[@]}"
    fi
fi
export PYTHONDONTWRITEBYTECODE=1 DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1
unset PYTHONOPTIMIZE LD_PRELOAD LD_LIBRARY_PATH
tools=$root/target/native-language-toolchain
if [[ -z ${PYTHON:-} && -x $root/target/python-tools/bin/python ]]; then
    PYTHON=$root/target/python-tools/bin/python
fi
export PYTHON=${PYTHON:-python3}
PYTHON=$(command -v "$PYTHON")
[[ $PYTHON == /* ]] || PYTHON=$root/$PYTHON
"$PYTHON" -c 'import tomllib'
tools_required=()
if [[ $phase == all || $phase == prepare ]]; then
    tools_required+=("${CC:-cc}" cargo rustc pkg-config nm readelf)
    if [[ -z ${TE_CI_VT:-} ]]; then tools_required+=(zig); fi
fi
if [[ $phase == all || $phase == clients ]]; then
    tools_required+=(vim timeout)
    for language in "${languages[@]}"; do
        case $language in
            c) tools_required+=("${CC:-cc}" ldd) ;;
            swift) tools_required+=(swift tar readelf ldd) ;;
            go) tools_required+=(go "${CC:-cc}" ldd) ;;
            typescript) tools_required+=(node npm "${CXX:-c++}") ;;
            python) "$PYTHON" -c 'import build, packaging, setuptools, wheel, venv, ensurepip' ;;
            kotlin)
                if [[ -x $tools/jdk/bin/java && -z ${JAVA_HOME:-} ]]; then export JAVA_HOME=$tools/jdk; fi
                export PATH="${JAVA_HOME:+$JAVA_HOME/bin:}$tools/kotlinc/bin:$PATH"
                tools_required+=(java kotlinc)
                export JNA_JAR=${JNA_JAR:-$tools/downloads/jna-5.18.1.jar}
                [[ -f $JNA_JAR ]] || { echo 'Set JNA_JAR to a JNA runtime jar.' >&2; exit 1; }
                JNA_JAR=$(realpath "$JNA_JAR")
                ;;
            csharp)
                if [[ -x $tools/dotnet/dotnet && -z ${DOTNET_ROOT:-} ]]; then export DOTNET_ROOT=$tools/dotnet; fi
                export PATH="${DOTNET_ROOT:+$DOTNET_ROOT:}$PATH"
                tools_required+=(dotnet)
                ;;
        esac
    done
fi
for tool in "${tools_required[@]}"; do
    command -v "$tool" >/dev/null || { echo "Missing required tool: $tool" >&2; exit 1; }
done
if [[ $phase == all || $phase == clients ]]; then
    for language in "${languages[@]}"; do
        if [[ $language == csharp ]]; then dotnet --version; fi
    done
fi
if [[ $phase == all || $phase == prepare ]]; then te_native_rustflags "$root"; fi
started=$SECONDS
work=$(mktemp -d)
trap 'status=$?; rm -rf -- "$work"; printf "DURATION SDK gate: %ss (exit %s)\n" "$((SECONDS - started))" "$status" >&2' EXIT
if [[ $phase == all ]]; then
    inputs=$work
    checks=$work/checks
    mkdir "$checks"
elif [[ $phase == prepare ]]; then
    empty_directory "$inputs"
elif [[ $phase == clients ]]; then
    empty_directory "$checks"
fi
candidate=$inputs/candidate
next=$inputs/next
if [[ $phase == all || $phase == prepare ]]; then mkdir "$candidate" "$next"; fi

# Reject a bad baseline before the long builds.
saved=''
if [[ -n $baseline ]]; then
    saved=$(te_native_timed 'baseline validation' "$PYTHON" -I scripts/native-sdk-baseline.py open "$baseline" "$work/baseline")
fi

library=lib/libterminal_engine_interop.so.1
unpack() {
    tar -xzf "$1" --strip-components=1 -C "$2" || return
    (cd "$2" && sha256sum --check --quiet SHA256SUMS)
}
# The C checks read the sealed SDK, not the Cargo outputs used by the fixtures.
prepare() {
    case $1 in
        abi) bash crates/c/run-proof.sh --archive "$archive" ${saved:+--baseline "$saved/sdk"} ;;
        stress)
            bash crates/c/stress.sh "$candidate" 10000 &&
                TE_STRESS_SANITIZE=1 bash crates/c/stress.sh "$candidate" 32 ;;
        fixtures)
            cargo build --offline --locked --release \
                "${TE_NATIVE_CARGO_FLAGS[@]}" -p terminal-engine-bindings -p terminal-engine-remote \
                --example remote_python --bin terminal-engine-device \
                --features terminal-engine-bindings/remote,terminal-engine-remote/directory ;;
        *) return 2 ;;
    esac
}
# Compile a client against the candidate. Run it with the candidate and the next library.
check() {
    local script=$root/crates/bindings/$1/check.sh
    if [[ $1 == c ]]; then script=$root/crates/c/check.sh; fi
    mkdir "$checks/$1" || return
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
        (
            local started=$SECONDS status=0
            "$job" "${names[i]}" >"$work/$job-${names[i]}.log" 2>&1 || status=$?
            printf '%s\n' "$((SECONDS - started))" >"$work/$job-${names[i]}.seconds"
            exit "$status"
        ) &
        pids+=("$!")
    done
    for i in "${!names[@]}"; do
        if wait "${pids[i]}"; then
            if [[ $job == prepare ]]; then cat "$work/$job-${names[i]}.log"; fi
            echo "PASS $job ${names[i]} ($(<"$work/$job-${names[i]}.seconds")s)"
        else
            echo "FAIL $job ${names[i]} ($(<"$work/$job-${names[i]}.seconds")s)" >&2
            cat "$work/$job-${names[i]}.log" >&2
            failed=1
        fi
        if [[ $phase == clients && $job == check ]]; then
            cp "$work/$job-${names[i]}.log" "$checks/${names[i]}/check.log" || failed=1
        fi
    done
    return "$failed"
}
prepare_sdk() {
    # Simulate a later compatible SDK: other code generation, a newer ABI minor and
    # more declarations. Today's clients must accept it, or their baseline is useless.
    archive=$(te_native_timed 'SDK package' env TE_SDK_COMPAT_BUILD=0 bash crates/c/package.sh --directory)
    te_native_timed 'SDK archive validation' unpack "$archive" "$candidate"
    cp -a "$candidate/." "$next/"
    te_native_timed 'compatibility library' env TE_SDK_COMPAT_BUILD=1 bash crates/c/build-library.sh release directory "$next/$library"
    te_native_timed 'compatibility schema generation' "$PYTHON" -I crates/c/contract/next-sdk.py "$next/schema.json"
    te_native_timed 'compatibility schema validation' "$PYTHON" -I crates/c/schema.py check "$next/$library" "$next/schema.json" --baseline "$candidate/schema.json"
    te_native_timed 'SDK declarations' "$PYTHON" - "$candidate/schema.json" <<'PY'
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
    te_native_timed 'C header validation' "${CC:-cc}" -std=c11 -I"$candidate/include" -fsyntax-only crates/c/abi-contract.c
    local tasks=(fixtures abi)
    if [[ ${TE_SDK_STRESS:-0} == 1 ]]; then tasks+=(stress); fi
    run_all prepare "${tasks[@]}"
}
save_baseline() {
    te_native_timed 'baseline save' "$PYTHON" -I scripts/native-sdk-baseline.py save "$candidate" "$checks" "$save" "${languages[@]}"
}
if [[ $phase == all || $phase == prepare ]]; then
    export REMOTE_FIXTURE=$CARGO_TARGET_DIR/release/examples/remote_python
    export DEVICE_BIN=$CARGO_TARGET_DIR/release/terminal-engine-device
    prepare_sdk
    if [[ $phase == prepare ]]; then
        install -m755 "$REMOTE_FIXTURE" "$inputs/remote_python"
        install -m755 "$DEVICE_BIN" "$inputs/terminal-engine-device"
        exit 0
    fi
elif [[ $phase == clients ]]; then
    export REMOTE_FIXTURE=$inputs/remote_python DEVICE_BIN=$inputs/terminal-engine-device
    for path in "$REMOTE_FIXTURE" "$DEVICE_BIN"; do
        [[ -f $path && -x $path ]] || { echo "Missing SDK fixture executable: $path" >&2; exit 2; }
    done
elif [[ $phase == save ]]; then
    save_baseline
    exit 0
fi

failed=0
run_all check "${languages[@]}" || failed=1
if [[ -n $saved ]]; then
    # A baseline has every language that its own gate required.
    clients=("$saved"/clients/*/)
    clients=("${clients[@]%/}")
    run_all replay "${clients[@]##*/}" || failed=1
fi
((failed == 0)) || exit 1
if [[ -n $save ]]; then save_baseline; fi
