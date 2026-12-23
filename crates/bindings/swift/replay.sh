#!/usr/bin/env bash
# Run this compiled Swift client. scripts/replay-native-client.sh sets the inputs.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
library=libterminal_engine_interop.so.1
runner=()
# Fresh package proofs use their own RUNPATH. Only archived replay uses this adapter.
if [[ ${1:-} == --client ]]; then
    [[ $# == 4 && $3 == --runtime-path ]] || { echo 'Expected --client DIR --runtime-path PATHS' >&2; exit 2; }
    here=$(cd -P "$2" && pwd)
    [[ -n $4 && $4 != :* && $4 != *: && $4 != *::* ]] || { echo 'Swift runtime paths must not include the current directory.' >&2; exit 2; }
    IFS=: read -r -a runtime_paths <<< "$4"
    for path in "${runtime_paths[@]}"; do
        [[ $path == /* && -d $path ]] || { echo "Invalid Swift runtime directory: $path" >&2; exit 2; }
    done
    loader=$(LC_ALL=C readelf --program-headers "$here/bin/LocalProof" |
        sed -n 's/.*\[Requesting program interpreter: \(.*\)\]/\1/p')
    [[ $loader == /* && -x $loader ]] || { echo 'Cannot find the archived Swift ELF interpreter.' >&2; exit 2; }
    runner=("$loader" --library-path "$4")
fi
# Exercise the package's $ORIGIN paths, not a loader environment override.
# Use the installed Swift runtime; do not redistribute toolchain libraries here.
unset LD_LIBRARY_PATH LD_PRELOAD
export TERMINAL_ENGINE_CONFORMANCE_FIXTURE="$here/local-pty.tsv"
for proof in LocalProof RemoteProof DeviceProof; do
    if ((${#runner[@]})); then
        "${runner[@]}" --list "$here/bin/$proof"
    else
        ldd "$here/bin/$proof"
    fi | grep -F "$library => $here/bin/../lib/$library (" >/dev/null \
        || { echo "$proof did not load the installed library" >&2; exit 1; }
done
"${runner[@]}" "$here/bin/LocalProof"
"$REMOTE_FIXTURE" "${runner[@]}" "$here/bin/RemoteProof"
"$PYTHON" "$DEVICE_FIXTURE" "${runner[@]}" "$here/bin/DeviceProof"
