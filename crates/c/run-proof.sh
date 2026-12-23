#!/usr/bin/env bash
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
usage() {
    cat <<'HELP'
Usage: bash crates/c/run-proof.sh [--archive SDK.tar.gz | --remote | --device | --directory]
                                  [--baseline OLD_PREFIX]
Build (unless --archive), extract and exercise a trusted local SDK archive.
Feature options select the SDK to build. An archive selects its own features.
--baseline accepts only additions to a saved SDK. The candidate must keep its
exported functions and schema. It runs the saved executables without relinking,
then compiles the saved sources against their saved header and the new header.
An SDK from before the extended interface checks only its direct client.
Only use trusted inputs.
Requires C11, pkg-config, Python 3.11+, GNU binutils/coreutils and /proc.
HELP
}
archive=''
baseline=''
variant=()
while (($#)); do
    case $1 in
        --help|-h) usage; exit 0 ;;
        --baseline) baseline=$(cd "${2:?Missing old prefix}" && pwd -P); shift 2 ;;
        --archive) archive=${2:?Missing archive}; shift 2 ;;
        --remote|--device|--directory) variant=("$1"); shift ;;
        *) usage >&2; exit 2 ;;
    esac
done
if [[ -z $archive ]]; then
    archive=$(bash "$here/package.sh" "${variant[@]}")
elif ((${#variant[@]})); then
    echo 'Use --archive or a feature option, not both.' >&2
    exit 2
fi
export LC_ALL=C
unset LD_LIBRARY_PATH LD_PRELOAD
python=${PYTHON:-python3}
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
sdk=$work/sdk
mkdir "$sdk"
tar -xzf "$archive" --strip-components=1 -C "$sdk"
(cd "$sdk" && sha256sum --check --quiet SHA256SUMS)
soname=libterminal_engine_interop.so.1
lib=$sdk/lib/$soname
sed -n 's/^ *\(te_[a-z_]*\);$/\1/p' "$here/exports.map" > "$work/expected"
nm -D --defined-only --format=posix "$lib" | cut -d' ' -f1 | sort > "$work/actual"
diff -u "$work/expected" "$work/actual"
if [[ -f $sdk/examples/abi-contract.c ]]; then
    sed -n 's/^SIGNATURE(\(te_[a-z_]*\),.*/\1/p' "$sdk/examples/abi-contract.c" |
        sort > "$work/asserted"
    diff -u "$work/actual" "$work/asserted"
    "${CC:-cc}" -std=c11 -I"$sdk/include" -fsyntax-only "$sdk/examples/abi-contract.c"
fi
for client in c-proof sdk-proof; do
    readelf -d "$sdk/bin/$client" | grep -F "Shared library: [$soname]" >/dev/null
done

# By default, compile the archive's own sources with its relocated pkg-config
# file. A baseline replaces the sources and puts its header first.
sources=$sdk/examples
headers=()
sdk_sources=$sources
sdk_headers=()
compatibility=()
extended=false
if [[ -n $baseline ]]; then
    header=$baseline/include/terminal-engine-interop.h
    [[ -f $header ]] || { echo 'Missing baseline header' >&2; exit 1; }
    headers=(-I"$baseline/include")
    if [[ -d $baseline/examples ]]; then sources=$baseline/examples; fi
    # The header identifies the extended interface. A baseline that declares it
    # must also have its schema and client, so missing files fail the proof.
    if grep -q te_sdk_call "$header"; then
        extended=true
        sdk_sources=$baseline/examples
        sdk_headers=("${headers[@]}")
        compatibility=(--baseline "$baseline/schema.json")
    fi
    if [[ -f $baseline/examples/abi-contract.c ]]; then
        # Keep the old declaration assertions unchanged, even after this
        # checkout adds functions or changes its own contract checker.
        "${CC:-cc}" -std=c11 -I"$sdk/include" -fsyntax-only "$baseline/examples/abi-contract.c"
    fi
    nm -D --defined-only --format=posix "$baseline/lib/libterminal_engine_interop.so" |
        cut -d' ' -f1 | grep '^te_' | sort > "$work/saved"
    comm -23 "$work/saved" "$work/actual" > "$work/removed"
    if [[ -s $work/removed ]]; then
        echo 'The candidate removed exported functions:' >&2
        cat "$work/removed" >&2
        exit 1
    fi
fi
# The schema check prints the option for the highest enabled feature, if any.
option=$("$python" -I "$here/schema.py" check "$lib" "$sdk/schema.json" "${compatibility[@]}")
"$sdk/bin/c-proof"
"$sdk/bin/sdk-proof" ${option:+"$option"}
"$python" -I "$sdk/examples/python-proof.py" "$lib"

if [[ -n $baseline ]]; then
    # Isolate the unchanged binaries from their original $ORIGIN/../lib. The
    # candidate includes the unversioned name used by the pre-SDK proof.
    install -m755 "$baseline/bin/c-proof" "$sdk/bin/old-client"
    cmp "$baseline/bin/c-proof" "$sdk/bin/old-client"
    echo 'Running archived client without relinking:'
    "$sdk/bin/old-client"
    if $extended; then
        # An old client only knows the features of its own SDK. Its library can
        # have an ABI that current clients reject, so read only its schema.
        option=$("$python" -I -c '
import json, sys
features = json.load(open(sys.argv[1]))["features"]
print("--" + features[-1] if len(features) > 1 else "")
' "$baseline/schema.json")
        install -m755 "$baseline/bin/sdk-proof" "$sdk/bin/old-sdk-client"
        cmp "$baseline/bin/sdk-proof" "$sdk/bin/old-sdk-client"
        echo 'Running archived extended client without relinking:'
        "$sdk/bin/old-sdk-client" ${option:+"$option"}
    fi
fi

# Use the pkg-config file as a consumer would. Never search the checkout.
export PKG_CONFIG_LIBDIR=$sdk/lib/pkgconfig
unset PKG_CONFIG_PATH PKG_CONFIG_SYSROOT_DIR
cd "$work"
# The compiler's response file parser understands pkg-config's escaped spaces.
pkg-config --cflags --libs terminal-engine > flags
compile() {
    local output=$1; shift
    "${CC:-cc}" -std=c11 -Wall -Wextra -Werror -O2 -pthread "$@" @flags -o "$output"
}
compile client "${headers[@]}" "$sources/c-proof.c" "$sources/scenario.c"
compile sdk-client "${sdk_headers[@]}" "$sdk_sources/sdk-proof.c"
LD_LIBRARY_PATH="$sdk/lib" ./client
LD_LIBRARY_PATH="$sdk/lib" ./sdk-client ${option:+"$option"}
if [[ -n $baseline ]]; then
    # The new header must still accept unchanged client sources.
    saved_sources=("$sources/c-proof.c" "$sources/scenario.c")
    if $extended; then saved_sources+=("$sdk_sources/sdk-proof.c"); fi
    "${CC:-cc}" -std=c11 -Wall -Wextra -Werror -pthread -fsyntax-only -I"$sdk/include" "${saved_sources[@]}"
fi
printf 'Native SDK passed: %s\n' "$archive"
