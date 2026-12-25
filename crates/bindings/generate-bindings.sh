#!/usr/bin/env bash
set -euo pipefail
binding_root=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$binding_root/../.." && pwd)
usage() {
    cat <<'HELP'
Usage: generate-bindings.sh [--features FEATURES] [--remote|--device|--directory] [--out-dir DIR] [--profile debug|release] [--library FILE] python
Generate the Python client and its C library in DIR/python (default DIR: target/bindings).
Print DIR. Requires Linux x86-64 and Python 3.11+.
--remote includes direct remote clients. --device adds approved application clients.
--directory includes both and directory lookup. --features accepts comma-separated names.
--library uses an existing trusted native SDK library and checks requested features.
Packages for Node and Go have their own scripts: typescript/package.sh and go/package.py.
HELP
}
features=()
profile=release
out_dir=$root/target/bindings
library='' language=''
while (($#)); do
    case $1 in
        --help|-h) usage; exit 0 ;;
        --remote|--device|--directory) features+=("${1#--}"); shift ;;
        --features) features+=("${2:?missing features}"); shift 2 ;;
        --out-dir) out_dir=${2:?missing output directory}; shift 2 ;;
        --profile) profile=${2:?missing profile}; shift 2 ;;
        --library) library=${2:?missing library}; shift 2 ;;
        python) language=$1; shift ;;
        *) usage >&2; exit 2 ;;
    esac
done
[[ -n $language ]] || { usage >&2; exit 2; }
[[ $profile == debug || $profile == release ]] || { usage >&2; exit 2; }
python=${PYTHON:-python3}
requested=$(IFS=,; echo "${features[*]}")
# Local sessions are always present and are not a Cargo feature.
requested=$(printf '%s' "$requested" | tr ',' '\n' | sed '/^local$/d' | paste -sd, -)
mkdir -p "$out_dir/python"
out_dir=$(cd "$out_dir" && pwd -P)
stage=$(mktemp -d "$out_dir/.python.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
if [[ -n $library ]]; then
    cp -L "$library" "$stage/libterminal_engine_bindings.so"
else
    bash "$root/crates/c/build-library.sh" "$profile" "$requested" "$stage/libterminal_engine_bindings.so"
fi
"$python" -I "$root/crates/c/schema.py" dump "$stage/libterminal_engine_bindings.so" "$stage/_schema.json" --features "$requested"
"$python" -I "$binding_root/python/generate.py" "$stage/_schema.json" "$stage" >&2
mv -f "$stage/"* "$out_dir/python/"
printf '%s\n' "$out_dir"
