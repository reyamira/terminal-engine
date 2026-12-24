#!/usr/bin/env bash
set -euo pipefail
usage() {
    echo 'Usage: bash crates/bindings/kotlin/client.sh SDK_PREFIX EMPTY_OUTPUT_DIR PACKAGE_JAR' >&2
    echo 'Compile the consumer of one distribution JAR in EMPTY_OUTPUT_DIR/client.' >&2
    echo 'Linux x86_64 glibc only. All paths must be absolute. Requires JNA_JAR and kotlinc. PYTHON defaults to python3.' >&2
}
[[ $# == 3 ]] || { usage; exit 2; }
for path in "$1" "$2"; do
    [[ $path == /* && -d $path ]] || { usage; exit 2; }
done
bindings=$(cd -P "$(dirname "$0")/.." && pwd)
root=$(cd "$bindings/../.." && pwd)
sdk=$1
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'Output must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'Output directory must be empty.' >&2; exit 2; }
[[ $(uname -s):$(uname -m) == Linux:x86_64 ]] && getconf GNU_LIBC_VERSION >/dev/null || {
    echo 'Kotlin distribution validation requires Linux x86_64 glibc.' >&2; exit 2;
}
PYTHON=${PYTHON:-python3}
for tool in "$PYTHON" kotlinc; do
    command -v "$tool" >/dev/null || { echo "Missing required tool: $tool" >&2; exit 2; }
done
[[ -f ${JNA_JAR:-} ]] || { usage; exit 2; }
JNA_JAR=$(realpath "$JNA_JAR")
kotlin_home=$(cd "$(dirname "$(readlink -f "$(command -v kotlinc)")")/.." && pwd -P)
[[ -d $kotlin_home/license ]] || { echo 'The Kotlin compiler distribution must include its license directory.' >&2; exit 2; }

build=$out/build
client=$build/client
mkdir -p "$build/consumer" "$client/notices"
distribution=$("$PYTHON" -I "$root/scripts/native_distributions.py" retain kotlin "$3" "$sdk" "$build/packages")
# The consumer compiles against the distribution JAR, without generated SDK sources.
cp "$distribution" "$client/terminal-engine.jar"
# JNA is a separate runtime dependency; do not redistribute the installed JAR.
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
"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
