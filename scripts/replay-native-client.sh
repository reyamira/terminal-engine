#!/usr/bin/env bash
# Run one compiled SDK client, unchanged, against one or more native SDKs.
set -euo pipefail
root=$(cd -P "$(dirname "$0")/.." && pwd)
usage() {
    cat <<'HELP'
Usage: bash scripts/replay-native-client.sh CLIENT_DIR SDK_PREFIX...
CLIENT_DIR contains a compiled client, its schema.json and its own replay.sh.
For each SDK, install only its shared library in CLIENT_DIR/lib. Then run
  replay.sh SDK_PREFIX EMPTY_SCRATCH_DIR
Each SDK can add declarations to the client's schema, but not change any.
Set REMOTE_FIXTURE and DEVICE_BIN to the absolute fixture executables.
Requires Python 3.11+ (PYTHON) and the client's language runtime.
For Kotlin, set JNA_JAR to the absolute path of the installed JNA jar.
For Swift, use a host with the matching Swift runtime installed.
For archived Swift at another installation path, set TE_SDK_SWIFT_RUNTIME_PATH to its runtime library directories.

Saved clients depend on this interface: the arguments above, lib/, PYTHON,
REMOTE_FIXTURE, DEVICE_BIN, DEVICE_FIXTURE, JNA_JAR and the variables that both fixtures
pass to their child. You can add to it. If you change it, increase FORMAT in
native-sdk-baseline.py.
HELP
}
fail() { echo "SDK client: $*" >&2; exit 1; }
(($# >= 2)) || { usage >&2; exit 2; }
client=$(cd "$1" && pwd -P)
shift
[[ -f $client/replay.sh && -f $client/schema.json ]] || fail "incomplete client: $client"
PYTHON=$(command -v "${PYTHON:-python3}") || fail 'PYTHON is not executable'
for name in PYTHON REMOTE_FIXTURE DEVICE_BIN; do
    [[ ${!name:-} == /* && -x ${!name} ]] || fail "$name must be an absolute executable path"
done
export PYTHON REMOTE_FIXTURE DEVICE_BIN DEVICE_FIXTURE=$root/scripts/native-device-fixture.py
export PYTHONDONTWRITEBYTECODE=1
# Only the client's own directories can supply its libraries.
unset LD_LIBRARY_PATH LD_PRELOAD PYTHONPATH PYTHONHOME
unset TERMINAL_ENGINE_LIBRARY TERMINAL_ENGINE_SDK_PREFIX

library=lib/libterminal_engine_interop.so.1
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
[[ ! -L $client/lib ]] || fail 'lib must be a directory, not a link'
mkdir -p "$client/lib"
# Everything except the replaced library: types, modes and link targets, then the content of the files.
manifest() {
    (cd "$client" && find . ! -path "./$library" -printf '%y %m %p -> %l\n' | LC_ALL=C sort &&
        find . -type f ! -path "./$library" -print0 | LC_ALL=C sort -z | xargs -0 sha256sum)
}
# The client loads the library directly or through its own links. Each link must lead to the replaced file.
require_library() {
    local link
    [[ -n $(find "$client/$library" -type f -perm 0755) ]] || fail 'the library is not a regular executable file'
    cmp "$1/$library" "$client/$library"
    while IFS= read -r -d '' link; do
        [[ $link -ef $client/$library ]] || fail "$link does not lead to the replaced library"
    done < <(find "$client" -type l -lname '*libterminal_engine_interop.so.1' -print0)
    # The Python module loads exactly this name.
    [[ ! -d $client/module || $client/module/libterminal_engine_bindings.so -ef $client/$library ]] ||
        fail 'the Python module does not load the replaced library'
}
# The wrapper of the 1.7.0 clients has no runtime option. It runs the same three proofs and loader checks as
# swift/replay.sh. An adapter must not skip a check of an archived wrapper, so other wrappers without it fail.
swift_1_7_wrapper=8c4469eed1f1818a8e2dae34c4bf062b25413ff15f0d238c63cf9ded3ff5aa04
swift_adapter() {
    if grep -qF -- '--runtime-path' "$client/replay.sh"; then
        printf '%s\n' "$client/replay.sh"
    elif [[ $(sha256sum < "$client/replay.sh") == "$swift_1_7_wrapper  -" ]]; then
        printf '%s\n' "$root/crates/bindings/swift/replay.sh"
    else
        fail 'no reviewed runtime adapter covers this archived Swift wrapper'
    fi
}

manifest > "$work/client.sha256"
for prefix in "$@"; do
    sdk=$(cd "$prefix" && pwd -P)
    echo "SDK client: $client with $sdk"
    "$PYTHON" -I "$root/crates/c/schema.py" check "$sdk/$library" "$sdk/schema.json" \
        --baseline "$client/schema.json" >/dev/null
    install -m755 "$sdk/$library" "$client/$library.new"
    mv -f "$client/$library.new" "$client/$library"
    require_library "$sdk"
    scratch=$(mktemp -d "$work/run.XXXXXXXX")
    if [[ -n ${TE_SDK_SWIFT_RUNTIME_PATH:-} && -f $client/bin/LocalProof ]] &&
        LC_ALL=C ldd "$client/bin/LocalProof" | grep -E 'libswift[^[:space:]]* => not found' >/dev/null; then
        # Keep archived binaries and scripts unchanged; adapt only runtime discovery.
        echo 'SDK client: using the installed Swift runtime for archived binaries'
        adapter=$(swift_adapter)
        (cd "$scratch" && bash "$adapter" --client "$client" --runtime-path "$TE_SDK_SWIFT_RUNTIME_PATH")
    else
        (cd "$scratch" && bash "$client/replay.sh" "$sdk" "$scratch")
    fi
    require_library "$sdk"
    manifest | diff -u "$work/client.sha256" - || fail 'the client changed during its run'
done
