#!/usr/bin/env bash
# Opt-in real local faults. No host firewall changes or external peers.
set -euo pipefail
script=$(realpath "$0")
cd "$(dirname "$script")/.."

namespace=$(readlink /proc/self/ns/net)
if [[ -z ${TERMINAL_ENGINE_FAULT_PARENT_NETNS:-} ]]; then
  source "$PWD/scripts/verification-workspace.sh"
  te_verify_run "$PWD" remote-faults unshare --user --map-root-user --net --pid --fork --kill-child -- env \
    TERMINAL_ENGINE_FAULT_PARENT_NETNS="$namespace" bash "$script" "$@"
  exit
fi
if [[ "$namespace" == "$TERMINAL_ENGINE_FAULT_PARENT_NETNS" ]]; then
  echo 'Refusing faults without a private network namespace.' >&2
  exit 1
fi
while read -r interface _; do
  if [[ "$interface" != lo ]]; then
    echo 'Refusing faults outside a loopback-only network namespace.' >&2
    exit 1
  fi
done < <(ip -brief link)
ip link set lo up
nft add table inet terminal_engine_remote_faults
trap 'nft delete table inet terminal_engine_remote_faults' EXIT
nft 'add chain inet terminal_engine_remote_faults output { type filter hook output priority 0; policy accept; }'
export TERMINAL_ENGINE_FAULT_ISOLATED=1
export GHOSTTY_SOURCE_ARCHIVE="$PWD/target/sources/ghostty.tar.gz"
export GHOSTTY_ZIG_SYSTEM_DIR="$PWD/target/sources/deps"
export PYTHONDONTWRITEBYTECODE=1
cargo test --release --locked -p terminal-engine-remote --test recovery_workload \
  -- real_fault_workload --exact --ignored --nocapture --test-threads=1 "$@"
cargo test --release --locked -p terminal-engine-remote --test recovery_faults -- --nocapture
