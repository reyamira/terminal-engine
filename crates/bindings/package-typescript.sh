#!/usr/bin/env bash
set -euo pipefail
binding_root=$(cd -P "$(dirname "$0")" && pwd)
usage() {
  cat <<'HELP'
Usage: bash crates/bindings/package-typescript.sh SDK_PREFIX EMPTY_OUTPUT_DIR REPLACEMENT_SDK_PREFIX
Build and verify an installable @terminal-engine/native npm tarball for Linux x86_64 glibc.
All paths must be absolute. Requires Node.js 20+, npm, TypeScript build dependencies,
C++17, Node headers, readelf and Python. Set PYTHON, REMOTE_FIXTURE and DEVICE_BIN.
The producer builds the N-API addon and embeds the SDK library, BUILD.json and notices.
The installed consumer uses no compiler, Rust, Cargo, Zig or source checkout.
It verifies bundled loading, API parity, local, remote, device and library replacement.
The exact installed tarball remains in OUTPUT_DIR/packages, without a checksum sidecar.
This native package is separate from the browser package. Nothing is published.
Install with: npm install --offline --ignore-scripts /absolute/path/terminal-engine-native-VERSION.tgz
Import from '@terminal-engine/native'. No SDK path override is required.
The host must meet the minimum glibc version in BUILD.json and provide system C++ libraries.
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
