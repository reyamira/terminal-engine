#!/usr/bin/env bash
set -euo pipefail
usage() {
    echo 'Usage: bash crates/bindings/kotlin/check.sh SDK_PREFIX EMPTY_OUTPUT_DIR REPLACEMENT_SDK_PREFIX' >&2
    echo 'All paths must be absolute. Requires PYTHON, JNA_JAR, REMOTE_FIXTURE, DEVICE_BIN, kotlinc and java.' >&2
}
[[ $# == 3 ]] || { usage; exit 2; }
for path in "$@"; do
    [[ $path == /* && -d $path ]] || { usage; exit 2; }
done
bindings=$(cd -P "$(dirname "$0")/.." && pwd)
root=$(cd "$bindings/../.." && pwd)
sdk=$1 replacement=$3
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'Output must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'Output directory must be empty.' >&2; exit 2; }
export PYTHON=${PYTHON:-python3}
for tool in "$PYTHON" kotlinc java; do
    command -v "$tool" >/dev/null || { echo "Missing required tool: $tool" >&2; exit 2; }
done
[[ -f ${JNA_JAR:-} ]] || { usage; exit 2; }
JNA_JAR=$(realpath "$JNA_JAR")
export JNA_JAR
kotlin_home=$(cd "$(dirname "$(readlink -f "$(command -v kotlinc)")")/.." && pwd -P)
[[ -d $kotlin_home/license ]] || { echo 'The Kotlin compiler distribution must include its license directory.' >&2; exit 2; }

build=$out/build
client=$build/client
mkdir -p "$build/consumer" "$client"
package=$(bash "$bindings/package-native.sh" kotlin --directory \
    --library "$sdk/lib/libterminal_engine_interop.so.1" --out-dir "$build/generated")
cp "$package/terminal-engine.jar" "$client/"
# JNA includes native binaries with their own redistribution terms. Use the installed jar.
mkdir -p "$client/notices"
cp -R "$kotlin_home/license" "$client/notices/kotlin"
cp "$bindings/conformance/local-pty.tsv" "$bindings/kotlin/replay.sh" "$sdk/schema.json" "$client/"
cp "$bindings"/kotlin/{proof,remote-proof,device-proof}.kt "$build/consumer/"
"$PYTHON" -I "$bindings/kotlin/parity.py" "$sdk/schema.json" "$build/consumer/api-parity.kt"
kotlin_compiler=(kotlinc)
if [[ ${TE_CI_KOTLIN_SINGLE:-0} == 1 ]]; then
    kotlin_compiler+=(-J-XX:ActiveProcessorCount=1)
fi
"${kotlin_compiler[@]}" -jvm-target 1.8 -classpath "$client/terminal-engine.jar:$JNA_JAR" "$build/consumer/"*.kt \
    -include-runtime -d "$client/proofs.jar"
# The replay always replaces the library. First load the copy in the JAR.
java -cp "$client/proofs.jar:$client/terminal-engine.jar:$JNA_JAR" ApiParity

"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
bash "$root/scripts/replay-native-client.sh" "$out/client" "$sdk" "$replacement"
echo 'Kotlin installed package, API parity, local, remote and device proofs, and unchanged-client replacement: passed'
