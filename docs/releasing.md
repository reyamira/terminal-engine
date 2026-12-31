# Releasing

Maintainers release with one GitHub Actions workflow.
Packaging, CI and releases support Linux x86_64 GNU only.

## What a release ships

- Seven crates on crates.io: `terminal-engine-vt-sys`, `terminal-engine-vt`, `terminal-engine-render-interop`,
  `terminal-engine-glyphon`, `terminal-engine`, `terminal-engine-remote` and `terminal-engine-operations`.
- The browser package `@reyamira/terminal-engine` on npm.
- A GitHub release with the [C](client-interfaces.md#native-c-sdk), [Python](python.md), [Node](node.md) and
  [Go](client-interfaces.md#go-sdk) SDKs, the [browser host](client-interfaces.md#browser-host-archive),
  the npm `.tgz` and `SHA256SUMS`.

One Ubuntu 24.04 container builds the release files. The native binaries need glibc 2.39 or newer.
Rust code uses the normal release optimization. Ghostty uses `ReleaseFast`.
The packages include their license notices and required source notices.

## Release a version

On GitHub, open Actions, select **Release**, then **Run workflow** on `main`.
Use a stable `X.Y.Z` version that is newer than the newest `v*` tag and npm `latest`.

Choose **Local** (default) or **GitHub-hosted** for `build` and `verify`. Preparation and publishing always use GitHub-hosted runners.
For **Local**, check that `te-build` and `te-verify` are online. If either is offline, its job waits without automatic fallback.
To switch, cancel the waiting run and start a new run with the same version and **GitHub-hosted**.

`.github/workflows/release.yml` runs six jobs:

1. `prepare` sets the version in the manifests, lock files and documentation, in one commit on top of `main`.
   It pushes this commit as branch `release/vVERSION`.
   It does not change `main`. The release tag carries the released version.
2. `build` builds the six packages and `SHA256SUMS` in the container. This job publishes nothing.
   If the GitHub release already exists and is public, this job downloads and checks its files instead.
3. `verify` runs alongside `build`. It compiles the seven packaged crates without any publishing credential.
4. `crates` publishes the missing crates to crates.io. It compiles nothing.
5. `github` uploads the files to a draft, compares their names and digests, then publishes the release.
   This creates the tag `vVERSION`. The release and the tag cannot change later.
6. `npm` publishes the same `.tgz` and checks the npm integrity and `latest`.

Every publishing job first checks the live state of crates.io, npm and GitHub with `scripts/release-state.sh`.
It stops if someone other than `arimxyer` started or re-ran it, if a crate of this version is yanked,
or if a public crate comes from another commit.

After a release, update the install examples and links on `main` with a pull request.
Check `README.md`, `docs/embedding.md`, `docs/remote.md`, `website/content/quickstart.md` and the registry example in `crates/native/libghostty-vt/README.md`.
Keep the VT path dependency aligned with its checkout manifest.
The release commit already has these updates.

You can delete the branch `release/vVERSION` after the release is complete. If it is deleted earlier, run
**Re-run all jobs**: the public crates name their commit, and the workflow makes the branch again.

## When a job fails

| Situation | What to do |
| --- | --- |
| A network or service error | **Re-run failed jobs**. Finished steps are not repeated or are recognized. |
| A bug, and no crate is public | Merge the fix, then run the workflow again with the same version. |
| A bug in the workflow, and a crate is public | Merge the fix, then run the workflow again with the same version. |
| A bug in the packages, and a crate is public | Merge the fix, then release a newer version. |

After the first crate is public, the release commit is final. A new run with the same version continues that commit
and shows a warning. It does not contain later changes from `main`.
**Re-run all jobs** is also safe, but it can build the files again.
If a newer run already prepared the same version from a newer `main`, the older run stops and changes nothing.

After a newer release is public, an old one can finish only if it has public crates. It then never becomes `latest`:
GitHub marks it as not latest, and npm gives it the tag `previous`.

Releases run one at a time. Up to 100 more runs wait. GitHub does not promise their order.

If npm `latest` is older than VERSION at the end, check that npm shows the integrity from the message,
then run `npm dist-tag add @reyamira/terminal-engine@VERSION latest`. Never move `latest` to an older version.

## Build the packages by hand

```sh
bash scripts/build-release.sh
```

This needs Linux x86_64, Git and Docker. It works on any branch and publishes nothing.
The files are in `target/release-files/VERSION`, where VERSION is the version of the checkout.
The container uses `target/release-cache` by default. The local build runner sets `TE_RELEASE_CACHE` outside the checkout.
The container keeps separate Zig workspaces for native, browser and WebGPU builds under `/cache/ghostty`.
Only use a trusted, writable build cache. The verification runner has a separate cache.
Each runner downloads the pinned Ghostty archive once into its own cache.
Each native build checks the archive checksum before extracting its private copy.

Local SDK and browser scripts use `target/packaging` unless you set `CARGO_TARGET_DIR`.
For a local crates.io dry run, use `bash scripts/verify-release.sh` from the repository root.
It publishes nothing and removes its temporary Cargo builds after the check.

The verification runner keeps Cargo's target directory and Zig's caches outside the checkout.
On Linux, you can use the same native build cache with `rsync` and `flock` installed:

```sh
ZIG="$PWD/scripts/cache-zig.sh" ZIG_GLOBAL_CACHE_DIR="$HOME/.cache/terminal-engine-verify/zig-global" bash scripts/verify-release.sh
```

Each packaged crate still stages its own verified sources and gets its own installed library.
The launcher copies changed inputs to stable paths under `~/.cache/terminal-engine-verify` so Zig can reuse unchanged work.
Only the verification account should write to its cache. The SDK builds and publishing jobs do not use it.

## One-time setup

- GitHub: environments `crates-io` and `npm-production`, both limited to the branch `main`.
- crates.io, for each of the seven crates: a trusted publisher with repository `reyamira/terminal-engine`,
  workflow `release.yml` and environment `crates-io`.
- npm: a trusted publisher with repository `reyamira/terminal-engine`, workflow `release.yml`,
  environment `npm-production` and permission to publish. npm removes it after two days without a publication.

## Checks

One pull request job, `ci` in `.github/workflows/ci.yml`, runs:

```sh
cargo fmt --all --check
cargo test --locked --workspace
```

The job skips both commands only when all changes are under `docs/` or `website/`.
Every change to the root `README.md` runs both commands because rustdoc tests its examples.

A push to `main` can compile test targets to fill the CI cache, but it does not run the tests.
The release workflow compiles packaged crates but does not run the test suite. Release only from a green `main`.

CI and releases do not compare APIs or ABIs, replay calls from earlier clients, scan for private data, or review licenses.
Packages collect their license notices. CI and releases do not run GPU, browser, or other platform tests.
Releases have no custom signature or attestation. `SHA256SUMS` detects changed bytes, not their origin.
For other checks that you need, see [development](development.md) and [performance](performance.md).
