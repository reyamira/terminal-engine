#!/usr/bin/env bash
# Certbot deploy hook; other ACME clients can pass their PEM directory as argument 2.
set -euo pipefail
state=${1:?Usage: acme-renew.sh STATE [PEM_DIRECTORY]}
lineage=${2:-${RENEWED_LINEAGE:?Set RENEWED_LINEAGE or pass a PEM directory}}
script=$(realpath "$(dirname "$0")/manage.py")
binary=${TERMINAL_ENGINE_DEVICE:-/usr/local/bin/terminal-engine-device}
offline=()
case ${RELAY_OFFLINE:-0} in
  0) ;;
  1) offline=(--offline) ;;
  *) echo "RELAY_OFFLINE must be 0 or 1" >&2; exit 1 ;;
esac
if [[ $EUID != 0 ]]; then
  exec /usr/bin/python3 "$script" --binary "$binary" renew "$state" \
    --certificate "$lineage/fullchain.pem" --private-key "$lineage/privkey.pem" "${offline[@]}"
fi

# Copy before giving the relay user access. That user cannot redirect root's writes.
user=${RELAY_USER:-terminal-engine-relay}
group=$(id -gn "$user")
scratch=$(mktemp -d /run/terminal-engine-renew.XXXXXXXX)
trap 'rm -rf -- "$scratch"' EXIT
install -m 600 "$lineage/fullchain.pem" "$scratch/fullchain.pem"
install -m 600 "$lineage/privkey.pem" "$scratch/privkey.pem"
chown "$user:$group" "$scratch/fullchain.pem" "$scratch/privkey.pem"
chown "$user:$group" "$scratch"
runuser -u "$user" -- /usr/bin/python3 "$script" --binary "$binary" renew "$state" \
  --certificate "$scratch/fullchain.pem" --private-key "$scratch/privkey.pem" "${offline[@]}"
