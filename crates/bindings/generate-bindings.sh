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
BINDGEN_BIN overrides the generator executable. Generated files stay outside source.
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
    cargo build --manifest-path "$binding_root/Cargo.toml" --features "$features" "${build_flags[@]}" >&2
    library="$CARGO_TARGET_DIR/$profile/$library_name"
fi
bindgen="${BINDGEN_BIN:-$CARGO_TARGET_DIR/$profile/terminal-engine-bindgen}"
[[ -x "$bindgen" && -f "$library" ]] || { echo "Missing bindgen executable or shared library; build without --library first." >&2; exit 2; }
mkdir -p "$out_dir"
for language in "${languages[@]}"; do
    destination="$out_dir/$language"
    mkdir -p "$destination"
    "$bindgen" generate --library "$library" --language "$language" --no-format --out-dir "$destination" >&2
    ln -sfn "$library" "$destination/$library_name"
done
printf '%s\n' "$out_dir"
