#!/usr/bin/env bash
set -euo pipefail
root="$(cd -P "$(dirname "$0")" && pwd)"
if [[ "${1:-}" == --help || "${1:-}" == -h || $# -ne 1 ]]; then
    echo "Usage: run-typescript-proof.sh OPERATIONS_BINARY"
    echo "Generate and compile CLI, socket, MCP and remote TypeScript; run a real local PTY client proof."
    exit "$(( $# == 1 ? 0 : 2 ))"
fi
binary="$1"
[[ "$binary" == /* ]] || binary="$PWD/$binary"
[[ -x "$binary" ]] || { echo "Missing operations binary: $binary" >&2; exit 2; }
command -v tsc >/dev/null
command -v node >/dev/null
output="$(mktemp -d "${TMPDIR:-/tmp}/terminal-typescript-proof.XXXXXX")"
trap 'rm -rf "$output"' EXIT
"$binary" typescript --surface cli > "$output/local.ts"
"$binary" typescript --surface socket > "$output/socket.ts"
"$binary" typescript --surface mcp > "$output/mcp.ts"
"$binary" remote typescript --surface cli > "$output/remote.ts"
cp "$root/typescript/proof.ts" "$output/proof.ts"
tsc --strict --target ES2020 --module commonjs --skipLibCheck --outDir "$output/js" "$output/"*.ts
node "$output/js/proof.js" "$binary"
