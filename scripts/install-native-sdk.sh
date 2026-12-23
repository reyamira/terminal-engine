#!/usr/bin/env bash
# Install a release attachment without a Rust or Zig toolchain.
set -euo pipefail
if [[ $# != 4 || ! $1 =~ ^[a-f0-9]{40}$ ]]; then
    echo 'Usage: bash scripts/install-native-sdk.sh TRUSTED_COMMIT ARCHIVE.tar.gz ATTESTATION.jsonl NEW_DIRECTORY' >&2
    exit 2
fi
commit=$1 archive=$2 bundle=$3 destination=$4
repo=reyamira/terminal-engine
[[ $(uname -sm) == 'Linux x86_64' ]] || { echo 'Requires Linux x86-64 with glibc' >&2; exit 1; }
host=$(getconf GNU_LIBC_VERSION)
[[ $host == glibc\ * ]] || { echo 'Requires glibc, not musl' >&2; exit 1; }
[[ ! -e $destination && ! -L $destination ]] || { echo 'Refusing to replace an existing installation' >&2; exit 1; }
stage=$(mktemp -d -- "${destination}.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
cp -- "$archive" "$stage/sdk.tar.gz"
cp -- "$bundle" "$stage/attestation.jsonl"
gh attestation verify "$stage/sdk.tar.gz" --bundle "$stage/attestation.jsonl" --repo "$repo" --source-digest "$commit" \
    --source-ref refs/heads/main --signer-workflow "$repo/.github/workflows/ci.yml" --deny-self-hosted-runners
mkdir "$stage/sdk"
tar -xzf "$stage/sdk.tar.gz" --strip-components=1 --no-same-owner --no-same-permissions -C "$stage/sdk"
(
    cd "$stage/sdk"
    sha256sum --check --strict --quiet SHA256SUMS
    jq -e --arg commit "$commit" '.schema == 1 and .name == "terminal-engine-c" and
        .source.commit == $commit and .source.dirty == false and .source.profile == "release" and
        .target.os == "linux" and .target.architecture == "x86_64" and
        .features == ["local", "remote", "device", "directory"] and
        (.target.minimum_glibc | type == "string")' BUILD.json >/dev/null
    library_sha=$(jq -er '.target.library_sha256' BUILD.json)
    printf '%s  %s\n' "$library_sha" lib/libterminal_engine_interop.so.1 | sha256sum --check --strict --quiet
    minimum=$(jq -er '.target.minimum_glibc' BUILD.json)
    printf '%s\n' "$minimum" "${host#glibc }" | sort -VC || { echo "Requires glibc $minimum or newer" >&2; exit 1; }
)
mv -T -- "$stage/sdk" "$destination"
printf 'Installed the full Linux native SDK in %s\n' "$destination"
