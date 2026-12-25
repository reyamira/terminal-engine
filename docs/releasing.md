# Releasing

Maintainers release from Linux x86_64 GNU with one script.
Packaging, CI and releases support this target only.

## What a release ships

- Seven crates on crates.io: `terminal-engine-vt-sys`, `terminal-engine-vt`, `terminal-engine-render-interop`,
  `terminal-engine-glyphon`, `terminal-engine`, `terminal-engine-remote` and `terminal-engine-operations`.
- The browser package `@reyamira/terminal-engine` on npm.
- A GitHub release with the [C](client-interfaces.md#native-c-sdk), [Python](python.md), [Node](node.md) and
  [Go](client-interfaces.md#go-sdk) SDKs, the [browser host](client-interfaces.md#browser-host-archive),
  the npm `.tgz` and `SHA256SUMS`.

All binaries come from one Ubuntu 24.04 container and need glibc 2.39 or newer.
Rust code uses the normal release optimization. Ghostty uses `ReleaseFast`.
The packages include their license notices and required source notices.

## Release a version

You need Git with push access to `main`, Docker, Cargo, a recent `gh` that prints the workflow run URL, `curl`, `jq`, OpenSSL and Python 3.11 or newer.
Log in once with `cargo login` and `gh auth login`.
npm uses trusted publishing from the `npm-production` environment, so no local npm login is necessary.

Start from a clean checkout where `HEAD` equals `origin/main`. Use a stable `X.Y.Z` version that is not published and is newer than the latest release.

```sh
bash scripts/release.sh VERSION
```

The script does these steps in order:

1. Sets the version in the manifests, lock files and documentation, then commits `Release vVERSION` locally.
2. Packages the crates and builds the release files in the container, below `target/release-files/VERSION`.
3. Pushes the commit to `main` and the tag `vVERSION` in one atomic push.
4. Publishes the crates to crates.io.
5. Creates the GitHub release and uploads all files.
6. Starts `publish-npm.yml`, waits for it and checks the npm version, integrity and `latest`.

## Try a release

```sh
bash scripts/release.sh --dry-run VERSION
```

A dry run checks the version, builds in a temporary worktree and publishes nothing.
Its files are below `target/release-files/VERSION-dry-run`. A later real run reuses the build results.

## When the script stops

Correct the problem and run the same command again with the same version.

Before the push, nothing is public. To abandon the release, undo the local commit with `git reset --keep origin/main`.

After the push, run the command from the tagged commit. If `HEAD` moved, first run
`git fetch origin tag vVERSION && git switch --detach vVERSION`.
The script keeps the built files and skips crates that are already published.

## Checks

One pull request job, `ci` in `.github/workflows/ci.yml`, runs:

```sh
cargo fmt --all --check
cargo test --locked --workspace
```

The merge and the release run no tests. Release only from a green `main`.

Nothing else is checked. There is no API or ABI comparison, no replay of earlier clients, no privacy scan
and no license review; packages only collect the notices of what they contain. There is no GPU, browser or other platform run.
Releases have no custom signature or attestation. `SHA256SUMS` detects changed bytes, not their origin.
For other checks that you need, see [development](development.md) and [performance](performance.md).
