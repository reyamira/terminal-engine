#!/usr/bin/env bash
# Produce one native library prefix; archive and npm policy belong to their packagers.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
if ! { (( $# == 2 )) || { (( $# == 4 )) && [[ $3 == --library && -f $4 ]]; }; } ||
    [[ $2 != /* || -L $2 || ( -e $2 && ! -d $2 ) ]]; then
    echo 'Usage: bash crates/c/build-target.sh RUST_TARGET EMPTY_ABSOLUTE_PREFIX [--library BUILT_LIBRARY]' >&2
    exit 2
fi
target=$1 prefix=$2 built=${4:-}
case $target in
    x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu|\
    x86_64-unknown-linux-musl|aarch64-unknown-linux-musl)
        library=libterminal_engine_interop.so.1 ;;
    x86_64-apple-darwin|aarch64-apple-darwin)
        library=libterminal_engine_interop.dylib ;;
    *) echo "Unsupported native SDK target: $target" >&2; exit 2 ;;
esac
shopt -s nullglob dotglob
contents=("$prefix"/*)
if (( ${#contents[@]} )); then
    echo 'The native prefix must be empty.' >&2
    exit 2
fi
export LC_ALL=C
umask 022
python=${PYTHON:-python3}
mkdir -p "$prefix/lib/pkgconfig" "$prefix/include"
# A prebuilt library must come from the same release and directory build of this target.
if [[ -n $built ]]; then
    install -m755 "$built" "$prefix/lib/$library"
else
    bash "$here/build-library.sh" release directory "$prefix/lib/$library" --target "$target"
fi
if [[ $target == *-linux-* ]]; then
    ln -s "$library" "$prefix/lib/libterminal_engine_interop.so"
fi
host=$(rustc -vV | sed -n 's/^host: //p')
if [[ $target == "$host" ]]; then
    "$python" -I "$here/schema.py" dump "$prefix/lib/$library" "$prefix/schema.json" --features directory
else
    # The build uses this exact source-selected schema. Foreign code never runs here.
    CARGO_FEATURE_REMOTE=1 CARGO_FEATURE_DEVICE=1 CARGO_FEATURE_DIRECTORY=1 \
        "$python" -I "$here/schema.py" build "$prefix/schema.json"
fi
install -m644 "$here/terminal-engine-interop.h" "$prefix/include/"
"$python" "$root/scripts/native_package.py" prepare "$prefix/lib/$library" "$prefix" \
    --target "$target" --features local,remote,device,directory
version=$("$python" -c 'import json, sys; print(json.load(open(sys.argv[1]))["version"])' "$prefix/BUILD.json")
cat > "$prefix/lib/pkgconfig/terminal-engine.pc" <<PC
prefix=\${pcfiledir}/../..
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: Terminal Engine
Description: Native terminal SDK (directory)
Version: $version
Libs: -L\${libdir} -lterminal_engine_interop
Cflags: -I\${includedir}
PC
printf '%s\n' "$prefix"
