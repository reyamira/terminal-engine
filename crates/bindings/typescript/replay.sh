#!/usr/bin/env bash
# Run this installed Node.js client. scripts/replay-native-client.sh sets the inputs.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
# Replacement replay uses the stable library slot. A fresh install needs no override.
if [[ ${1:-} != --bundled ]]; then
  export TERMINAL_ENGINE_SDK_PREFIX=$here
fi
node "$here/dist/proof.js" local "$here/schema.json"
"$REMOTE_FIXTURE" node "$here/dist/proof.js" remote
"$PYTHON" "$DEVICE_FIXTURE" node "$here/dist/proof.js" device
