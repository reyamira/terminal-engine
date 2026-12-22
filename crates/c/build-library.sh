#!/usr/bin/env bash
# Internal host build used by both SDK archives and language packages.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
profile=$1 features=$2 destination=$3
[[ $profile == debug || $profile == release ]] || { echo 'Expected debug or release profile.' >&2; exit 2; }
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target/graphics}"
[[ $CARGO_TARGET_DIR == /* ]] || export CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR"
if [[ -z ${GHOSTTY_SOURCE_DIR:-} && -f $root/target/sources/ghostty.tar.gz ]]; then
    export GHOSTTY_SOURCE_ARCHIVE="${GHOSTTY_SOURCE_ARCHIVE:-$root/target/sources/ghostty.tar.gz}"
fi
if [[ -d $root/target/sources/deps ]]; then
    export GHOSTTY_ZIG_SYSTEM_DIR="${GHOSTTY_ZIG_SYSTEM_DIR:-$root/target/sources/deps}"
fi
flags=(--manifest-path "$here/Cargo.toml" --lib --locked --offline --message-format=json-render-diagnostics)
link_flags=('-Wl,-z,nodelete')
if [[ $profile == release ]]; then
    flags+=(--release)
    link_flags+=('-Wl,--strip-debug')
    # Replace build-host paths in panic locations. Standard library paths then match
    # the ones from a toolchain without the rust-src component.
    remaps=(
        "--remap-path-prefix=$root=/terminal-engine"
        "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
        "--remap-path-prefix=$(rustc --print sysroot)/lib/rustlib/src/rust=/rustc/$(rustc -vV | sed -n 's/^commit-hash: //p')"
    )
    # Cargo reads flags from one source only. Extend the caller's environment, if set.
    # Otherwise, Cargo joins this list with build.rustflags from its configuration.
    if [[ -n ${CARGO_ENCODED_RUSTFLAGS+set} || -n ${RUSTFLAGS+set} ]]; then
        separator=$'\x1f'
        if [[ -n ${CARGO_ENCODED_RUSTFLAGS+set} ]]; then
            encoded=$CARGO_ENCODED_RUSTFLAGS
        else
            read -r -a caller_flags <<< "$RUSTFLAGS"
            encoded=$(IFS=$separator; printf '%s' "${caller_flags[*]-}")
        fi
        for remap in "${remaps[@]}"; do encoded+=${encoded:+$separator}$remap; done
        export CARGO_ENCODED_RUSTFLAGS=$encoded
    else
        flags+=(--config "build.rustflags=['${remaps[0]}', '${remaps[1]}', '${remaps[2]}']")
    fi
fi
if [[ -n $features ]]; then flags+=(--features "$features"); fi
# Build the compatibility fixture independently without rebuilding dependencies.
if [[ ${TE_SDK_COMPAT_BUILD:-0} == 1 ]]; then
    flags+=(--config 'profile.release.package.terminal-engine-c.opt-level=1')
fi
rustflags=()
case $(uname -s) in
    Linux) kind=staticlib; suffix=.a ;;
    Darwin)
        kind=cdylib; suffix=.dylib
        rustflags=(-- -C "link-arg=-Wl,-install_name,@rpath/$(basename "$destination")")
        ;;
    *) echo 'Native packages require Linux or macOS.' >&2; exit 2 ;;
esac
artifact=$(cargo rustc "${flags[@]}" --crate-type "$kind" "${rustflags[@]}" | "${PYTHON:-python3}" -c '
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
    install -m755 "$artifact" "$destination"
else
    # Owner threads can outlive dlclose, so the loader must keep this library mapped.
    "${CC:-cc}" -shared "${link_flags[@]}" -Wl,-soname,libterminal_engine_interop.so.1,-z,defs,--gc-sections \
        -Wl,--version-script="$here/exports.map",--no-undefined-version \
        -Wl,--whole-archive "$artifact" -Wl,--no-whole-archive -lm -ldl -lpthread -lrt -lutil \
        -o "$destination"
fi
