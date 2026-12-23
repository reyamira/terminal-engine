#!/usr/bin/env bash
# Internal host build used by both SDK archives and language packages.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
profile=$1 features=$2 destination=$3
[[ $profile == debug || $profile == release ]] || { echo 'Expected debug or release profile.' >&2; exit 2; }
source "$root/scripts/native-build-env.sh"
te_native_build_env "$root"
flags=(--manifest-path "$here/Cargo.toml" --lib --locked --offline --message-format=json-render-diagnostics)
link_flags=('-Wl,-z,nodelete')
if [[ $profile == release ]]; then
    flags+=(--release)
    link_flags+=('-Wl,--strip-debug')
    # Share dependency artifacts with fixture builds and property checks.
    te_native_rustflags "$root"
    flags+=("${TE_NATIVE_CARGO_FLAGS[@]}")
fi
if [[ -n $features ]]; then flags+=(--features "$features"); fi
# Build the compatibility fixture independently without rebuilding dependencies.
if [[ ${TE_SDK_COMPAT_BUILD:-0} == 1 ]]; then
    flags+=(--config 'profile.release.package.terminal-engine-c.opt-level=1')
fi
rustflags=()
case $(uname -s) in
    Linux)
        kind=staticlib; suffix=.a
        # Routine CI can opt in; published artifacts keep the default linker.
        if [[ ${TE_CI_LLD:-0} == 1 ]]; then
            sysroot=$(rustc --print sysroot)
            host=$(rustc -vV | sed -n 's/^host: //p')
            dir=$sysroot/lib/rustlib/$host/bin/gcc-ld
            if [[ ! -x $dir/ld.lld ]]; then
                lld=$(command -v ld.lld) || { echo 'TE_CI_LLD=1 requires ld.lld.' >&2; exit 1; }
                dir=$(dirname "$lld")
            fi
            echo "Native SDK linker: $dir/ld.lld" >&2
            link_flags+=("-B$dir/" '-fuse-ld=lld')
        fi
        ;;
    Darwin)
        kind=cdylib; suffix=.dylib
        rustflags=(-- -C "link-arg=-Wl,-install_name,@rpath/$(basename "$destination")")
        ;;
    *) echo 'Native packages require Linux or macOS.' >&2; exit 2 ;;
esac
artifact=$(te_native_timed 'native library compilation' cargo rustc "${flags[@]}" --crate-type "$kind" "${rustflags[@]}" | "${PYTHON:-python3}" -c '
import json, pathlib, sys
expected = (pathlib.Path(sys.argv[1]) / sys.argv[2]).resolve()
for line in sys.stdin:
    event = json.loads(line)
    if event["reason"] == "compiler-artifact" and event["target"]["name"] == "terminal_engine_interop":
        artifact = next(pathlib.Path(p) for p in event["filenames"] if p.endswith(sys.argv[3]))
        if artifact.resolve().parent != expected:
            sys.exit("Native SDK requires a host build; remove Cargo build.target")
        print(artifact)
' "$CARGO_TARGET_DIR" "$profile" "$suffix")
[[ -f $artifact ]] || { echo 'Missing native SDK library' >&2; exit 1; }
if [[ $kind == cdylib ]]; then
    te_native_timed 'native library installation' install -m755 "$artifact" "$destination"
else
    # Owner threads can outlive dlclose, so the loader must keep this library mapped.
    te_native_timed 'native library linking' "${CC:-cc}" -shared "${link_flags[@]}" -Wl,-soname,libterminal_engine_interop.so.1,-z,defs,--gc-sections \
        -Wl,--version-script="$here/exports.map",--no-undefined-version \
        -Wl,--whole-archive "$artifact" -Wl,--no-whole-archive -lm -ldl -lpthread -lrt -lutil \
        -o "$destination"
fi
