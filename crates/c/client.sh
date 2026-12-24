#!/usr/bin/env bash
set -euo pipefail
here=$(cd -P "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$here/../.." && pwd)
usage() {
    cat <<'HELP'
Usage: bash crates/c/client.sh SDK_PREFIX EMPTY_OUTPUT_DIR
Build C clients against an installed SDK. Both paths must be absolute.
OUTPUT_DIR/client contains the compiled client, without any build files.
scripts/replay-native-client.sh runs it.
Requires C11, Python 3.11+ and GNU coreutils. PYTHON and CC are optional.
HELP
}
fail() { echo "C SDK client: $*" >&2; exit 1; }
if (($# != 2)); then usage >&2; exit 2; fi
for directory in "$@"; do
    [[ $directory == /* && -d $directory ]] || { usage >&2; exit 2; }
done
sdk=$1
out=$(cd "$2" && pwd -P)
[[ -z $(ls -A "$out") ]] || fail "output directory is not empty: $out"
export PYTHON=${PYTHON:-python3}
export LC_ALL=C
# Only the installed prefix can supply headers and the library.
unset LD_LIBRARY_PATH LD_PRELOAD CPATH C_INCLUDE_PATH LIBRARY_PATH
cmp "$here/terminal-engine-interop.h" "$sdk/include/terminal-engine-interop.h"

# Compile copies outside the checkout, so quoted includes cannot find its header.
source=$out/build/source
client=$out/build/client
mkdir -p "$source" "$client/bin"
cp "$here"/{c-proof.c,scenario.c,scenario.h,sdk-proof.c} "$here"/contract/*.[ch] "$source/"
"$PYTHON" -I "$here/contract/generate.py" "$sdk/schema.json" "$source"
compile() {
    local output=$1; shift
    (cd "$source" && "${CC:-cc}" -std=c11 -Wall -Wextra -Werror -O2 -pthread \
        -I"$sdk/include" "$@" "$sdk/lib/libterminal_engine_interop.so.1" \
        "-Wl,-rpath,\$ORIGIN/../lib" -o "$client/bin/$output")
}
compile c-proof c-proof.c scenario.c
compile sdk-proof sdk-proof.c
compile contract main.c wire.c sdk-schema.c remote-values.c local.c remote.c device.c
cp "$here/replay.sh" "$sdk/schema.json" "$client/"
"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
