#!/usr/bin/env bash
set -euo pipefail
binding_root=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$binding_root/../.." && pwd)
usage() {
    cat <<'HELP'
Usage: generate-bindings.sh [--features FEATURES] [--remote|--device|--directory] [--out-dir DIR] [--profile debug|release] [--library FILE] LANGUAGE...
Languages: python swift kotlin. Requires Python 3.11+.
Build one local C library and generate clients in DIR (default: target/bindings).
--remote includes direct remote clients. --device adds approved application clients.
--directory includes both and directory lookup. --features accepts comma-separated names.
--library uses an existing trusted native SDK library and checks requested features.
HELP
}
languages=()
features=()
profile=release
out_dir=$root/target/bindings
library=''
while (($#)); do
    case $1 in
        --help|-h) usage; exit 0 ;;
        --remote|--device|--directory) features+=("${1#--}"); shift ;;
        --features) features+=("${2:?missing features}"); shift 2 ;;
        --out-dir) out_dir=${2:?missing output directory}; shift 2 ;;
        --profile) profile=${2:?missing profile}; shift 2 ;;
        --library) library=${2:?missing library}; shift 2 ;;
        python|swift|kotlin) languages+=("$1"); shift ;;
        *) usage >&2; exit 2 ;;
    esac
done
((${#languages[@]})) || { usage >&2; exit 2; }
[[ $profile == debug || $profile == release ]] || { usage >&2; exit 2; }
case $(uname -s) in
    Linux) library_name=libterminal_engine_bindings.so ;;
    Darwin) library_name=libterminal_engine_bindings.dylib ;;
    *) echo 'Native packages require Linux or macOS.' >&2; exit 2 ;;
esac
python=${PYTHON:-python3}
requested=$(IFS=,; echo "${features[*]}")
if [[ -n $requested ]]; then
    IFS=, read -r -a requested_features <<< "$requested"
    features=()
    for feature in "${requested_features[@]}"; do
        case $feature in
            local) ;;
            remote|device|directory) features+=("$feature") ;;
            *) echo "Unknown native SDK feature: $feature" >&2; exit 2 ;;
        esac
    done
    requested=$(IFS=,; echo "${features[*]}")
fi
mkdir -p "$out_dir"
out_dir=$(cd "$out_dir" && pwd -P)
stage=$(mktemp -d "$out_dir/.sdk.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
if [[ -n $library ]]; then
    cp -L "$library" "$stage/$library_name"
else
    bash "$root/crates/c/build-library.sh" "$profile" "$requested" "$stage/$library_name"
fi
"$python" -I "$root/crates/c/schema.py" dump "$stage/$library_name" "$stage/schema.json" --features "$requested"
for language in "${languages[@]}"; do
    destination=$out_dir/$language
    mkdir -p "$stage/$language" "$destination"
    cp "$stage/$library_name" "$stage/$language/"
    "$python" -I "$binding_root/$language/generate.py" "$stage/schema.json" "$stage/$language" >&2
    mv -f "$stage/$language/"* "$destination/"
done
printf '%s\n' "$out_dir"
