#!/usr/bin/env bash
# Run this compiled Swift client. scripts/replay-native-client.sh sets the inputs.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
library=libterminal_engine_interop.so.1
# Exercise the package's $ORIGIN paths, not a loader environment override.
# Use the installed Swift runtime; do not redistribute toolchain libraries here.
unset LD_LIBRARY_PATH LD_PRELOAD
export TERMINAL_ENGINE_CONFORMANCE_FIXTURE="$here/local-pty.tsv"
for proof in LocalProof RemoteProof DeviceProof libTerminalEngine.so; do
    ldd "$here/bin/$proof" | grep -F "$library => $here/bin/../lib/$library (" >/dev/null \
        || { echo "$proof did not load the installed library" >&2; exit 1; }
done
"$here/bin/LocalProof"
"$REMOTE_FIXTURE" "$here/bin/RemoteProof"
"$PYTHON" "$DEVICE_FIXTURE" "$here/bin/DeviceProof"
