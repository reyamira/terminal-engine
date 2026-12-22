#!/usr/bin/env bash
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
usage() {
    cat <<'HELP'
Usage: package.sh SDK_PREFIX OUTPUT_DIR
Build the TerminalEngine NuGet package from an extracted native SDK and print its path.
The package contains the typed C# API and the native library for x86_64 Linux with glibc.
Its API contains the features of SDK_PREFIX. No tests run and nothing is downloaded.
Requires the .NET 10 SDK and Python 3.11+ (set PYTHON to select an interpreter).

Install the package in a net10.0 project from OUTPUT_DIR as a local source:
  dotnet add PROJECT package TerminalEngine --version VERSION --source OUTPUT_DIR
HELP
}
case $#:${1-} in
    1:--help|1:-h) usage; exit 0 ;;
    2:*) ;;
    *) usage >&2; exit 2 ;;
esac
[[ $(uname -sm) == 'Linux x86_64' ]] || { echo 'Requires x86_64 Linux.' >&2; exit 2; }
python=${PYTHON:-python3}
for tool in dotnet "$python"; do
    command -v "$tool" >/dev/null || { echo "Missing required tool: $tool" >&2; exit 2; }
done
sdk=$(cd "$1" && pwd -P)
library=$sdk/lib/libterminal_engine_interop.so.1
package_tool=$root/scripts/native_package.py
version=$("$python" "$package_tool" version "$sdk")
mkdir -p "$2"
out=$(cd "$2" && pwd -P)

stage=$(mktemp -d "$out/.csharp.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
project=$stage/project
mkdir -p "$project/runtimes/linux-x64/native"
cp "$here"/package/* "$project/"
cp -R "$sdk"/{LICENSE-MIT,LICENSE-APACHE,BUILD.json,notices} "$project/"
install -m755 "$library" "$project/runtimes/linux-x64/native/libterminal_engine_interop.so"
# Generate only declarations known to this checkout, after checking the library's layouts.
"$python" -I "$root/crates/c/schema.py" dump "$library" "$project/schema.json"
"$python" -I "$here/generate.py" "$project/schema.json" "$project"

# Keep standalone packaging free of compiler or build servers.
export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 MSBUILDDISABLENODEREUSE=1
export UseSharedCompilation=false NuGetAudit=false
# check.sh owns this unique server and shuts it down before sealing the client.
if [[ -n ${SharedCompilationId:-} && -n ${TerminalEngineCompilerServerPathFile:-} ]]; then
    export UseSharedCompilation=true
fi
dotnet pack "$project/TerminalEngine.csproj" --configuration Release --output "$stage/feed" \
    -p:Version="$version" -p:PathMap="$project=/_" -p:IncludeSourceRevisionInInformationalVersion=false \
    -p:DebugType=none >&2
package=TerminalEngine.$version.nupkg
"$python" "$package_tool" normalize "$stage/feed/$package"
mv -f "$stage/feed/$package" "$out/$package"
"$python" "$package_tool" checksum "$out/$package"
printf '%s\n' "$out/$package"
