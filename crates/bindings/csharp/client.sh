#!/usr/bin/env bash
set -euo pipefail
usage() {
    cat <<'HELP'
Usage: bash crates/bindings/csharp/client.sh SDK_PREFIX EMPTY_OUTPUT_DIR NUPKG
Install one TerminalEngine NuGet package and publish its consumer to EMPTY_OUTPUT_DIR/client.
scripts/replay-native-client.sh runs the consumer.
All paths must be absolute. NUPKG must be a regular file, not a symlink, with the content of SDK_PREFIX.
The output directory must be empty and outside the checkout.
Requires the .NET 10 SDK. PYTHON defaults to python3.
Nothing is downloaded. All build output, caches and packages stay in EMPTY_OUTPUT_DIR until the end.
HELP
}
[[ $# != 1 || ( $1 != --help && $1 != -h ) ]] || { usage; exit 0; }
[[ $# == 3 ]] || { usage >&2; exit 2; }
for path in "$1" "$2"; do
    [[ $path == /* && -d $path ]] || { echo "Expected an absolute existing directory: $path" >&2; exit 2; }
done
here=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
sdk=$1
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'The output directory must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'The output directory must be empty.' >&2; exit 2; }
export PYTHON=${PYTHON:-python3}

build=$out/build
client=$build/client
export DOTNET_CLI_HOME=$build/home NUGET_PACKAGES=$build/packages
export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 MSBUILDDISABLENODEREUSE=1
# One compilation gains nothing from a compiler server, which would outlive this script.
export UseSharedCompilation=false NuGetAudit=false
mkdir -p "$DOTNET_CLI_HOME" "$build/tmp" "$build/consumer"
package=$("$PYTHON" -I "$root/scripts/native_distributions.py" retain csharp "$3" "$sdk" "$build/feed")
version=${package##*/TerminalEngine.}
version=${version%.nupkg}
# The consumer can restore only from this package. It has no path to the SDK sources.
cat > "$build/consumer/nuget.config" <<XML
<?xml version="1.0" encoding="utf-8"?>
<configuration>
  <packageSources>
    <clear />
    <add key="terminal-engine" value="$build/feed" />
  </packageSources>
</configuration>
XML
cp "$here"/proof/* "$build/consumer/"
# Debug symbols would record the build directory.
TMPDIR=$build/tmp dotnet publish "$build/consumer/Proof.csproj" --configuration Release --output "$client" \
    -p:TerminalEngineVersion="$version" -p:RestoreConfigFile="$build/consumer/nuget.config" -p:DebugType=none
# NuGet must restore the supplied distributable, not another package with the same version.
restored=("$NUGET_PACKAGES/terminalengine"/*/*.nupkg)
[[ ${#restored[@]} == 1 ]] || { echo 'Expected exactly one restored TerminalEngine package.' >&2; exit 1; }
cmp "$package" "${restored[0]}"
# The package installs its own library. Later runs replace it through this link.
installed=$client/runtimes/linux-x64/native/libterminal_engine_interop.so
cmp "$sdk/lib/libterminal_engine_interop.so.1" "$installed"
ln -sf ../../../lib/libterminal_engine_interop.so.1 "$installed"
cp "$root/crates/bindings/conformance/local-pty.tsv" "$here/replay.sh" "$sdk/schema.json" "$client/"
"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
