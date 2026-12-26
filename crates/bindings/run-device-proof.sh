#!/usr/bin/env bash
set -euo pipefail
binding_root="$(cd -P "$(dirname "$0")" && pwd)"
root=$(cd "$binding_root/../.." && pwd)
usage() {
    cat <<'HELP'
Usage: run-device-proof.sh DEVICE_BIN [GENERATOR_OPTIONS...]
Generate Python bindings and test approved application calls against real device CLI processes.
Build DEVICE_BIN from terminal-engine-remote with --features device (or directory).
Pass --directory to include the typed directory contract.
GENERATOR_OPTIONS match generate-bindings.sh, including --library and --profile.
Requires Python 3.11+ (PYTHON), /bin/cat, and POSIX PTYs.
HELP
}
case "${1:-}" in
    --help|-h) usage; exit 0 ;;
    "") usage >&2; exit 2 ;;
esac
device_bin="$1"
shift
[[ "$device_bin" == /* ]] || device_bin="$PWD/$device_bin"
[[ -x "$device_bin" ]] || { echo "Missing device CLI executable: $device_bin" >&2; exit 2; }

prove_device() {
    local generated
    generated=$("$binding_root/generate-bindings.sh" --device "$@" python)
    PYTHONPATH="$generated/python${PYTHONPATH:+:$PYTHONPATH}" \
        "${PYTHON:-python3}" "$binding_root/python/device-proof.py" "$device_bin"
}

source "$root/scripts/verification-workspace.sh"
te_verify_run "$root" device-proof prove_device "$@"
