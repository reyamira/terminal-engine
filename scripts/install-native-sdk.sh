#!/usr/bin/env bash
# Install a release attachment without a Rust or Zig toolchain.
set -euo pipefail
allow_local=false
if [[ ${1:-} == --allow-local-origin ]]; then
    allow_local=true
    shift
fi
if [[ $# != 4 || ! $1 =~ ^[a-f0-9]{40}$ ]]; then
    echo 'Usage: bash scripts/install-native-sdk.sh [--allow-local-origin] TRUSTED_COMMIT ARCHIVE.tar.gz ATTESTATION.jsonl NEW_DIRECTORY' >&2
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
if [[ $allow_local == true ]]; then
    # This explicit opt-in trusts the approved local build host, not a hosted build.
    gh attestation verify "$stage/sdk.tar.gz" --bundle "$stage/attestation.jsonl" --repo "$repo" \
        --predicate-type https://terminal-engine.dev/attestations/local-release/v1 \
        --source-digest "$commit" --source-ref refs/heads/main --signer-digest "$commit" \
        --signer-workflow "$repo/.github/workflows/sign-local.yml" --deny-self-hosted-runners \
        --format json > "$stage/verified.json"
    archive_sha=$(sha256sum "$stage/sdk.tar.gz")
    archive_sha=${archive_sha%% *}
    jq -e --arg commit "$commit" --arg file "native/${archive##*/}" --arg digest "$archive_sha" '
        length > 0 and all(.[];
            .verificationResult.statement |
            .predicateType == "https://terminal-engine.dev/attestations/local-release/v1" and
            any(.subject[]; .digest.sha256 == $digest) and
            (.predicate |
                .schema == 1 and .origin == "local-linux" and .verification == "hosted-static" and
                .source == {repository: "reyamira/terminal-engine", commit: $commit, ref: "refs/heads/main"} and
                .approval.method == "workflow_dispatch" and
                (.approval.actor | type == "string" and length > 0) and
                (.approval.asset_id | test("^[1-9][0-9]*$")) and
                (.approval.bundle_sha256 | test("^[0-9a-f]{64}$")) and
                .files[$file] == $digest))
    ' "$stage/verified.json" >/dev/null
else
    # Keep the original hosted-build trust policy unless the consumer opts in.
    gh attestation verify "$stage/sdk.tar.gz" --bundle "$stage/attestation.jsonl" --repo "$repo" \
        --source-digest "$commit" --source-ref refs/heads/main \
        --signer-workflow "$repo/.github/workflows/ci.yml" --deny-self-hosted-runners
fi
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
