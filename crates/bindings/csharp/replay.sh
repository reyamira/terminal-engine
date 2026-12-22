#!/usr/bin/env bash
# Run this published C# client. scripts/replay-native-client.sh sets the inputs.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
# Use a newer major runtime only if the client's own version is not installed.
export DOTNET_ROLL_FORWARD=Major
run=(dotnet "$here/Proof.dll")
"${run[@]}" parity "$here/schema.json"
BINDING_PARENT_ONLY=must-not-leak "${run[@]}" local "$here/local-pty.tsv"
"$REMOTE_FIXTURE" "${run[@]}" remote
"$PYTHON" "$DEVICE_FIXTURE" "${run[@]}" device
