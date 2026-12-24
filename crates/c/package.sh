#!/usr/bin/env bash
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
usage() {
    cat <<'HELP'
Usage: bash crates/c/package.sh [--remote|--device|--directory] [--out-dir DIRECTORY]
       bash crates/c/package.sh --compiled DIRECTORY --commit ID --dirty true|false [--out-dir DIRECTORY]
Build a Linux x86-64 SDK, or package the compiled output of the native SDK graph without Rust.
DIRECTORY holds the library, its schema.json and the record.tar of scripts/native_compile.py.
Print the archive path. --out-dir selects its directory.
The default SDK contains local sessions. --remote adds direct remote clients.
--device adds approved application clients. --directory adds directory lookup.
Each option includes the ones before it and adds a suffix to the archive name.
Versions through 1.6.0 and release candidates keep the preview archive name.
BUILD.json records the source, features and minimum glibc. SHA256SUMS covers all files.
The notices directory covers the linked components. ARCHIVE.sha256 covers the archive.
The command rejects a build that needs glibc newer than 2.39.
Repeat builds match if the checkout path, toolchains and native inputs are the same.
Cargo never uses the network. Offline builds also need the pinned native inputs
in target/sources, or GHOSTTY_SOURCE_ARCHIVE and GHOSTTY_ZIG_SYSTEM_DIR.
HELP
}
feature='' compiled='' commit='' dirty='' out_dir=''
while (( $# )); do
    case $1 in
        --remote|--device|--directory) feature=${1#--}; shift ;;
        --compiled|--commit|--dirty|--out-dir)
            (( $# >= 2 )) || { usage >&2; exit 2; }
            case $1 in
                --compiled) compiled=$2 ;;
                --commit) commit=$2 ;;
                --dirty) dirty=$2 ;;
                --out-dir) out_dir=$2 ;;
            esac
            shift 2 ;;
        --help|-h) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done
if [[ -n $compiled ]]; then
    [[ -z $feature && -n $commit && -n $dirty ]] || { usage >&2; exit 2; }
else
    [[ -z $commit$dirty ]] || { usage >&2; exit 2; }
fi
export LC_ALL=C
umask 022
python=${PYTHON:-python3}
version=$("$python" -c 'import sys, tomllib; print(tomllib.load(open(sys.argv[1], "rb"))["package"]["version"])' "$here/Cargo.toml")
if [[ -n $compiled ]]; then
    compiled=$(cd "$compiled" && pwd)
    # The schema check prints the option for the highest enabled feature, if any.
    feature=$("$python" -I "$here/schema.py" check "$compiled/libterminal_engine_interop.so.1" "$compiled/schema.json")
    feature=${feature#--}
else
    host=$(rustc -vV | sed -n 's/^host: //p')
    [[ $host == x86_64-unknown-linux-gnu ]] || { echo 'Requires x86_64 Linux with glibc.' >&2; exit 2; }
    # Distribution remains host-only even though the shared producer supports cross builds.
    [[ ${TE_BUILD_TARGET:-$host} == "$host" && ${CARGO_BUILD_TARGET:-$host} == "$host" ]] || {
        echo 'Build the stable C SDK without a foreign build target.' >&2; exit 2;
    }
fi
out_dir=${out_dir:-${CARGO_TARGET_DIR:-$root/target/graphics}/packages}
mkdir -p "$out_dir"
out_dir=$(cd "$out_dir" && pwd)
archive_name=$("$python" -B -c 'import sys; sys.path.insert(0, sys.argv[1]); from native_package import sdk_archive_name; print(sdk_archive_name(sys.argv[2], sys.argv[3]))' "$root/scripts" "$version" "$feature")
name=${archive_name%.tar.gz}
stage=$(mktemp -d "$out_dir/.sdk.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
sdk=$stage/$name
mkdir -p "$sdk"/{include,lib/pkgconfig,examples,bin}

lib=libterminal_engine_interop.so
if [[ -n $compiled ]]; then
    install -m755 "$compiled/$lib.1" "$sdk/lib/$lib.1"
    install -m644 "$compiled/schema.json" "$sdk/schema.json"
    tar -xf "$compiled/record.tar" -C "$sdk"
    "$python" "$root/scripts/native_package.py" stamp "$sdk" "$commit" "$dirty"
else
    export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target/graphics}"
    [[ $CARGO_TARGET_DIR == /* ]] || export CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR"
    bash "$here/build-library.sh" release "$feature" "$sdk/lib/$lib.1" >&2
    "$python" -I "$here/schema.py" dump "$sdk/lib/$lib.1" "$sdk/schema.json" --features "$feature"
    "$python" "$root/scripts/native_package.py" prepare "$sdk/lib/$lib.1" "$sdk" >&2
fi
ln -s "$lib.1" "$sdk/lib/$lib"
install -m644 "$here/terminal-engine-interop.h" "$sdk/include/"
install -m644 "$here"/{abi-contract.c,c-proof.c,scenario.c,scenario.h,sdk-proof.c,python-proof.py} "$sdk/examples/"
cat > "$sdk/lib/pkgconfig/terminal-engine.pc" <<PC
prefix=\${pcfiledir}/../..
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: Terminal Engine
Description: Native terminal SDK (${feature:-local})
Version: $version
Libs: -L\${libdir} -lterminal_engine_interop
Cflags: -I\${includedir}
PC

# Archive the exact executables used for binary compatibility checks. Compile
# outside the checkout so quoted includes cannot resolve to a source header.
(
    cd "$sdk"
    compile() {
        local output=$1; shift
        "${CC:-cc}" -std=c11 -Wall -Wextra -Werror -O2 -pthread -Iinclude \
            "$@" -Llib -lterminal_engine_interop "-Wl,-rpath,\$ORIGIN/../lib" -o "$output"
    }
    compile bin/c-proof examples/c-proof.c examples/scenario.c
    compile bin/sdk-proof examples/sdk-proof.c
)
"$python" "$root/scripts/native_package.py" finish "$sdk" >&2
archive=$out_dir/$name.tar.gz
tar --sort=name --mtime="@${SOURCE_DATE_EPOCH:-0}" --mode=u+rwX,go+rX,go-w --owner=0 --group=0 --numeric-owner \
    -C "$stage" -cf - "$name" | gzip -n > "$stage/$name.tar.gz"
mv "$stage/$name.tar.gz" "$archive"
"$python" "$root/scripts/native_package.py" checksum "$archive"
printf '%s\n' "$archive"
