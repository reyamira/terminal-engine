#!/usr/bin/env bash
# Run this installed Node.js client. scripts/replay-native-client.sh sets the inputs.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
# The package loads lib/libterminal_engine_interop.so.1 from this prefix.
export TERMINAL_ENGINE_SDK_PREFIX=$here
node "$here/dist/proof.js" local "$here/schema.json"
"$REMOTE_FIXTURE" node "$here/dist/proof.js" remote
"$PYTHON" "$DEVICE_FIXTURE" node "$here/dist/proof.js" device
