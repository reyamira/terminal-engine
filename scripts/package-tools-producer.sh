#!/usr/bin/env bash
# Package exact host binaries supplied by Gihon, without invoking a compiler.
set -euo pipefail
export LC_ALL=C
umask 022
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
if (($#)); then
  echo 'Usage: bash scripts/package-tools.sh' >&2
  exit 2
fi
host=${TE_TOOLS_TARGET:?The graph sets the tools target}
version=$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["package"]["version"])')
name=terminal-engine-tools-$version-$host
baseline=${TERMINAL_ENGINE_GLIBC:-}
if [[ -n $baseline ]]; then
  [[ $baseline =~ ^2\.[0-9]+$ ]] || { echo 'Expected glibc 2.MINOR' >&2; exit 2; }
  name+=-glibc$baseline
fi
mkdir -p target/packages
stage=$(mktemp -d target/packages/.tools.XXXXXXXX)
trap 'rm -rf -- "$stage"' EXIT
bundle=$stage/$name
mkdir -p "$bundle"/{bin,clients,licenses}
dependency=GIHON_DEP_tools_binaries_${TE_TOOLS_HOST//-/_}
compiled=${!dependency:?The graph supplies the exact compiled tools}
cp "$compiled"/terminal-engine-* "$bundle/bin/"
chmod 755 "$bundle"/bin/*  # Gihon outputs do not keep the executable bit.
cp "$compiled/PLATFORM.txt" "$bundle/PLATFORM.txt"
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
python3 -B scripts/artifact_privacy.py "$stage/$name.tar.gz"
mv "$stage/$name.tar.gz" target/packages/
sha256sum "target/packages/$name.tar.gz"
if [[ -n ${GIHON_OUTPUT:-} ]]; then
  mkdir -p "$GIHON_OUTPUT"
  cp "target/packages/$name.tar.gz" "$GIHON_OUTPUT/$name.tar.gz"
fi
