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
from the extracted workspace for the independent Gizmo-style and Terma-style
checks. They exercise engine contracts, not the applications themselves.
The checks require `/bin/sh` and `stty`. By default they need no display.
Use `--acceptance gizmo --gpu required` to require GPU coverage.

Run `bash scripts/prepare-registry.sh --package-only` to assemble the registry
archives offline. Omit `--package-only` to build an independent consumer from
the local registry with the native inputs above. Neither command uploads crates.
The full rehearsal runs a replay session and checks the GPU and interop
dependencies. It does not verify registry ownership or publish permissions.

Run `python3 scripts/check-licenses.py` with Python 3.11+ and cached Cargo
sources. Review changes with `--inventory`. A matching inventory detects
drift, not license compatibility. See `resources/ghostty/NOTICE-dependencies.txt`
before redistributing binaries.

Before a registry release, review package names, licenses and native source notices.
Bump the local packages together and update every exact local dependency.
Use a minor version bump for incompatible changes before version `1.0`.
Publish `terminal-engine-vt-sys`, `terminal-engine-glyphon` and
`terminal-engine-render-interop` first. Then publish `terminal-engine-vt`,
`terminal-engine` and `terminal-engine-operations`, in that order.
The UniFFI host remains a source-only workspace package.
Rehearse the selected packages with `cargo publish --dry-run` before uploading.
No package is published by the source or consumer commands.
