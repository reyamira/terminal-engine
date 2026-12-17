# Source distribution and registry releases

Run these commands from the repository root. Source packaging requires Cargo, Bash, Python 3.11+, GNU tar and gzip.

Create a complete source workspace with `bash scripts/package-source.sh`.
The archive includes all local dependencies, licenses and the Cargo lockfile.
To include native source inputs, set `GHOSTTY_SOURCE_ARCHIVE` and
`GHOSTTY_ZIG_SYSTEM_DIR`, then add `--native-inputs`.
The archive preserves the Zig package sources and their license notices.
It does not include Rust dependency sources, Zig, system libraries or fonts.
Use `cargo vendor --locked` separately when Rust dependencies must be offline.

After extraction, use the included native inputs with:

```sh
export GHOSTTY_SOURCE_ARCHIVE="$PWD/native-inputs/ghostty.tar.gz"
export GHOSTTY_ZIG_SYSTEM_DIR="$PWD/native-inputs/deps"
bash scripts/check-external-consumer.sh --source "$PWD"
```

This command builds a separate locked consumer with CPU, GPU, automation and
Linux interop support. It does not use root patches or run GPU hardware.
Use `--features ""` for pure Rust or `--features pty` for dedicated PTYs.
Use `--features shared-io` to check shared PTY transport.
Cargo must already have the required Rust dependencies.

Run `bash scripts/check-external-consumer.sh --source "$PWD" --acceptance all`
from the extracted workspace for independent Gizmo-style, Terma-style and
remote client checks. Use `--acceptance remote` for only the direct QUIC and
PTY exercise. They test engine contracts, not the applications themselves.
The checks require `/bin/sh` and `stty`. By default they need no display.
Use `--acceptance gizmo --gpu required` to require GPU coverage.

All eight workspace packages target `0.3.0`, with exact local dependency versions.
Seven packages support registry publication. The UniFFI host is not a registry crate.

For a local Python wheel, install `build`, `setuptools>=77` and `wheel>=0.45`
in a virtual environment. Run `bash crates/bindings/package-python.sh --directory`.
The output under `target/bindings/wheels` includes the native library. Install the
wheel in a clean environment and run `python crates/bindings/python/contracts.py`.
The platform tag describes this build host. It does not certify portability.
Review native dependencies and their redistribution terms before sharing a binary.

Run `bash scripts/prepare-registry.sh --package-only` to assemble the registry
archives offline. Omit `--package-only` to build an independent consumer from
the local registry with the native inputs above. Neither command uploads crates.
The script rejects mixed workspace versions and non-exact local dependencies.
The rehearsal runs a real replay session from packaged crates. It checks device,
discovery, relay, tailnet, directory, blob transfer, history, GPU and interop APIs
together. The workspace feature matrix checks individual features separately.
It does not verify registry ownership or publish permissions.

Run `python3 scripts/check-licenses.py` with Python 3.11+ and cached Cargo
sources. Review changes with `--inventory`. A matching inventory detects
drift, not license compatibility. See `resources/ghostty/NOTICE-dependencies.txt`
before redistributing binaries.

## Verification and release

During development, run the tests for the changed behavior and its callers.
Push checks cover engine contracts, source packaging and relevant portable
GPU builds. Use the manual GPU workflow for Windows DX12 or physical Metal.
Build the Python wheel when the bindings change or when distributing it.

Before release, review package names, licenses and native source notices.
Install `tomlkit` for `prepare`. Use a minor bump for incompatible changes before version `1.0`.
For example, to prepare a release based on the published `0.2.1`:

```sh
python3 scripts/release.py prepare 0.3.0
```

Review the version changes, exact sibling pins, lockfiles and license inventory.
Commit the candidate before running the release checks:

```sh
python3 scripts/release.py check 0.2.1
```

The argument to `check` is the **previous** registry version. The command
checks formatting, licenses, API compatibility and individual features. It
then runs `bash scripts/prepare-registry.sh --dry-run` once. Rerun the same
command to resume after a failure. Neither `prepare` nor `check` uploads crates.
Use a Linux native-offscreen build host with the pinned native inputs above.

For just the compatibility and feature checks, run
`bash scripts/check-release.sh 0.2.1`. Append `--api-only` or `--features-only`
to select one stage. Do not set `DOCS_RS` in your shell.

Upgrade native dependencies together: Cargo permits only one `links = "ghostty-vt"` source.
Upgrade both ends of a remote connection together. Protocol 2 rejects older terminal
handshakes before attachment. New readers still accept version 1 checkpoint continuations.

The gate uses `cargo-hack`, `cargo-semver-checks` and `cargo-public-api`
with a nightly Rust toolchain. Compare against a published version, not a Git ref.
Review each package's additions, removals and signature changes under
`$CARGO_TARGET_DIR/api-diff/0.2.1/` (default `target/graphics/api-diff/0.2.1/`).
The reports show changes even when the version bump permits breaking changes
and the semver checker skips compatibility lints. They compare the combined
feature surface, not availability under individual Cargo features.
The API tools share an isolated Cargo dependency build without linking Ghostty.
Public diffs exclude private and hidden items. Semver checks need both.
The gate caches the two published views separately and regenerates the candidate.
Native checks still use real libraries.

For `0.2.0`, consumers that enabled `device` for external discovery, relay
hosting or tailnet authorization must also enable the corresponding
`discovery`, `relay-server` or `tailnet` feature. Configured relay connections
and private remembered routes do not require any of those features.

When moving from 0.2.1 to this checkout, import `TargetClient` and `LeaseState`
from `terminal_engine_remote::target` instead of `device::target`. Device
constructors still require `device`. `TargetClient::host()` returns `None`
for a local host. `delivery-store` enables the optional journal independently
of `history-store`. Select `device` to build `terminal-engine-supervisor`.
`device::lock` returns a `StateLock` guard instead of a file. Hold it for the
entire operation. Dropping it releases the lock immediately, even during a fork.
Use the same source revision for generated bindings and their native library.

Registry preflight requires network access but no publication credentials.
After reviewing the reports, push the checked commit to `origin/main`.
Only the explicit `publish` command uploads crates. It requires registry
credentials and the candidate and baseline versions, in that order:

```sh
python3 scripts/release.py publish 0.3.0 0.2.1
```

To check published archive checksums and source revision without uploading,
run `python3 scripts/release.py verify 0.3.0` from the released revision.
After an interrupted upload, rerun `publish` to check which archives reached
crates.io. If any are still missing, confirm their absence before adding
`--resume`. The driver rejects any conflicting archive or source revision.
