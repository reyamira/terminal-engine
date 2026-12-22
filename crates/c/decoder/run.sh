#!/usr/bin/env bash
# Compile only the consumer harness; never build or replace the supplied SDK.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
usage() {
    cat <<'USAGE'
Usage: bash crates/c/decoder/run.sh --library LIBRARY [OPTIONS]

Run bounded, deterministic decoder properties against a real Linux SDK library.
Read the schema from that library. Do not launch PTYs or use network services.
Linux seccomp blocks executable launches and network sockets during all cases.

  --seed INTEGER    Reproduce a corpus (decimal or 0x-prefixed; default 0x54454445434f4445)
  --rounds INTEGER  Mutation rounds per method seed, 0..512 (default 32)
  --report FILE     Write the JSON success report to FILE instead of stdout
  --sanitize        Enable AddressSanitizer and UndefinedBehaviorSanitizer in C
  --help            Show this help

CC, CFLAGS and LDFLAGS configure the consumer compiler. PYTHON selects Python 3.
Sanitizers cover the C consumer. Supply an instrumented library to cover Rust.
No property failure produces a success report. Diagnostics identify the case.
USAGE
}
library='' seed=0x54454445434f4445 rounds=32 report='' sanitize=false
while (($#)); do
    case $1 in
        --library|--seed|--rounds|--report)
            (($# >= 2)) || { usage >&2; exit 2; }
            case $1 in
                --library) library=$2 ;;
                --seed) seed=$2 ;;
                --rounds) rounds=$2 ;;
                --report) report=$2 ;;
            esac
            shift 2 ;;
        --sanitize) sanitize=true; shift ;;
        --help|-h) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done
[[ -n $library && -f $library ]] || { usage >&2; exit 2; }
[[ $(uname -s) == Linux ]] || { echo 'The decoder sandbox requires Linux.' >&2; exit 2; }
library=$(realpath -- "$library")
libdir=$(dirname "$library")
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
compiler=${CC:-cc}
flags=(-std=c11 -Wall -Wextra -Werror -O1 -g -I"$here/.." -I"$work")
if $sanitize; then
    flags+=("-fsanitize=address,undefined" -fno-sanitize-recover=all -fno-omit-frame-pointer)
fi
extra_cflags=() extra_ldflags=()
read -r -a extra_cflags <<< "${CFLAGS:-}"
read -r -a extra_ldflags <<< "${LDFLAGS:-}"
compile() {
    "$compiler" "${flags[@]}" "${extra_cflags[@]}" "$here/proof.c" "$library" \
        -Xlinker -rpath -Xlinker "$libdir" "${extra_ldflags[@]}" "$@"
}
compile -DDECODER_SCHEMA_ONLY -Wno-unused-function -Wno-unused-variable -o "$work/schema"
"$work/schema" "$work/schema.json"
"${PYTHON:-python3}" -I "$here/generate.py" "$work/schema.json" "$work/corpus.h" \
    --seed "$seed" --rounds "$rounds"
compile -o "$work/decoder-proof"
printf 'Decoder properties: seed=%s rounds=%s sanitize=%s\n' "$seed" "$rounds" "$sanitize" >&2
args=()
if [[ -n $report ]]; then args+=(--report "$report"); fi
"$work/decoder-proof" "${args[@]}"
