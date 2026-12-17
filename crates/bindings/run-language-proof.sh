#!/usr/bin/env bash
set -euo pipefail
binding_root="$(cd -P "$(dirname "$0")" && pwd)"
usage() {
    cat <<'HELP'
Usage: run-language-proof.sh python|swift|kotlin [GENERATOR_OPTIONS...]
Run a focused real-PTY proof with bindings from generate-bindings.sh.
Swift requires swiftc. Kotlin requires kotlinc, java, and JNA_JAR pointing to JNA.
No compiler or runtime dependency is downloaded. Proofs require /bin/sh and POSIX PTYs.
GENERATOR_OPTIONS include --library FILE, --out-dir DIR, and --profile debug|release.
HELP
}
case "${1:-}" in
    --help|-h) usage; exit 0 ;;
    python|swift|kotlin) language="$1"; shift ;;
    *) usage >&2; exit 2 ;;
esac
require() { command -v "$1" >/dev/null || { echo "Missing required tool: $1" >&2; exit 2; }; }
case "$language" in
    python) require python3 ;;
    swift) require swiftc ;;
    kotlin)
        require kotlinc
        require java
        [[ -f "${JNA_JAR:-}" ]] || { echo "Set JNA_JAR to an existing JNA runtime jar required by UniFFI Kotlin." >&2; exit 2; }
        [[ "$JNA_JAR" == /* ]] || export JNA_JAR="$PWD/$JNA_JAR"
        ;;
esac
generated="$("$binding_root/generate-bindings.sh" "$language" "$@")"
destination="$generated/$language"
case "$language" in
    python)
        PYTHONPATH="$destination${PYTHONPATH:+:$PYTHONPATH}" python3 "$binding_root/python/proof.py"
        PYTHONPATH="$destination${PYTHONPATH:+:$PYTHONPATH}" python3 "$binding_root/python/contracts.py"
        ;;
    swift)
        swiftc -parse-as-library -I "$destination" \
            -Xcc "-fmodule-map-file=$destination/terminal_engine_bindingsFFI.modulemap" \
            -L "$destination" -lterminal_engine_bindings \
            "$destination/terminal_engine_bindings.swift" "$binding_root/swift/proof.swift" \
            -o "$destination/proof"
        LD_LIBRARY_PATH="$destination${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
            DYLD_LIBRARY_PATH="$destination${DYLD_LIBRARY_PATH:+:$DYLD_LIBRARY_PATH}" "$destination/proof"
        ;;
    kotlin)
        kotlinc -classpath "$JNA_JAR" \
            "$destination/uniffi/terminal_engine_bindings/terminal_engine_bindings.kt" \
            "$binding_root/kotlin/proof.kt" -include-runtime -d "$destination/proof.jar"
        java "-Djna.library.path=$destination" -cp "$destination/proof.jar:$JNA_JAR" ProofKt
        ;;
esac
