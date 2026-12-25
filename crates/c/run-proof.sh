#!/usr/bin/env bash
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
usage() {
    cat <<'HELP'
Usage: bash crates/c/run-proof.sh [--archive SDK.tar.gz | --remote | --device | --directory]
Build (unless --archive), extract and exercise a trusted local SDK archive.
Feature options select the SDK to build. An archive selects its own features.
A --directory SDK also runs one local contract that covers each local method.
Two variables with absolute executable paths add contracts to a --directory SDK:
  REMOTE_FIXTURE  the remote_python example of terminal-engine-bindings, for remote clients
  DEVICE_BIN      terminal-engine-device with the directory feature, for device clients
Requires C11, pkg-config, Python 3.11+ and GNU binutils/coreutils.
HELP
}
archive=''
variant=()
while (($#)); do
    case $1 in
        --help|-h) usage; exit 0 ;;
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
lib=$sdk/lib/libterminal_engine_interop.so.1

# The library exports exactly the functions that the header contract declares.
sed -n 's/^ *\(te_[a-z_]*\);$/\1/p' "$here/exports.map" > "$work/expected"
nm -D --defined-only --format=posix "$lib" | cut -d' ' -f1 | sort > "$work/actual"
diff -u "$work/expected" "$work/actual"
sed -n 's/^SIGNATURE(\(te_[a-z_]*\),.*/\1/p' "$sdk/examples/abi-contract.c" | sort > "$work/asserted"
diff -u "$work/actual" "$work/asserted"
"${CC:-cc}" -std=c11 -I"$sdk/include" -fsyntax-only "$sdk/examples/abi-contract.c"
# The schema check prints the option for the highest enabled feature, if any.
option=$("$python" -I "$here/schema.py" check "$lib" "$sdk/schema.json")
"$python" -I "$sdk/examples/python-proof.py" "$lib"

# Compile copies outside the checkout with the pkg-config file, as a consumer would.
export PKG_CONFIG_LIBDIR=$sdk/lib/pkgconfig
unset PKG_CONFIG_PATH PKG_CONFIG_SYSROOT_DIR
cp "$sdk"/examples/*.[ch] "$work/"
cd "$work"
# The compiler's response file parser understands pkg-config's escaped spaces.
pkg-config --cflags --libs terminal-engine > flags
compile() {
    local output=$1; shift
    "${CC:-cc}" -std=c11 -Wall -Wextra -Werror -O2 -pthread "$@" @flags -o "$output"
    readelf -d "$output" | grep -F 'Shared library: [libterminal_engine_interop.so.1]' >/dev/null
}
export LD_LIBRARY_PATH=$sdk/lib
compile c-proof c-proof.c scenario.c
./c-proof
compile sdk-proof sdk-proof.c
./sdk-proof ${option:+"$option"}
if [[ $option == --directory ]]; then
    cp "$here"/contract/*.[ch] .
    "$python" -I "$here/contract/generate.py" "$sdk/schema.json" .
    compile contract main.c wire.c sdk-schema.c remote-values.c local.c remote.c device.c
    ./contract local
    if [[ -n ${REMOTE_FIXTURE:-} ]]; then
        mkdir scratch
        "$REMOTE_FIXTURE" ./contract remote scratch
    fi
    if [[ -n ${DEVICE_BIN:-} ]]; then
        "$python" "$root/crates/bindings/device-fixture.py" ./contract device
    fi
fi
printf 'Native SDK passed: %s\n' "$archive"
