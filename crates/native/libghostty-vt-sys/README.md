# libghostty-vt-sys local derivative

This package preserves Uzaaft's raw Ghostty VT bindings under MIT OR Apache-2.0.
Package `terminal-engine-vt-sys` 0.1.0 uses a separate registry identity from upstream.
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

The package includes Rust sources, build scripts, native adapters, attribution, and license notices.
The fetched Ghostty/Zig packages preserve their own source manifests and licenses.
Distributors must collect those exact sources and applicable notices for binaries, including z2d MPL-2.0 obligations.
This repository supplies no binary packaging tool. Distributors must collect sources and notices themselves.
Do not treat the Rust package's SPDX label as the license for every linked native component.
