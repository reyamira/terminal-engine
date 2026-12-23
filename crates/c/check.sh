#!/usr/bin/env bash
set -euo pipefail
here=$(cd -P "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$here/../.." && pwd)
usage() {
    cat <<'HELP'
Usage: bash crates/c/check.sh SDK_PREFIX EMPTY_OUTPUT_DIR REPLACEMENT_PREFIX
Build C clients against an installed SDK, then run them. Replace only the shared
library and run the same executables again. All paths must be absolute.
OUTPUT_DIR/client contains the compiled client, without any build files.
Set REMOTE_FIXTURE and DEVICE_BIN to the absolute fixture executables.
Requires C11, Python 3.11+, GNU coreutils and ldd. PYTHON and CC are optional.
HELP
}
fail() { echo "C SDK check: $*" >&2; exit 1; }
if (($# != 3)); then usage >&2; exit 2; fi
for directory in "$@"; do
    [[ $directory == /* && -d $directory ]] || { usage >&2; exit 2; }
done
sdk=$1 replacement=$3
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
compile_client() {
    compile c-proof c-proof.c scenario.c
    compile sdk-proof sdk-proof.c
    compile contract main.c wire.c sdk-schema.c remote-values.c local.c remote.c device.c
}
# shellcheck source=scripts/native-client-cache.sh
source "$root/scripts/native-client-cache.sh"
te_client_cached --exact --label c/client --base "$client" --neutral "$out/build" --output bin \
    --input "$sdk" --input "$source" --tool "${CC:-cc} --version" \
    -- compile_client
cp "$here/replay.sh" "$sdk/schema.json" "$client/"

"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
bash "$root/scripts/replay-native-client.sh" "$out/client" "$sdk" "$replacement"
echo 'C SDK check passed'
