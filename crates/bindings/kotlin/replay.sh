#!/usr/bin/env bash
# Run this compiled Kotlin/JVM client. scripts/replay-native-client.sh sets the inputs.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
export TERMINAL_ENGINE_CONFORMANCE_FIXTURE="$here/local-pty.tsv"
# The JAR also embeds the library it was packaged with. Load the installed one.
run=(java "-Duniffi.component.terminal_engine_bindings.libraryOverride=$here/lib/libterminal_engine_interop.so.1"
    -cp "$here/proofs.jar:$here/terminal-engine.jar:$here/jna.jar")
"${run[@]}" ApiParity
"${run[@]}" ProofKt
"$REMOTE_FIXTURE" "${run[@]}" RemoteProof
"$PYTHON" "$DEVICE_FIXTURE" "${run[@]}" DeviceProof
