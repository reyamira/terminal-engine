#!/usr/bin/env bash
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
usage() {
    cat <<'HELP'
Usage: bash crates/c/package.sh [--remote|--device|--directory] [--out-dir DIRECTORY]
Build the Linux x86-64 C SDK and print the path of its archive.
The default SDK contains local sessions. --remote adds direct remote clients.
--device adds approved application clients. --directory adds directory lookup.
Each option includes the ones before it and adds a suffix to the archive name.
BUILD.json records the source, features and minimum glibc. SHA256SUMS covers all files.
The notices directory covers the linked components.
The command rejects a build that needs glibc newer than 2.39.
Cargo and Zig download missing sources. For a build without network access, fill the
Cargo cache, set CARGO_NET_OFFLINE=true, and put the pinned native inputs in target/sources.
HELP
}
feature=local out_dir=''
while (( $# )); do
    case $1 in
        --remote|--device|--directory) feature=${1#--}; shift ;;
        --out-dir) out_dir=${2:?missing output directory}; shift 2 ;;
        --help|-h) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done
export LC_ALL=C
umask 022
python=${PYTHON:-python3}
source "$root/scripts/native-build-env.sh"
te_native_build_env "$root"
out_dir=${out_dir:-$CARGO_TARGET_DIR/packages}
mkdir -p "$out_dir"
out_dir=$(cd "$out_dir" && pwd)
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$here/Cargo.toml")
features=''
name=terminal-engine-c-$version-x86_64-unknown-linux-gnu
if [[ $feature != local ]]; then features=$feature name+=-$feature; fi
stage=$(mktemp -d "$out_dir/.sdk.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
sdk=$stage/$name
mkdir -p "$sdk"/{include,lib/pkgconfig,examples}

lib=libterminal_engine_interop.so
bash "$here/build-library.sh" release "$features" "$sdk/lib/$lib.1"
ln -s "$lib.1" "$sdk/lib/$lib"
"$python" -I "$here/schema.py" dump "$sdk/lib/$lib.1" "$sdk/schema.json" --features "$features"
install -m644 "$here/terminal-engine-interop.h" "$sdk/include/"
install -m644 "$here"/{abi-contract.c,c-proof.c,scenario.c,scenario.h,sdk-proof.c,python-proof.py} "$sdk/examples/"
cat > "$sdk/lib/pkgconfig/terminal-engine.pc" <<PC
prefix=\${pcfiledir}/../..
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: Terminal Engine
Description: Native terminal SDK ($feature)
Version: $version
Libs: -L\${libdir} -lterminal_engine_interop
Cflags: -I\${includedir}
PC
"$python" "$here/native_package.py" finish "$sdk" >&2
tar --sort=name --mtime="@${SOURCE_DATE_EPOCH:-0}" --mode=u+rwX,go+rX,go-w --owner=0 --group=0 --numeric-owner \
    -C "$stage" -cf - "$name" | gzip -n > "$stage/$name.tar.gz"
mv "$stage/$name.tar.gz" "$out_dir/"
printf '%s\n' "$out_dir/$name.tar.gz"
