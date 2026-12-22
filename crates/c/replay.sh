#!/usr/bin/env bash
# Run this compiled C client. scripts/replay-native-client.sh sets the inputs.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
scratch=$2
for client in c-proof sdk-proof contract; do
    ldd "$here/bin/$client" | grep -F "$here/bin/../lib/libterminal_engine_interop.so.1" >/dev/null \
        || { echo "$client did not load the installed library" >&2; exit 1; }
done
"$here/bin/c-proof"
"$here/bin/sdk-proof" --directory
"$here/bin/contract" local
"$REMOTE_FIXTURE" "$here/bin/contract" remote "$scratch"
"$PYTHON" "$DEVICE_FIXTURE" "$here/bin/contract" device
