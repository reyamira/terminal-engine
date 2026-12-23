#!/usr/bin/env bash
set -euo pipefail
binding_root=$(cd -P "$(dirname "$0")" && pwd)
usage() {
  cat <<'HELP'
Usage: bash crates/bindings/package-typescript.sh SDK_PREFIX EMPTY_OUTPUT_DIR REPLACEMENT_SDK_PREFIX
Build and verify the self-contained @terminal-engine/node npm tarball for Linux x86_64 glibc.
All paths must be absolute. Requires Node.js 20+, npm, TypeScript build dependencies,
a C++17 compiler, Node headers, readelf and Python.
Set PYTHON, REMOTE_FIXTURE and DEVICE_BIN.
The producer builds the N-API addon and embeds the SDK library, BUILD.json and notices.
The installed consumer uses no compiler, Rust, Cargo, Zig or source checkout.
It verifies bundled loading, API parity, local, remote, device and library replacement.
It also installs and verifies the JavaScript and platform packages for the npm registry.
The exact installed tarball remains in OUTPUT_DIR/packages, without a checksum sidecar.
Use typescript/package.sh to keep the registry packages or to package another target.
This package is separate from the browser package. Nothing is published.
Install with: npm install --offline --ignore-scripts /absolute/path/ARCHIVE.tgz
Import from '@terminal-engine/node'. No SDK path override is required.
Consumers require Node.js 18+, the minimum glibc version in BUILD.json and the system libstdc++
that Node.js itself uses. PLATFORM.json records its minimum version.
HELP
}
case ${1:-} in
  --help|-h) usage; exit 0 ;;
esac
[[ $# == 3 ]] || { usage >&2; exit 2; }
bash "$binding_root/typescript/check.sh" "$@" >&2
shopt -s nullglob
archives=("$2/packages/"*.tgz)
((${#archives[@]} == 1)) || { echo 'Expected exactly one tested npm archive.' >&2; exit 1; }
printf '%s\n' "${archives[0]}"
