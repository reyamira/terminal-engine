#!/usr/bin/env bash
set -euo pipefail
usage() {
    cat <<'HELP'
Usage: bash crates/bindings/csharp/check.sh SDK_PREFIX EMPTY_OUTPUT_DIR REPLACEMENT_SDK_PREFIX [NUPKG]
Pack or retain and install the C# SDK, then run one consumer against both native libraries.
Keep the exact tested NuGet package in EMPTY_OUTPUT_DIR/packages.
The first three arguments are absolute existing directories.
NUPKG must be an absolute regular file, not a symlink. No package build runs when supplied.
The output directory must be empty and outside the checkout.
Requires the .NET 10 SDK, REMOTE_FIXTURE and DEVICE_BIN. PYTHON defaults to python3.
Nothing is downloaded. All build output, caches and packages stay in EMPTY_OUTPUT_DIR.
HELP
}
[[ $# != 1 || ( $1 != --help && $1 != -h ) ]] || { usage; exit 0; }
[[ $# == 3 || $# == 4 ]] || { usage >&2; exit 2; }
for path in "${@:1:3}"; do
    [[ $path == /* && -d $path ]] || { echo "Expected an absolute existing directory: $path" >&2; exit 2; }
done
prebuilt=${4-}
if (($# == 4)); then
    [[ $prebuilt == /* && -f $prebuilt && ! -L $prebuilt ]] || { usage >&2; exit 2; }
fi
here=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
sdk=$1 replacement=$3
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'The output directory must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'The output directory must be empty.' >&2; exit 2; }
export PYTHON=${PYTHON:-python3}

build=$out/build
client=$build/client
export DOTNET_CLI_HOME=$build/home NUGET_PACKAGES=$build/packages
export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 MSBUILDDISABLENODEREUSE=1
if [[ ${TMPDIR+x} ]]; then previous_tmpdir=$TMPDIR; fi
export UseSharedCompilation=true NuGetAudit=false TMPDIR=$build/tmp
mkdir -p "$DOTNET_CLI_HOME" "$TMPDIR" "$build/consumer"
# Reuse Roslyn only within this proof. Never connect to, or stop, a user's server.
export SharedCompilationId=terminal-engine-csharp-$BASHPID-$RANDOM
# A supplied package leaves one compilation, so a server only costs a shutdown.
# The package build also records the server path; without it, stop_compiler finds nothing.
if [[ -n $prebuilt ]]; then export UseSharedCompilation=false; fi
export TerminalEngineCompilerServerPathFile=$build/compiler-server
stop_compiler() {
    trap - EXIT
    if [[ -s $TerminalEngineCompilerServerPathFile ]]; then
        timeout --kill-after=1s 10s dotnet exec "$(<"$TerminalEngineCompilerServerPathFile")" \
            "-pipename:$SharedCompilationId" -shutdown >&2
        rm -- "$TerminalEngineCompilerServerPathFile"
    fi
    if [[ ${previous_tmpdir+x} ]]; then export TMPDIR=$previous_tmpdir; else unset TMPDIR; fi
}
trap stop_compiler EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
# The consumer can restore only from the new package. It has no path to the SDK sources.
build_client() {
    local package version restored
    if [[ -n $prebuilt ]]; then
        package=$("$PYTHON" -I "$root/scripts/native_distributions.py" retain csharp "$prebuilt" "$sdk" "$out/packages")
    else
        package=$(bash "$here/package.sh" "$sdk" "$build/feed")
    fi
    version=${package##*/TerminalEngine.}
    version=${version%.nupkg}
    if [[ -z $prebuilt ]]; then
        mkdir -p "$out/packages"
        cp "$package" "$out/packages/"
        package=$out/packages/${package##*/}
    fi
    cat > "$build/consumer/nuget.config" <<XML
<?xml version="1.0" encoding="utf-8"?>
<configuration>
  <packageSources>
    <clear />
    <add key="terminal-engine" value="$out/packages" />
  </packageSources>
</configuration>
XML
    cp "$here"/proof/* "$build/consumer/"
    # Debug symbols would record the build directory.
    dotnet publish "$build/consumer/Proof.csproj" --configuration Release --output "$client" \
        -p:TerminalEngineVersion="$version" -p:RestoreConfigFile="$build/consumer/nuget.config" -p:DebugType=none
    # NuGet must restore the retained distributable, not another package with the same version.
    restored=("$NUGET_PACKAGES/terminalengine"/*/*.nupkg)
    [[ ${#restored[@]} == 1 ]] || { echo 'Expected exactly one restored TerminalEngine package.' >&2; exit 1; }
    cmp "$package" "${restored[0]}"
}
if [[ -n $prebuilt ]]; then
    # Never replace a supplied package or its consumer with a cached build.
    build_client
else
    # The published client records the digest of its package, so both belong to one commit.
    # shellcheck source=scripts/native-client-cache.sh
    source "$root/scripts/native-client-cache.sh"
    te_client_cached --exact --label csharp/client --base "$out" --neutral "$build" \
        --output packages --output build/client --input "$sdk" --tool 'dotnet --version' \
        -- build_client
fi
stop_compiler
# The package installs its own library. Later runs replace it through this link.
installed=$client/runtimes/linux-x64/native/libterminal_engine_interop.so
cmp "$sdk/lib/libterminal_engine_interop.so.1" "$installed"
ln -sf ../../../lib/libterminal_engine_interop.so.1 "$installed"
cp "$root/crates/bindings/conformance/local-pty.tsv" "$here/replay.sh" "$sdk/schema.json" "$client/"

"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
bash "$root/scripts/replay-native-client.sh" "$out/client" "$sdk" "$replacement"
echo 'C# installed package, API parity, local, remote and device proofs, and unchanged-client replacement: passed'
