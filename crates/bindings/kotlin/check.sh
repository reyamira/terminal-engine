#!/usr/bin/env bash
set -euo pipefail
usage() {
    echo 'Usage: bash crates/bindings/kotlin/check.sh SDK_PREFIX EMPTY_OUTPUT_DIR REPLACEMENT_SDK_PREFIX [PACKAGE_ARCHIVE]' >&2
    echo 'Linux x86_64 glibc only. Requires PYTHON, JNA_JAR, REMOTE_FIXTURE, DEVICE_BIN, kotlinc and java.' >&2
}
[[ $# == 3 || $# == 4 ]] || { usage; exit 2; }
for path in "${@:1:3}"; do
    [[ $path == /* && -d $path ]] || { usage; exit 2; }
done
if [[ $# == 4 ]]; then
    [[ $4 == /* && -f $4 && ! -L $4 ]] || { echo 'PACKAGE_ARCHIVE must be an absolute regular file.' >&2; exit 2; }
fi
bindings=$(cd -P "$(dirname "$0")/.." && pwd)
root=$(cd "$bindings/../.." && pwd)
sdk=$1 replacement=$3
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'Output must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'Output directory must be empty.' >&2; exit 2; }
[[ $(uname -s):$(uname -m) == Linux:x86_64 ]] && getconf GNU_LIBC_VERSION >/dev/null || {
    echo 'Kotlin distribution validation requires Linux x86_64 glibc.' >&2; exit 2;
}
export PYTHON=${PYTHON:-python3}
for tool in "$PYTHON" kotlinc java; do
    command -v "$tool" >/dev/null || { echo "Missing required tool: $tool" >&2; exit 2; }
done
[[ -f ${JNA_JAR:-} ]] || { usage; exit 2; }
JNA_JAR=$(realpath "$JNA_JAR")
export JNA_JAR
PYTHON=$(command -v "$PYTHON")
for name in REMOTE_FIXTURE DEVICE_BIN; do
    [[ ${!name:-} == /* && -x ${!name} ]] || { echo "$name must be an absolute executable path." >&2; exit 2; }
done
export REMOTE_FIXTURE DEVICE_BIN DEVICE_FIXTURE="$root/scripts/native-device-fixture.py"
kotlin_home=$(cd "$(dirname "$(readlink -f "$(command -v kotlinc)")")/.." && pwd -P)
[[ -d $kotlin_home/license ]] || { echo 'The Kotlin compiler distribution must include its license directory.' >&2; exit 2; }

build=$out/build
client=$build/client
mkdir -p "$build/consumer" "$client" "$out/packages"
if [[ $# == 4 ]]; then
    distribution=$("$PYTHON" -I "$root/scripts/native_distributions.py" retain kotlin "$4" "$sdk" "$out/packages")
else
    bash "$bindings/package-native.sh" kotlin --directory \
        --library "$sdk/lib/libterminal_engine_interop.so.1" --out-dir "$build/generated"
    install -m644 "$build/generated/"terminal-engine-kotlin-*-x86_64-unknown-linux-gnu.jar "$out/packages/"
    distribution=$(echo "$out/packages/"*.jar)
fi
cp "$distribution" "$client/terminal-engine.jar"
# The consumer compiles against the preserved JAR, without generated SDK sources.
rm -rf -- "$build/generated"
# JNA is a separate runtime dependency; do not redistribute the installed JAR.
mkdir -p "$client/notices"
cp -R "$kotlin_home/license" "$client/notices/kotlin"
cp "$bindings/conformance/local-pty.tsv" "$bindings/kotlin/replay.sh" "$sdk/schema.json" "$client/"
cp "$bindings"/kotlin/{proof,remote-proof,device-proof}.kt "$build/consumer/"
"$PYTHON" -I "$bindings/kotlin/parity.py" "$sdk/schema.json" "$build/consumer/api-parity.kt"
kotlin_compiler=(kotlinc)
if [[ ${TE_CI_KOTLIN_SINGLE:-0} == 1 ]]; then
    kotlin_compiler+=(-J-XX:ActiveProcessorCount=1)
fi
compile_proofs() {
    "${kotlin_compiler[@]}" -jvm-target 1.8 -classpath "$client/terminal-engine.jar:$JNA_JAR" "$build/consumer/"*.kt \
        -include-runtime -d "$client/proofs.jar"
}
# shellcheck source=scripts/native-client-cache.sh
source "$root/scripts/native-client-cache.sh"
te_client_cached --label kotlin/proofs --base "$client" --output proofs.jar \
    --input "$client/terminal-engine.jar" --input "$build/consumer" --input "$JNA_JAR" \
    --input "$bindings/kotlin/check.sh" --tool 'kotlinc -version' --tool 'java -version' \
    -- compile_proofs
"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
# Exercise the embedded library before testing unchanged-client native replacement.
scratch=$(mktemp -d "$out/.embedded.XXXXXXXX")
trap 'rm -rf -- "$scratch"' EXIT
(
    unset LD_LIBRARY_PATH LD_PRELOAD PYTHONPATH PYTHONHOME
    unset TERMINAL_ENGINE_LIBRARY TERMINAL_ENGINE_SDK_PREFIX
    unset JAVA_TOOL_OPTIONS _JAVA_OPTIONS JDK_JAVA_OPTIONS CLASSPATH
    cd "$scratch"
    bash "$out/client/replay.sh" --embedded
)
rm -rf -- "$scratch"
trap - EXIT
bash "$root/scripts/replay-native-client.sh" "$out/client" "$sdk" "$replacement"
cmp "$distribution" "$out/client/terminal-engine.jar"
echo 'Kotlin preserved JAR, independent API parity, embedded local/remote/device proofs, and unchanged-client replacement: passed'
