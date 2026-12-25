# libghostty-vt-sys local derivative

This package preserves Uzaaft's raw Ghostty VT bindings under MIT OR Apache-2.0.
Package `terminal-engine-vt-sys` 2.0.2 uses a separate registry identity from upstream.
See `UPSTREAM` and `LICENSE` for attribution.
Use the matching `terminal-engine-vt` package for the safe public API.

The default build retains upstream static VT linking without GPU dependencies.
The optional `offscreen` feature builds the pinned VT and renderer in one Zig module.
All adapter sources and source acquisition code live under this package's `native/` directory.
The renderer supports matching Linux x86_64 GNU host/target, pinned Zig 0.17.1, EGL and desktop OpenGL 4.3+.
It needs system Fontconfig, FreeType, HarfBuzz, GBM, EGL/GL development files and their runtime libraries.
Cold builds fetch pinned upstream sources and native dependencies unless local inputs supply them.
This source package is not an offline binary bundle.

The safe package's README describes scheduling, leases, external EGL lifetimes, shared device loss, and deployment.
The `native/` adapter symbols are private implementation details, not a stable standalone C renderer ABI.
Live font replacement uses the native font grid and preserves the renderer EGL context.
Appearance, search highlights, and plain UTF-8 preedit use native renderer machinery, not terminal text injection.
The safe API validates settings and exposes physical cell metrics and composition geometry.
OS DPI discovery, IME integration, screen-coordinate conversion, and clipboard providers remain frontend responsibilities.
Immutable DMA-BUF export uses system GBM for single-plane linear ARGB8888 storage.
It checks the producer DRM node, GPU-blits and flips the source, and finishes GPU writes before transferring an owned FD.
The kernel FD retains the allocation after the temporary GBM device and buffer objects close.
No CPU mapping or pixel readback occurs in that export.
GBM and graphics drivers remain system dependencies; preserve their applicable notices if redistributing them.
Do not combine these bindings with an unrelated system VT library when `offscreen` is enabled.
Native source: Ghostty `58deb5fb92503433c9da25047f9e7932b0ef1a2c` (VT 1.1.0).
The source archive SHA256 is `586c5b87bff4e93322cb84e98f4144cd8c2832ced068234d7e032a53b3499cad`.
The optional `osc-context` feature routes OSC 3008 to the bounded unknown-sequence callback on terminals with capture enabled.
The standalone OSC parser retains upstream behavior. Both `offscreen` and `osc-context` use private copies of the same pinned sources.
`GHOSTTY_SOURCE_DIR` supplies the immutable pinned Git object for all source builds.
Every source build uses a private copy of the verified pinned sources.

`GHOSTTY_SOURCE_ARCHIVE` selects a local copy of the pinned GitHub source tarball for any vendored build.
Its SHA256 must match the value above. A different archive format, including a fresh `git archive`, will not match.
Set only one of `GHOSTTY_SOURCE_DIR` and `GHOSTTY_SOURCE_ARCHIVE`.
Cargo tracks the archive path and environment variable for rebuilds.
The Rust `sha2` crate verifies the archive on Linux and macOS; no `sha256sum` command is required.
`ZIG` selects Zig. Every source build checks for exactly Zig 0.17.1.
`GHOSTTY_ZIG_SYSTEM_DIR` selects a pre-populated Zig package cache with `--system`.
The verified Ghostty `build.zig.zon` and nested manifests pin native packages by content hash.
Providing the source archive alone does not supply Zig's native dependencies.
VT-only builds disable the Ghostty executable and do not require renderer libraries.

## Reuse native build inputs

Set `ZIG_GLOBAL_CACHE_DIR` to share Zig's package downloads and compiler cache across Cargo profiles, feature sets, and workspaces.
Both VT-only and offscreen builds respect this standard Zig variable.
For example, run this from the workspace root before building:

```sh
export ZIG_GLOBAL_CACHE_DIR="$PWD/target/zig-global-cache"
```

Relative paths resolve from the Cargo package directory, not the private staged source directory.
An empty value is an error.
Without this variable, each build keeps its global cache under Cargo's `OUT_DIR`, as before.
Local build caches, staged sources, and installed libraries remain private to each Cargo build.
Zig decides which cached artifacts it can reuse; different source paths or build options can still require compilation.
Use a writable cache that you trust. Do not use an untrusted shared cache.
Changing the variable makes Cargo rerun the native build.

`GHOSTTY_ZIG_SYSTEM_DIR` supplies pinned package sources; it is not the compiler cache.
For builds without network access, provide it together with `GHOSTTY_SOURCE_ARCHIVE` or `GHOSTTY_SOURCE_DIR`.
Cargo's `--offline` flag alone does not prevent Zig or the source downloader from using the network.
Source archive checksum checks, Git object checks, and the exact Zig version check still apply when caches are shared.

## Prebuilt and Cargo options

For unmodified VT-only builds, the optional `pkg-config` feature can use a compatible installed library instead of running Zig.
It probes `libghostty-vt-static` by default, or `libghostty-vt` with `link-dynamic`, for versions `>=1.1.0, <2.0.0`.
Source overrides, `osc-context`, and `offscreen` keep their private source builds.
An installed library must match these bindings; a matching package version alone does not verify its provenance.

Existing crates do not replace this package's private renderer and OSC adaptations:

- [libghostty-vt-sys 0.2.2](https://docs.rs/crate/libghostty-vt-sys/0.2.2) uses source builds and optional system linking.
- [ghostty-vt-sys 0.9.0+ghostty-vt.1.0.1](https://docs.rs/crate/ghostty-vt-sys/0.9.0+ghostty-vt.1.0.1) verifies release prebuilts on selected targets.
  It targets VT 1.0.1, not this package's pinned VT 1.1.0 sources and adapters.

This package does not download native binaries.
The pinned source build remains the default.

### Opt in to the signed Linux CI archive

The public CI archive can replace Zig for native x86_64 Linux GNU builds on systems compatible with Ubuntu 24.04.
It contains a baseline-CPU, ReleaseFast static VT library with `kitty-graphics` and `osc-context`.
It does not contain the offscreen renderer.
Enable both features and disable `offscreen`, `pkg-config`, `link-dynamic`, and `bindgen-tool`.
For example, a direct raw-binding dependency can use published version `2.0.1`:

```toml
terminal-engine-vt-sys = { version = "=2.0.1", features = ["kitty-graphics", "osc-context"] }
```

Use the repository's prebuilt download script to authenticate `ghostty-vt.tar.gz` with GitHub attestations before extraction.
The transport must verify the repository, CI signer workflow, `refs/heads/main`, and GitHub-hosted runner identity.
It supplies the extracted `ci-vt` directory and the SHA256 of `ci-vt/manifest.json` from the authenticated archive.
Keep that trusted digest outside the installation.
Never derive it from an unverified download or from a modified installation.
Set these values before building your Rust application:

```sh
export TE_CI_VT=/absolute/path/to/ci-vt
export TE_CI_VT_MANIFEST_SHA256='<manifest SHA256 supplied by the verified download>'
export LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast
cargo build --release
```

The directory must use a canonical absolute path without symlinks.
The consumer needs Python 3.11 or later, but does not need Zig.
The build script makes no network requests on this path.
Before linking, it checks the trusted manifest digest, exact native input identity, complete file inventory, and every installed file's SHA256.
The identity covers this package's build script, original Cargo manifest, and all `native/` inputs.
Published Cargo packages use `Cargo.toml.orig` to preserve the checkout identity after Cargo normalizes `Cargo.toml`.
Cargo tracks the installation tree and trust variables, so ordinary file changes trigger verification again.
Changing a library and its manifest together still fails against the trusted digest.
Do not modify installation files during a build or reset their timestamps to bypass Cargo's change detection.
An incompatible target, feature set, source override, CPU override, optimization mode, or identity fails without a source-build fallback.
Unset both `TE_CI_VT` variables to return to the normal source build.
[Cargo artifact dependencies](https://doc.rust-lang.org/cargo/reference/unstable.html#artifact-dependencies) remain unstable and do not supply these native artifacts.

## Distribution

The package includes Rust sources, build scripts, native adapters, attribution, and license notices.
The fetched Ghostty/Zig packages preserve their own source manifests and licenses.
Distributors must collect those exact sources and applicable notices for binaries, including z2d MPL-2.0 obligations.
The VT archive does not package consumer applications or replace their source and notice obligations.
Do not treat the Rust package's SPDX label as the license for every linked native component.
