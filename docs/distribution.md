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

All eight workspace packages use `0.1.3`, with exact local dependency versions.
Seven packages support registry publication. The UniFFI host remains source-only.

Run `bash scripts/prepare-registry.sh --package-only` to assemble the registry
archives offline. Omit `--package-only` to build an independent consumer from
the local registry with the native inputs above. Neither command uploads crates.
The script rejects mixed workspace versions and non-exact local dependencies.
The full rehearsal runs a replay session and checks published device, directory,
blob transfer, GPU and interop APIs, including each optional remote feature alone.
It does not verify registry ownership or publish permissions.

Run `python3 scripts/check-licenses.py` with Python 3.11+ and cached Cargo
sources. Review changes with `--inventory`. A matching inventory detects
drift, not license compatibility. See `resources/ghostty/NOTICE-dependencies.txt`
before redistributing binaries.

Before a registry release, review package names, licenses and native source notices.
Bump all eight workspace packages together and update every exact local dependency.
Use a minor version bump for incompatible changes before version `1.0`.

Run the feature-matrix and compatibility gate against the previous registry release:

```sh
bash scripts/check-release.sh 0.1.2
```

The remote package has no registry baseline before its initial `0.1.3` publication.
The gate excludes it from compatibility comparisons, but checks each feature.

The gate uses `cargo-hack` and `cargo-semver-checks`.
Then run `bash scripts/prepare-registry.sh --dry-run` to rehearse publication.
The dry run skips rebuilding archives already checked by the registry consumer.
Unlike packaging and consumer checks, publication preflight requires registry network access.
It does not upload packages or need registry credentials.

Publish `terminal-engine-vt-sys`, `terminal-engine-glyphon` and
`terminal-engine-render-interop` first. Then publish `terminal-engine-vt`,
`terminal-engine`, `terminal-engine-remote` and `terminal-engine-operations`, in that order.
No package is published by the source, registry, dry-run or consumer commands.
