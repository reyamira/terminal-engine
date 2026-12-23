#!/usr/bin/env bash
# Internal target build used by SDK archives and language packages.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
usage() {
    echo 'Usage: build-library.sh debug|release FEATURES DESTINATION [--target RUST_TARGET]' >&2
    exit 2
}
(( $# == 3 || $# == 5 )) || usage
profile=$1 features=$2 destination=$3
[[ $profile == debug || $profile == release ]] || usage
host=$(rustc -vV | sed -n 's/^host: //p')
requested_target=${TE_BUILD_TARGET:-${CARGO_BUILD_TARGET:-}}
if (( $# == 5 )); then
    [[ $4 == --target && -n $5 ]] || usage
    requested_target=$5
fi
target=${requested_target:-$host}
case $target in
    x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu|\
    x86_64-unknown-linux-musl|aarch64-unknown-linux-musl|\
    x86_64-apple-darwin|aarch64-apple-darwin) ;;
    *) echo "Unsupported native SDK target: $target" >&2; exit 2 ;;
esac
baseline=${TERMINAL_ENGINE_GLIBC:-}
if [[ -n $baseline && ( $target != *-linux-gnu || ! $baseline =~ ^2\.[0-9]+$ ) ]]; then
    echo 'TERMINAL_ENGINE_GLIBC requires a GNU Linux target and a 2.MINOR version.' >&2
    exit 2
fi
source "$root/scripts/native-build-env.sh"
te_native_build_env "$root"
flags=(--manifest-path "$here/Cargo.toml" --lib --locked --offline --message-format=json-render-diagnostics)
build=(cargo rustc)
artifact_directory=$CARGO_TARGET_DIR/$profile
if [[ -n $requested_target || -n $baseline ]]; then
    flags+=(--target "$target${baseline:+.$baseline}")
    artifact_directory=$CARGO_TARGET_DIR/$target/$profile
fi
if [[ -n $baseline ]]; then
    # Keep the Rust archive, C dependencies and final ELF link on one libc baseline.
    build=(cargo zigbuild)
fi
link_flags=('-Wl,-z,nodelete')
if [[ $profile == release ]]; then
    flags+=(--release)
    link_flags+=('-Wl,--strip-debug')
    # Share dependency artifacts with fixture builds and property checks.
    te_native_rustflags "$root" "$target"
    flags+=("${TE_NATIVE_CARGO_FLAGS[@]}")
fi
if [[ -n $features ]]; then flags+=(--features "$features"); fi
# Build the compatibility fixture independently without rebuilding dependencies.
if [[ ${TE_SDK_COMPAT_BUILD:-0} == 1 ]]; then
    flags+=(--config 'profile.release.package.terminal-engine-c.opt-level=1')
fi
rustflags=()
case $target in
    *-linux-gnu|*-linux-musl)
        kind=staticlib; suffix=.a
        target_variable=CARGO_TARGET_$(printf '%s' "$target" | tr '[:lower:]-' '[:upper:]_')_LINKER
        cc_variable=CC_${target//-/_}
        if [[ -n $baseline ]]; then
            compiler=("${ZIG:-zig}" cc -target "${target/-unknown/}.$baseline")
        elif [[ -n ${!target_variable:-} ]]; then
            compiler=("${!target_variable}")
        elif [[ -n ${!cc_variable:-} ]]; then
            compiler=("${!cc_variable}")
        elif [[ -n ${TARGET_CC:-${CC:-}} ]]; then
            compiler=("${TARGET_CC:-$CC}")
        elif [[ $target == "$host" ]]; then
            compiler=(cc)
        else
            compiler=("${ZIG:-zig}" cc -target "${target/-unknown/}")
            build=(cargo zigbuild)
        fi
        if [[ $target == *-linux-musl ]]; then
            # A loadable SDK uses the host musl loader, not a bundled static libc.
            if [[ $profile != release ]]; then
                te_native_rustflags "$root" "$target"
                flags+=("${TE_NATIVE_CARGO_FLAGS[@]}")
            fi
            if [[ -n ${CARGO_ENCODED_RUSTFLAGS+set} ]]; then
                export CARGO_ENCODED_RUSTFLAGS+=$'\x1f-C\x1ftarget-feature=-crt-static'
            else
                flags+=(--config 'build.rustflags=["-C","target-feature=-crt-static"]')
            fi
        fi
        # GCC adds its unwinder for Rust panics. Zig has a static one that must be requested.
        if [[ ${compiler[1]:-} == cc ]]; then link_flags+=(-lunwind); fi
        # Routine CI can opt in; published artifacts keep the default linker.
        if [[ ${TE_CI_LLD:-0} == 1 && -z $baseline ]]; then
            sysroot=$(rustc --print sysroot)
            linker_host=$(rustc -vV | sed -n 's/^host: //p')
            dir=$sysroot/lib/rustlib/$linker_host/bin/gcc-ld
            if [[ ! -x $dir/ld.lld ]]; then
                lld=$(command -v ld.lld) || { echo 'TE_CI_LLD=1 requires ld.lld.' >&2; exit 1; }
                dir=$(dirname "$lld")
            fi
            echo "Native SDK linker: $dir/ld.lld" >&2
            link_flags+=("-B$dir/" '-fuse-ld=lld')
        fi
        ;;
    *-apple-darwin)
        kind=cdylib; suffix=.dylib
        rustflags=(-C "link-arg=-Wl,-install_name,@rpath/$(basename "$destination")")
        ;;
esac
if [[ ${build[1]} == rustc ]]; then
    flags+=(--crate-type "$kind")
    if (( ${#rustflags[@]} )); then flags+=(-- "${rustflags[@]}"); fi
fi
artifact=$(te_native_timed 'native library compilation' "${build[@]}" "${flags[@]}" | "${PYTHON:-python3}" -c '
import json, pathlib, sys
expected = pathlib.Path(sys.argv[1]).resolve()
artifacts = set()
for line in sys.stdin:
    event = json.loads(line)
    if event["reason"] == "compiler-artifact" and event["target"]["name"] == "terminal_engine_interop":
        for name in event["filenames"]:
            artifact = pathlib.Path(name)
            if artifact.name == "libterminal_engine_interop" + sys.argv[2]:
                if artifact.resolve().parent != expected:
                    sys.exit("Native SDK artifact target differs from the requested target; check Cargo build.target")
                artifacts.add(str(artifact))
if len(artifacts) != 1:
    sys.exit("Expected one native SDK library artifact")
print(artifacts.pop())
' "$artifact_directory" "$suffix")
[[ -f $artifact ]] || { echo 'Missing native SDK library' >&2; exit 1; }
if [[ $kind == cdylib ]]; then
    te_native_timed 'native library installation' install -m755 "$artifact" "$destination"
else
    # Owner threads can outlive dlclose, so the loader must keep this library mapped.
    te_native_timed 'native library linking' "${compiler[@]}" -shared "${link_flags[@]}" -Wl,-soname,libterminal_engine_interop.so.1,-z,defs,--gc-sections \
        -Wl,--version-script="$here/exports.map",--no-undefined-version \
        -Wl,--whole-archive "$artifact" -Wl,--no-whole-archive -lm -ldl -lpthread -lrt -lutil \
        -o "$destination"
fi
if [[ -n $baseline ]]; then
    "${PYTHON:-python3}" -c '
import re, subprocess, sys
versions = re.findall(r"Name: GLIBC_([0-9.]+)", subprocess.check_output(
    ["readelf", "-VW", sys.argv[1]], text=True))
numeric = lambda value: tuple(map(int, value.split(".")))
required = max(versions, key=numeric, default=None)
if not required or numeric(required) > numeric(sys.argv[2]):
    sys.exit(f"Native SDK requires glibc {required}; expected at most {sys.argv[2]}")
' "$destination" "$baseline"
fi
