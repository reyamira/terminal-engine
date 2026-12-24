#!/usr/bin/env bash
# Produce the host tools archive inside the shared Gihon graph.
set -euo pipefail
export LC_ALL=C
umask 022
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
if (($#)); then
  echo 'Usage: bash scripts/package-tools.sh' >&2
  exit 2
fi
host=$("${RUSTC:-rustc}" -vV | sed -n 's/^host: //p')
case "$host" in
  *-linux-gnu) ;;
  *) echo "Host tools require a GNU/Linux build host, got $host" >&2; exit 1 ;;
esac
if [[ ${CARGO_BUILD_TARGET:-$host} != "$host" ]]; then
  echo 'Build host tools without a foreign CARGO_BUILD_TARGET.' >&2
  exit 1
fi
version=$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["package"]["version"])')
name=terminal-engine-tools-$version-$host
build=(cargo build)
baseline=${TERMINAL_ENGINE_GLIBC:-}
if [[ -n $baseline ]]; then
  [[ $baseline =~ ^2\.[0-9]+$ ]] || { echo 'Expected glibc 2.MINOR' >&2; exit 2; }
  build=(cargo zigbuild --target "$host.$baseline")
  name+=-glibc$baseline
fi
mkdir -p target/packages
stage=$(mktemp -d target/packages/.tools.XXXXXXXX)
trap 'rm -rf -- "$stage"' EXIT
bundle=$stage/$name
mkdir -p "$bundle"/{bin,clients,licenses}
"${build[@]}" --release --locked --bins -p terminal-engine-operations -p terminal-engine-remote \
  --features terminal-engine-operations/remote,terminal-engine-remote/directory,terminal-engine-remote/relay-server,terminal-engine-remote/blobs,terminal-engine-remote/delivery-store \
  --message-format=json-render-diagnostics | python3 -c '
import json, pathlib, shutil, sys
expected = {"terminal-engine-" + suffix for suffix in ("operations", "remote", "device", "supervisor")}
for line in sys.stdin:
    event = json.loads(line)
    if event["reason"] != "compiler-artifact" or not event.get("executable"):
        continue
    target = event["target"]["name"]
    if target in expected:
        shutil.copy(event["executable"], pathlib.Path(sys.argv[1]) / target)
        expected.remove(target)
if expected:
    sys.exit(f"missing binaries: {sorted(expected)}")
' "$bundle/bin"
# Record requirements from the actual linked executables, not the build OS.
{
  printf 'Target: %s\n' "$host"
  "${RUSTC:-rustc}" --version
  for binary in "$bundle"/bin/*; do
    printf '\n%s\n' "${binary##*/}"
    readelf -hW "$binary" | grep -E 'Class:|Machine:'
    dynamic=$(readelf -dW "$binary")
    grep NEEDED <<< "$dynamic"
    required=$(readelf -VW "$binary" | grep -oE 'GLIBC_[0-9.]+' | sort -Vu | tail -1)
    echo "$required"
    if [[ -n $baseline ]] && ! printf '%s\n' "$required" "GLIBC_$baseline" | sort -Vc; then
      echo "$binary requires $required, newer than glibc $baseline" >&2
      exit 1
    fi
    if grep -E 'RPATH|RUNPATH' <<< "$dynamic"; then
      echo "Unexpected runtime search path in $binary" >&2
      exit 1
    fi
  done
} > "$bundle/PLATFORM.txt"
ops=$bundle/bin/terminal-engine-operations
for surface in cli socket mcp; do
  "$ops" typescript --surface "$surface" > "$bundle/clients/$surface.ts"
  "$ops" manifest --surface "$surface" > "$bundle/clients/$surface.json"
done
cp crates/operations/typescript/wire-codec.ts crates/operations/examples/integration.py "$bundle/clients/"
"$ops" remote typescript --surface cli > "$bundle/clients/remote.ts"
"$ops" remote manifest --surface cli > "$bundle/clients/remote.json"
cp LICENSE-* scripts/license-inventory.json resources/ghostty/NOTICE*.txt resources/ghostty/licenses/* "$bundle/licenses/"
cp -R crates/native/libghostty-vt-sys/licenses "$bundle/licenses/native"
cp docs/{client-interfaces,device,relay,remote,supervisor}.md scripts/relay/terminal-engine-relay@.service "$bundle/"
(
  cd "$bundle"
  find . -type f ! -name SHA256SUMS -print0 | LC_ALL=C sort -z | xargs -0 sha256sum > SHA256SUMS
)
tar --sort=name --mtime="@${SOURCE_DATE_EPOCH:-0}" --mode=u+rwX,go+rX,go-w --owner=0 --group=0 --numeric-owner -C "$stage" -cf - "$name" | gzip -n > "$stage/$name.tar.gz"
mv "$stage/$name.tar.gz" target/packages/
sha256sum "target/packages/$name.tar.gz"
if [[ -n ${GIHON_OUTPUT:-} ]]; then
  mkdir -p "$GIHON_OUTPUT"
  cp "target/packages/$name.tar.gz" "$GIHON_OUTPUT/$name.tar.gz"
fi
