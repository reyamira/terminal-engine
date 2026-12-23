#!/usr/bin/env bash
# Check the current SDK and all its clients. Then replay the clients of a saved
# baseline, unchanged, against the current library.
#
# TE_SDK_BASELINE=ARCHIVE       Replay this trusted baseline. ARCHIVE.sha256 must be next to it.
# TE_SDK_SAVE_BASELINE=ARCHIVE  After all checks pass, save the SDK and its compiled clients to
#                               ARCHIVE and ARCHIVE.sha256. Neither file can exist before.
#
# TE_SDK_BASELINE_FIRST/LATEST=ARCHIVE  Preserved first/latest stable SDK clients.
# TE_SDK_REQUIRE_BASELINES=1            Require release upgrade evidence.
# TE_SDK_BASELINE_BOOTSTRAP=1           Explicit first stable distribution only.
# TE_SDK_PROFILE=1             Record command CPU, wall time and maximum RSS with GNU time.
#
# Pull request CI only. This never skips a proof or a replay.
# TE_SDK_CHECKPOINT_SAVE=DIR   If a check fails, save the build output of the languages that
#                              passed. DIR must not exist.
# TE_SDK_CHECKPOINT_RESUME=DIR Reuse build output saved by an earlier run of the same pull
#                              request. A missing or unsuitable entry builds normally.
set -euo pipefail
baseline=${TE_SDK_BASELINE:-}
[[ -z $baseline || $baseline == /* ]] || baseline=$PWD/$baseline
save=${TE_SDK_SAVE_BASELINE:-}
[[ -z $save || $save == /* ]] || save=$PWD/$save
first=${TE_SDK_BASELINE_FIRST:-}
[[ -z $first || $first == /* ]] || first=$PWD/$first
latest=${TE_SDK_BASELINE_LATEST:-}
[[ -z $latest || $latest == /* ]] || latest=$PWD/$latest
required=${TE_SDK_REQUIRE_BASELINES:-0}
bootstrap=${TE_SDK_BASELINE_BOOTSTRAP:-0}
[[ $required =~ ^[01]$ && $bootstrap =~ ^[01]$ ]] || {
    echo 'Baseline policy flags must be 0 or 1.' >&2; exit 2;
}
[[ -n $first && -n $latest || -z $first && -z $latest ]] || {
    echo 'Supply both TE_SDK_BASELINE_FIRST and TE_SDK_BASELINE_LATEST.' >&2; exit 2;
}
checkpoint_save=${TE_SDK_CHECKPOINT_SAVE:-}
[[ -z $checkpoint_save || $checkpoint_save == /* ]] || checkpoint_save=$PWD/$checkpoint_save
checkpoint_resume=${TE_SDK_CHECKPOINT_RESUME:-}
[[ -z $checkpoint_resume || $checkpoint_resume == /* ]] || checkpoint_resume=$PWD/$checkpoint_resume
if [[ -n $checkpoint_save$checkpoint_resume ]]; then
    [[ ${GITHUB_ACTIONS:-} == true && ${GITHUB_EVENT_NAME:-} == pull_request &&
        $required == 0 && $bootstrap == 0 && -z $baseline$first$latest ]] || {
        echo 'SDK checkpoints are only for pull request checks without release baselines.' >&2; exit 2;
    }
    [[ -z $checkpoint_save || ! -e $checkpoint_save ]] || {
        echo "Refusing to replace an SDK checkpoint: $checkpoint_save" >&2; exit 2;
    }
fi
# Only this script enables the cache, after the checks above.
unset TE_SDK_CLIENT_CACHE
root=$(cd -P "$(dirname "$0")/.." && pwd)
cd "$root"
for path in ${save:+"$save" "$save.sha256"}; do
    [[ ! -e $path ]] || { echo "Refusing to replace a saved baseline: $path" >&2; exit 2; }
done
source "$root/scripts/native-build-env.sh"
te_native_build_env "$root"
if [[ ! ${TE_BUILD_LOCK_FD:-} =~ ^[0-9]+$ ]] || [[ ! /dev/fd/${TE_BUILD_LOCK_FD:-} -ef $CARGO_TARGET_DIR/.terminal-engine-build.lock ]]; then
    export TE_SDK_BASELINE=$baseline TE_SDK_SAVE_BASELINE=$save
    export TE_SDK_BASELINE_FIRST=$first TE_SDK_BASELINE_LATEST=$latest
    export TE_SDK_CHECKPOINT_SAVE=$checkpoint_save TE_SDK_CHECKPOINT_RESUME=$checkpoint_resume
    exec "${PYTHON:-python3}" "$root/scripts/build_lock.py" bash "$root/scripts/check-native-sdks.sh" "$@"
fi
te_native_rustflags "$root"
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
tools_required=(cc cargo go swift java kotlinc node npm dotnet vim ldd)
if [[ -z ${TE_CI_VT:-} ]]; then tools_required+=(zig); fi
for tool in "${tools_required[@]}"; do
    command -v "$tool" >/dev/null || { echo "Missing required tool: $tool" >&2; exit 1; }
done
if [[ ${TE_SDK_PROFILE:-0} == 1 ]]; then
    [[ -x /usr/bin/time ]] || { echo 'TE_SDK_PROFILE requires GNU /usr/bin/time.' >&2; exit 2; }
fi
profiled() {
    local phase=$1
    shift
    if [[ ${TE_SDK_PROFILE:-0} == 1 ]]; then
        # CPU includes waited-for children. RSS is a process maximum, not a group sum.
        /usr/bin/time --quiet --format "PROFILE phase=$phase started_s=$EPOCHREALTIME wall_s=%e user_s=%U sys_s=%S max_rss_kb=%M exit=%x" "$@"
    else
        "$@"
    fi
}
dotnet --version
started=$SECONDS
work=$(mktemp -d)
trap 'status=$?; rm -rf -- "$work"; printf "DURATION SDK gate: %ss (exit %s)\n" "$((SECONDS - started))" "$status" >&2' EXIT
candidate=$work/candidate
next=$work/next
checks=$work/checks
mkdir "$candidate" "$next" "$checks"
if [[ -n $checkpoint_save$checkpoint_resume ]]; then
    export TE_SDK_CLIENT_CACHE=$work/client-cache
    mkdir -p "$TE_SDK_CLIENT_CACHE/out"
    if [[ -n $checkpoint_resume && -d $checkpoint_resume ]]; then
        "$PYTHON" -I scripts/native_client_cache.py "$TE_SDK_CLIENT_CACHE" open "$checkpoint_resume" ||
            echo 'SDK checkpoint: not usable; build every client' >&2
    fi
fi

# Reject a bad baseline before the long builds.
saved=()
roles=()
policy=()
[[ $required == 0 ]] || policy+=(--required)
[[ $bootstrap == 0 ]] || policy+=(--bootstrap)
for role in legacy first latest; do
    case $role in
        legacy) input=$baseline ;;
        first) input=$first ;;
        latest) input=$latest ;;
    esac
    if [[ -n $input ]]; then
        tree=$(te_native_timed "$role baseline validation" "$PYTHON" -I scripts/native-sdk-baseline.py open "$input" "$work/baseline-$role")
        saved+=("$tree")
        roles+=("$role")
        [[ $role == legacy ]] || policy+=("--$role" "$tree")
    fi
done

library=lib/libterminal_engine_interop.so.1
unpack() {
    tar -xzf "$1" --strip-components=1 -C "$2" || return
    (cd "$2" && sha256sum --check --quiet SHA256SUMS)
}
# Simulate a later compatible SDK: other code generation, a newer ABI minor and
# more declarations. Today's clients must accept it, or their baseline is useless.
archive=$(te_native_timed 'SDK package' profiled sdk-package env TE_SDK_COMPAT_BUILD=0 bash crates/c/package.sh --directory)
te_native_timed 'SDK archive validation' unpack "$archive" "$candidate"
# Certify the canonical library before parallel clients copy it into their packages.
# Child seal/save checks can skip only byte-identical copies of this checked ELF.
TE_SDK_VERIFIED_LIBRARY_SHA256=$(te_native_timed 'SDK library privacy' "$PYTHON" -I \
    scripts/native-sdk-baseline.py inspect-sdk "$candidate" "$work")
export TE_SDK_VERIFIED_LIBRARY_SHA256
te_native_timed 'release baseline policy' "$PYTHON" -I scripts/native-sdk-baseline.py \
    upgrade-policy "$candidate" "$checks/upgrade-baselines.json" "${policy[@]}"
cp -a "$candidate/." "$next/"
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

# The C checks read the sealed SDK, not the Cargo outputs used by the fixtures.
prepare() {
    case $1 in
        abi)
            profiled prepare-abi bash crates/c/run-proof.sh --archive "$archive" || return
            local i
            for i in "${!saved[@]}"; do
                profiled "prepare-abi-${roles[i]}" bash crates/c/run-proof.sh \
                    --archive "$archive" --baseline "${saved[i]}/sdk" || return
            done ;;
        stress)
            profiled prepare-stress bash crates/c/stress.sh "$candidate" 10000 &&
                TE_STRESS_SANITIZE=1 profiled prepare-stress-sanitized bash crates/c/stress.sh "$candidate" 32 ;;
        clients)
            te_native_timed 'compatibility library' profiled compatibility-library env TE_SDK_COMPAT_BUILD=1 bash crates/c/build-library.sh release directory "$next/$library" || return
            te_native_timed 'compatibility schema generation' "$PYTHON" -I crates/c/contract/next-sdk.py "$next/schema.json" || return
            te_native_timed 'compatibility schema validation' "$PYTHON" -I crates/c/schema.py check "$next/$library" "$next/schema.json" --baseline "$candidate/schema.json" || return
            profiled prepare-fixtures cargo build --offline --locked --release \
                --manifest-path "$root/crates/c/Cargo.toml" "${TE_NATIVE_CARGO_FLAGS[@]}" \
                -p terminal-engine-c -p terminal-engine-bindings -p terminal-engine-remote \
                --example remote_python --bin terminal-engine-device --features directory || return
            run_all check "${languages[@]}" || return
            local i
            for i in "${!saved[@]}"; do
                # Use exactly the language set preserved by that baseline's gate.
                local clients=("${saved[i]}"/clients/*/)
                clients=("${clients[@]%/}")
                replay_tree=${saved[i]}
                run_all replay "${clients[@]##*/}" || return
            done ;;
        *) return 2 ;;
    esac
}
export REMOTE_FIXTURE=$CARGO_TARGET_DIR/release/examples/remote_python
export DEVICE_BIN=$CARGO_TARGET_DIR/release/terminal-engine-device

clients=$("$PYTHON" -I scripts/products.py clients)
mapfile -t languages <<<"$clients"
# Compile a client against the candidate. Run it with the candidate and the next library.
check() {
    local script=$root/crates/bindings/$1/check.sh
    if [[ $1 == c ]]; then script=$root/crates/c/check.sh; fi
    mkdir "$checks/$1" || return
    bounded "check-$1" "$script" "$candidate" "$checks/$1" "$next" || return
    : >"$work/check-$1.passed"
}
# Run a saved client with the candidate library. Nothing compiles here.
replay() { bounded "replay-$1" scripts/replay-native-client.sh "$replay_tree/clients/$1" "$candidate"; }
# Bound the entire run, including compiler and child processes.
bounded() {
    local phase=$1
    shift
    profiled "$phase" timeout --kill-after=10s 300s bash "$@"
}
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
            if [[ ${TE_SDK_PROFILE:-0} == 1 && $job != prepare ]]; then
                grep '^PROFILE ' "$work/$job-${names[i]}.log" || true
            fi
        else
            echo "FAIL $job ${names[i]} ($(<"$work/$job-${names[i]}.seconds")s)" >&2
            cat "$work/$job-${names[i]}.log" >&2
            failed=1
        fi
    done
    return "$failed"
}
tasks=(abi clients)
if [[ ${TE_SDK_STRESS:-0} == 1 ]]; then tasks+=(stress); fi
status=0
run_all prepare "${tasks[@]}" || status=$?
if [[ -n ${TE_SDK_CLIENT_CACHE:-} && -f $TE_SDK_CLIENT_CACHE/log ]]; then sort "$TE_SDK_CLIENT_CACHE/log"; fi
if ((status)); then
    if [[ -n $checkpoint_save ]]; then
        passed=()
        for language in "${languages[@]}"; do
            if [[ -f $work/check-$language.passed ]]; then passed+=("$language"); fi
        done
        # The gate has already failed. A problem here must not hide that result.
        "$PYTHON" -I scripts/native_client_cache.py "$TE_SDK_CLIENT_CACHE" export "$checkpoint_save" "${passed[@]}" || true
    fi
    exit "$status"
fi

if [[ -n $save ]]; then
    te_native_timed 'baseline save' "$PYTHON" -I scripts/native-sdk-baseline.py save "$candidate" "$checks" "$save" "${languages[@]}"
fi
