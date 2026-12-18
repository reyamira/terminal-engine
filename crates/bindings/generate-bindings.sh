#!/usr/bin/env bash
set -euo pipefail
binding_root="$(cd -P "$(dirname "$0")" && pwd)"
usage() {
    cat <<'HELP'
Usage: generate-bindings.sh [--features FEATURES] [--remote|--device|--directory] [--out-dir DIR] [--profile debug|release] [--library FILE] LANGUAGE...
Languages: python swift kotlin
Build once, then generate each language below DIR (default: target/bindings).
--remote includes the optional remote client API when building the library.
--device includes the typed local application client; --directory also includes directory lookup.
--features accepts a comma-separated Cargo feature list in addition to bindgen.
--library reuses a built library and requires an existing bindgen executable.
BINDGEN_BIN overrides the Swift/Kotlin generator. Generated files stay outside source.
Python builds an isolated, patched generator from the locked UniFFI source archive.
It requires patch and an updated Python 3.11+ with tarfile extraction-filter support.
The native library keeps its upstream UniFFI version.
Fresh builds reject Cargo target configurations that change the host artifact directory.
HELP
}
languages=()
profile=release
out_dir=
library=
features=bindgen
while (($#)); do
    case "$1" in
        --help|-h) usage; exit 0 ;;
        --remote) features+=,remote; shift ;;
        --device) features+=,device; shift ;;
        --directory) features+=,directory; shift ;;
        --features)
            (($# >= 2)) && [[ -n "$2" ]] || { usage >&2; exit 2; }
            features+=",$2"; shift 2 ;;
        --out-dir|--profile|--library)
            (($# >= 2)) || { usage >&2; exit 2; }
            case "$1" in
                --out-dir) out_dir="$2" ;;
                --profile) profile="$2" ;;
                --library) library="$2" ;;
            esac
            shift 2 ;;
        python|swift|kotlin) languages+=("$1"); shift ;;
        *) echo "Unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done
((${#languages[@]})) || { usage >&2; exit 2; }
[[ "$profile" == debug || "$profile" == release ]] || { echo "Profile must be debug or release." >&2; exit 2; }
# Resolve caller-relative paths before entering the workspace.
[[ -z "$out_dir" || "$out_dir" == /* ]] || out_dir="$PWD/$out_dir"
[[ -z "$library" || "$library" == /* ]] || library="$PWD/$library"
[[ -z "${CARGO_TARGET_DIR:-}" || "$CARGO_TARGET_DIR" == /* ]] || export CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR"
manifest="$(cargo locate-project --workspace --manifest-path "$binding_root/Cargo.toml" --message-format plain)"
cd -P "$(dirname "$manifest")"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/graphics}"
if [[ -z "${GHOSTTY_SOURCE_ARCHIVE:-}" && -f "$PWD/target/sources/ghostty.tar.gz" ]]; then
    export GHOSTTY_SOURCE_ARCHIVE="$PWD/target/sources/ghostty.tar.gz"
fi
if [[ -z "${GHOSTTY_ZIG_SYSTEM_DIR:-}" && -d "$PWD/target/sources/deps" ]]; then
    export GHOSTTY_ZIG_SYSTEM_DIR="$PWD/target/sources/deps"
fi
out_dir="${out_dir:-$PWD/target/bindings}"
case "$(uname -s)" in
    Linux) library_name=libterminal_engine_bindings.so ;;
    Darwin) library_name=libterminal_engine_bindings.dylib ;;
    *) echo "This generator wrapper supports Linux and macOS." >&2; exit 2 ;;
esac
if [[ -z "$library" ]]; then
    build_flags=()
    [[ "$profile" != release ]] || build_flags+=(--release)
    artifacts="$(cargo build --locked --manifest-path "$binding_root/Cargo.toml" --features "$features" "${build_flags[@]}" --message-format=json-render-diagnostics | "${PYTHON:-python3}" -c '
import json, pathlib, sys
expected = (pathlib.Path(sys.argv[1]) / sys.argv[2]).resolve()
library = bindgen = None
for line in sys.stdin:
    event = json.loads(line)
    if event["reason"] != "compiler-artifact":
        continue
    name = event["target"]["name"]
    if name == "terminal_engine_bindings":
        library = next((pathlib.Path(p) for p in event["filenames"]
                        if p.endswith((".so", ".dylib"))), None)
    elif name == "terminal-engine-bindgen":
        bindgen = pathlib.Path(event["executable"]) if event.get("executable") else None
if library is None or bindgen is None:
    sys.exit("Cargo did not emit the binding library and generator")
if any(path.resolve().parent != expected for path in (library, bindgen)):
    sys.exit("Host bindings require the default Cargo host artifact directory; remove build.target/CARGO_BUILD_TARGET")
print(library)
print(bindgen)
' "$CARGO_TARGET_DIR" "$profile")"
    library="${artifacts%%$'\n'*}"
    generated_bindgen="${artifacts#*$'\n'}"
fi
bindgen="${BINDGEN_BIN:-${generated_bindgen:-$CARGO_TARGET_DIR/$profile/terminal-engine-bindgen}}"
[[ -x "$bindgen" && -f "$library" ]] || { echo "Missing bindgen executable or shared library; build without --library first." >&2; exit 2; }
mkdir -p "$out_dir"
python_bindgen=
if [[ " ${languages[*]} " == *" python "* ]]; then
    python_bindgen="$("${PYTHON:-python3}" "$binding_root/python/build-bindgen.py" --target-dir "$CARGO_TARGET_DIR")"
fi
for language in "${languages[@]}"; do
    destination="$out_dir/$language"
    mkdir -p "$destination"
    language_bindgen="$bindgen"
    [[ "$language" != python ]] || language_bindgen="$python_bindgen"
    "$language_bindgen" generate --library "$library" --language "$language" --no-format --out-dir "$destination" >&2
    if [[ "$language" == python ]]; then
        mkdir -p "$destination/uniffi-source"
        cp "${python_bindgen%/*}/upstream.crate" "$destination/uniffi-source/"
        cp "$binding_root/python/uniffi-bulk.patch" "$destination/uniffi-source/"
        cp "$binding_root/python/uniffi-NOTICE" "$destination/uniffi-source/NOTICE"
        cp "$binding_root/../native/libghostty-vt-sys/licenses/MPL-2.0" "$destination/uniffi-source/"
    fi
    # Keep each generated API paired with its library across later Cargo builds.
    temporary_library="$(mktemp "$destination/.native-library.XXXXXX")"
    trap 'rm -f -- "$temporary_library"' EXIT
    cp -p "$library" "$temporary_library"
    mv -f "$temporary_library" "$destination/$library_name"
    trap - EXIT
done
printf '%s\n' "$out_dir"
