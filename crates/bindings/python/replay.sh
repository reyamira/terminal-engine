#!/usr/bin/env bash
# Run this generated Python client. scripts/replay-native-client.sh sets the inputs.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
sdk=$1
# -I ignores PYTHONDONTWRITEBYTECODE. -B keeps the client unchanged.
run=("$PYTHON" -I -B "$here/run.py" "$here/module")
"${run[@]}" "$here/proofs/parity.py" "$here/schema.json" "$sdk/schema.json" "$here/module"
"${run[@]}" "$here/proofs/proof.py"
"${run[@]}" "$here/proofs/contracts.py"
"$REMOTE_FIXTURE" "${run[@]}" "$here/proofs/remote-proof.py"
"${run[@]}" "$here/proofs/device-proof.py" "$DEVICE_BIN"
