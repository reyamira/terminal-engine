#!/usr/bin/env bash
# Run this compiled Go client. scripts/replay-native-client.sh sets the inputs.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
library=libterminal_engine_interop.so.1
export LD_LIBRARY_PATH="$here/lib"
ldd "$here/bin/native-proof" | grep -F "$library => $here/lib/$library (" >/dev/null \
    || { echo 'native-proof did not load the installed library' >&2; exit 1; }
# Each fixture creates a new host. No permission or transport state carries over.
"$here/bin/native-proof" local "$here/schema.json"
"$REMOTE_FIXTURE" "$here/bin/native-proof" remote "$here/schema.json"
"$PYTHON" "$DEVICE_FIXTURE" "$here/bin/native-proof" device "$here/schema.json"
