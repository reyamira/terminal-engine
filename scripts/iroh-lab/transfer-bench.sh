#!/usr/bin/env bash
# Build outside isolation, then pass the executable path. No host network changes.
# cargo build --release --manifest-path scripts/iroh-lab/Cargo.toml --features blobs --bin blobs
# scripts/iroh-lab/transfer-bench.sh scripts/iroh-lab/target/release/blobs
set -euo pipefail

if [[ $# != 1 || $1 == --help || $1 == -h ]]; then
    echo "Usage: $0 /path/to/blobs" >&2
    echo "Requires Linux unprivileged user/network namespaces, iproute2 netem, ethtool, ping, and a built blobs binary." >&2
    echo "Profile: 2 MiB terminal output, 16 ms RTT, 0.5% packet loss, seed 42, three samples per path." >&2
    exit 2
fi
for tool in unshare ip tc ethtool ping readlink realpath bash; do
    command -v "$tool" >/dev/null || { echo "Missing command: $tool" >&2; exit 77; }
done
binary=$(realpath -- "$1")
[[ -x $binary ]] || { echo "Not an executable: $binary" >&2; exit 2; }
[[ $EUID != 0 ]] || { echo "Run as an unprivileged user, not root." >&2; exit 77; }
parent_netns=$(readlink /proc/self/ns/net)

# unshare creates a network namespace before any link or qdisc operation.
# Failure exits without fallback to the host namespace or an unimpaired run.
exec unshare --user --map-root-user --net bash -euo pipefail -c '
    binary=$1
    export IROH_LAB_PARENT_NETNS=$2
    export IROH_LAB_NETNS=$(readlink /proc/self/ns/net)
    [[ $IROH_LAB_NETNS != "$IROH_LAB_PARENT_NETNS" ]] || exit 77
    mapfile -t links < <(ip -o link show)
    [[ ${#links[@]} == 1 && ${links[0]} == *" lo:"* ]] || {
        echo "Expected an isolated namespace with loopback only." >&2
        exit 77
    }
    ip link set lo mtu 1500
    ip link set lo up
    tc qdisc add dev lo root netem limit 10000 delay 8ms loss random 0.5% seed 42
    tc -s qdisc show dev lo
    # Netem must drop individual datagrams, not large offloaded UDP batches.
    ethtool -K lo gso off gro off tso off tx-udp-segmentation off
    # ICMP is only a live RTT probe. Actual UDP loss and traffic counters are
    # checked separately around every transfer by the benchmark process.
    echo "isolation=user+net namespace=$IROH_LAB_NETNS interfaces=lo mtu=1500 udp_gso=off gro=off"
    ping -n -c 3 -i 0.02 -w 2 127.0.0.1
    exec "$binary" --benchmark
' transfer-bench "$binary" "$parent_netns"
