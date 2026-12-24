#!/usr/bin/env bash
# Install from a matching checkout. Cargo itself never contacts the registry.
set -euo pipefail
cd "$(dirname "$0")/.."
repo=reyamira/terminal-engine
store=ghcr.io/$repo-ci-vt
(($# == 0)) || { echo 'Usage: bash scripts/install-vt.sh' >&2; exit 2; }
for tool in oras gh jq python3; do command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 2; }; done
key=$(python3 -B scripts/ci-vt.py key)
mkdir -p target
stage=$(mktemp -d target/.vt.XXXXXXXX)
trap 'rm -rf "$stage"' EXIT
# Fetch one raw blob, never a registry-selected output path or unpacked layer.
if ! manifest=$(oras manifest fetch "$store:$key"); then
    echo 'No accessible VT prebuild. Use the pinned source build instead.' >&2
    exit 3
fi
digest=$(jq -er '.layers | select(length == 1) | .[0].digest | select(test("^sha256:[0-9a-f]{64}$"))' <<< "$manifest")
archive=$stage/ghostty-vt.tar.gz
oras blob fetch "$store@$digest" -o "$archive"
gh attestation verify "$archive" --repo "$repo" --signer-workflow "$repo/.github/workflows/ci.yml" \
    --source-ref refs/heads/main --deny-self-hosted-runners
tar -xzf "$archive" -C "$stage" ci-vt
hash=$(sha256sum "$stage/ci-vt/manifest.json")
if [[ -e target/ci-vt || -L target/ci-vt ]]; then
    python3 -B scripts/ci-vt.py verify
    cmp "$stage/ci-vt/manifest.json" target/ci-vt/manifest.json
else
    mv -T "$stage/ci-vt" target/ci-vt
fi
python3 -B scripts/ci-vt.py verify
printf 'export TE_CI_VT=%q\nexport TE_CI_VT_MANIFEST_SHA256=%s\nexport LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast\n' \
    "$PWD/target/ci-vt" "${hash%% *}"
