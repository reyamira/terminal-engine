# Reusable Ghostty VT and optional GPU rendering

The `terminal-engine-vt` package derives from Uzaaft's `libghostty-vt` 0.2.1 safe Rust bindings.
It retains the upstream API and MIT OR Apache-2.0 license.
See `UPSTREAM` for the exact Rust revision and local changes.
Ghostty native code is pinned to `58deb5fb92503433c9da25047f9e7932b0ef1a2c` (VT 1.1.0).
This derivative is not an official Ghostty release.

## Packages and dependencies

- `terminal-engine-vt` provides `Terminal`, `RenderState`, input encoders, effects, selection, search, snapshots, and Kitty APIs.
- `terminal-engine-vt-sys` owns FFI, native builds, and all optional renderer adapters.
- This repository's `terminal_engine` crate owns PTYs, session policy, and shell integration.
- Neither native package depends on a frontend or on another project checkout.

For a repository checkout, depend directly on the safe package:

```toml
[dependencies]
libghostty-vt = { package = "terminal-engine-vt", path = "/path/to/crates/native/libghostty-vt", version = "=2.0.2", default-features = false, features = ["kitty-graphics", "png"] }
```

For a registry build, use the matching published engine version instead of the checkout path:

```toml
[dependencies]
libghostty-vt = { package = "terminal-engine-vt", version = "=2.4.0", default-features = false, features = ["kitty-graphics", "png"] }
```

Add `offscreen` to enable GPU rendering. No consumer root `[patch]` is required.
Keep both sibling packages when copying these sources. The safe package selects the exact derivative sys version.
Cargo archives contain package-local source, licenses, and native adapters.
They do not contain downloaded Ghostty sources, the Zig compiler, system libraries, or fonts.
Cold builds need network access unless local source inputs and a Zig package cache supply all dependencies.
Registry dependencies use the exact matching derivative version. These packages are not offline binary distributions.
Do not substitute the upstream sys release; it does not implement the renderer ABI.

## VT-only use

`Terminal::new` creates terminal state without a shell, PTY, window, GPU, or application runtime.
Feed bytes with `vt_write`; register `on_pty_write` to receive terminal replies.
Use `RenderState` for cells and changes, or `fmt::Formatter` for text.
The existing safe APIs expose input encoding, callbacks, selection, search, overscan, stable row IDs, images, and snapshots.
Applications must select their own resource limits, filesystem-image policy, and clipboard permissions.
The engine's limits and shell/agent policies are not native library defaults.
Install a PNG decoder through `sys::PNG_DECODER` before terminal use when decoding PNG images.
The `png` feature provides `sys::RustPngDecoder`; it does not install the decoder automatically.

```sh
cargo run --release -p terminal-engine-vt --no-default-features --example vt
```

VT-only uses the upstream static native build and does not compile the GPU stack.
It needs Rust 1.96+, pinned Zig 0.17.1, and Ghostty's native build dependencies.
VT-only builds disable the Ghostty executable and do not need EGL, GBM, or renderer font libraries.
`ZIG` selects the compiler. The upstream VT build supports its existing target mapping, including Linux and macOS. This repository does not test or package macOS.
`GHOSTTY_SOURCE_DIR` selects an immutable pinned Git object from a local checkout.
Without a source override, the build downloads and verifies the pinned source archive.

`GHOSTTY_SOURCE_ARCHIVE` selects a local pre-downloaded copy of this exact source tarball:
`https://codeload.github.com/ghostty-org/ghostty/tar.gz/58deb5fb92503433c9da25047f9e7932b0ef1a2c`.
With `GHOSTTY_SOURCE_ARCHIVE`, every vendored path verifies SHA256 `586c5b87bff4e93322cb84e98f4144cd8c2832ced068234d7e032a53b3499cad`.
Cargo tracks changes to the archive and the environment variable.
Set only one of `GHOSTTY_SOURCE_ARCHIVE` and `GHOSTTY_SOURCE_DIR`.
Archive extraction needs `tar`; verification uses the portable Rust `sha2` crate.
`GHOSTTY_ZIG_SYSTEM_DIR` selects a pre-populated Zig package cache through `--system`.
The archive does not include Zig's dependency packages.
For VT-only builds, enable the `pkg-config` feature to look for a system VT library from 1.1.0 up to, but not including, 2.0.0.
If none matches, Cargo builds from source. `link-dynamic` selects shared instead of static linking.

The optional `osc-context` feature forwards OSC 3008 through `Terminal::on_unknown_sequence` when `Terminal::set_unknown_max_bytes` enables capture.
Ignore truncated reports. Standalone OSC parsing is unchanged.
This feature bypasses system library discovery and uses the same pinned source archive or immutable Git object as `offscreen`.

## Experimental EGL/OpenGL use

The supported renderer target is native **Linux x86_64 GNU**, with matching host and target.
It uses desktop OpenGL 4.3+ through EGL, not GLES, GLX, Vulkan, Qt, GTK, or a Ghostty application runtime.
Build tools include pinned Zig 0.17.1, `pkg-config`, and `tar`. Downloads also need `curl` unless local sources are supplied.
Install Fontconfig, FreeType, HarfBuzz, GBM, and EGL/OpenGL development files.
Runtime needs compatible glibc, EGL/GL loaders, GBM, an OpenGL driver, system font libraries, and fonts.
Hardware and software drivers can both satisfy the API. `graphics_info()` reports the actual identity.

```sh
cargo run --release -p terminal-engine-vt --features offscreen --example texture
```

This example creates a public `Terminal` and `RenderState`, then presents a leased texture into a shared surfaceless `GpuHost`.
It has no frontend dependency. Presentation performs no CPU readback; the example separately reads pixels for diagnostic proof.
For a real window, import an EGL host with `GpuRenderer::from_egl` and present with `GpuFrame::present_egl`, then swap the host surface.
The unsafe import contract requires live, exclusively used handles and a correct share group on the owner thread.
`from_egl_in_group` lets a host explicitly declare contexts in one share group.
A texture is `GL_TEXTURE_2D`, `GL_SRGB8_ALPHA8`, bottom-left, and premultiplied.
Use it only during its exclusive `GpuFrame` lease and in its declared EGL share group.
Producer and consumer GL fences protect reuse; direct custom GL consumers must not outlive or bypass that contract.
The public presentation methods establish the consumer completion fence.

`GpuDmabufPool::new(renderer, render_node, slots, byte_budget)` creates bounded reusable Linux export storage.
The pool accepts 1 through 16 slots and requires the exact DRM render node of the producer EGL device.
`GpuFrame::export_pooled_dmabuf(&mut pool)` returns a pending frame, or `None` when retained slots cause backpressure.
Poll `GpuPendingDmabuf::try_complete` on demand wakes; it uses a native sync-file fence with a zero timeout.
Normal export, readiness, lease destruction, and pool cleanup issue no explicit CPU GPU wait or CPU pixel readback.
Missing `EGL_ANDROID_native_fence_sync` support produces an explicit error, not a blocking fallback.
After warmup, same-size frames reuse GBM storage, EGL images, textures, and framebuffers.
The ready `GpuDmabufLease` describes single-plane linear ARGB8888 storage.
Rows start at the top; memory bytes are premultiplied BGRA with sRGB-encoded color values.
Keep the lease through consumer completion, or safe discard before consumption. A descriptor clone alone does not protect reuse.
Retained old-size leases count toward the pool byte budget. Counters measure GBM stride times height, not driver or importer caches.
An individually oversized frame returns a capacity error without poisoning the pool.
Transient budget pressure returns `None`; idle completed old-size storage can be reclaimed before a retry.
Pools reject another renderer identity, including a replacement context after recover or detach.
If a pool is full, keep one latest-revision retry flag instead of queuing terminal revisions.
After processing new output, retry with `GpuRenderer::lease_latest` even when normal rendering reports no changed frame.
Source texture reuse waits server-side for the export context's copy fence, not merely the original render fence.
Pool cleanup runs on its own retained EGL context. Pending fence FDs and frame storage remain valid after pool and renderer closure.
The external EGL host lifetime contract includes the pool until its explicit closure.

`GpuFrame::export_dmabuf(render_node)` instead returns a pollable `GpuPendingSnapshot` with deliberately one-shot storage.
After readiness, `GpuDmabuf` owns an independently immutable FD, with no pool reuse rule.
The FD preserves its contents through lease release, resize, and producer teardown.
Both paths preserve encoded bytes as Ghostty's upstream export does and flip rows for top-left consumers.
GBM supplies the exact linear ARGB8888 layout that upstream texture export does not guarantee.
The engine's `gpu` example demonstrates public `Session` rendering and consumer readback without a window or frontend.

```sh
EGL_PLATFORM=surfaceless cargo run -p terminal-engine --features native-offscreen --example gpu
```

The engine example uses process-free `Session::replay` and `Session::feed`, then presents a leased texture into a shared EGL context.
It checks a real RGBA8 consumer readback. No display server, PTY, or window is required.
For Mesa software rendering, also set `LIBGL_ALWAYS_SOFTWARE=1`.
The native renderer requirements above still apply.

### Live frontend controls

`GpuRenderer::set_font(&GpuFontOptions)` changes family, point size, and x/y DPI through Ghostty's native font grid.
It returns measured `GpuMetrics` in physical pixels without replacing the EGL context or existing shared hosts.
Point sizes must be finite and within 1–96; DPI must be within 24–768.
Use those metrics when resizing the terminal and PTY. The adapter does not own either resize policy.
Fontconfig can substitute a family; family discovery is not a guarantee that an exact installed face exists.
Native Fontconfig matching prefers monospace spacing; generic names such as `serif` can therefore select the same monospace face.

`set_appearance(&GpuAppearance)` controls native background/cell opacity, cursor opacity, minimum contrast, selection colors, and search colors.
`GpuColor` accepts sRGB triples or native cell foreground/background references; `None` restores native defaults.
Terminal default colors, OSC overrides, palette, and cursor shape remain terminal-owned.
Use the existing terminal cursor-default APIs rather than a competing renderer theme.
`set_search(&terminal, Some(&search))` copies existing native search results into the renderer.
Feed the search after terminal or viewport changes; pass `None` to clear the highlights.
The renderer does not run a separate search engine.

`set_preedit(&str)` draws native, single-line UTF-8 composition without writing to the terminal or PTY.
Pass an empty string on cancellation or commit. Committed text still uses the terminal's normal input path.
Ghostty ignores zero-width preedit codepoints and clips/shifts long text according to its native cell-width rules.
This API does not claim grapheme composition, marked-text attributes, selection, or an internal preedit caret.
`ime_rect(&mut terminal, &mut state)` returns the native cursor cell, or the final visible composition cell.
The rectangle uses top-left, physical texture pixels and is absent when hidden or outside the viewport.
The frontend must convert it to logical/screen coordinates and implement OS IME integration.
There is no window, clipboard provider, or OS IME runtime in these packages.

All setters require exclusive renderer access, so safe live texture leases exclude reconfiguration.
Invalid settings fail before mutation. Accepted font, appearance, composition, and copied search results survive explicit recovery.
Changes invalidate renderer-local caches without clearing agent dirty rows or changing the shared device identity.
Hidden state and the native 250 ms synchronized-output deadline still gate presentation.


The renderer and VT exports compile in **one Zig module and one private shared library**.
The optional build verifies the pinned archive hash before applying adapters.
With `GHOSTTY_SOURCE_DIR`, it archives the immutable pinned Git commit, not modified checkout files.
It ignores system VT discovery and rejects `link-dynamic` because a separate native VT would break compatibility.
Cargo locates the shared library for `cargo run`; deployed applications must stage that exact library and provide scoped loader lookup.
The executable alone is not portable. The published C SDK and browser host archives do not include the EGL renderer.
Native dependencies include glslang, SPIRV-Cross, Dear ImGui, Oniguruma, libxev, z2d, Unicode data, and system font libraries.
Their pinned manifests and licenses remain in the downloaded source/cache; the sys package also includes relevant notices.
Binary distributors must preserve all applicable licenses and source obligations, including MPL-2.0 for z2d.

## Scheduling and ownership

Keep GPU operations on the owner thread. Renderers retain isolated caches and targets while sharing reference-counted EGL device ownership.
Each renderer binds to one terminal identity; use `detach` before attaching another terminal.
Canonical native render state coordinates agent-first and GPU-first reads without clearing another consumer's pending row changes.
Pass the same live `Terminal` and `RenderState` to `render`; do not replay an application frame DTO.
Overscan changes can invalidate the full native capture. GPU rendering selects its viewport without discarding overscan data.

The caller owns I/O and Kitty animation time. Feed VT bytes before rendering.
Call `terminal.kitty_graphics()?.tick_animation(now_ms)` on one monotonic millisecond clock.
Schedule the returned absolute deadline on that same clock; rendering never advances a second animation clock.
Keep ticking while hidden if terminal animations must advance.
Pass an activity revision to `render` that changes for I/O and user actions, but not animation ticks.
Pass the current cursor blink policy as `blinking`.
Combine the Kitty deadline with `GpuRenderer::next_deadline()` and I/O wakes.
`None` from `render` means no new texture, not EOF or terminal inactivity.
`set_visible(false)` stops GPU work and cursor deadlines, not terminal processing.

Mode 2026 holds presentation for at most 250 ms from the native start epoch on `CLOCK_MONOTONIC`.
Later output, hidden intervals, and recovery do not restart that hold.
Raw input, terminal state, and agent reads continue; expired holds flush even if the producer leaves the mode active.

Device state records shared group/generation loss. Notify observed loss through renderer or host APIs.
Old leases and hosts reject stale generation use. Owned groups can recover without replacing terminal state.
Borrowed lost groups require `recover_from_egl` with a live replacement context; recreate or recover associated hosts.
Use explicit `close` to observe cleanup failures. Failed cleanup retains ownership instead of pretending to release resources.
Controlled loss notification is not a physical GPU reset or native-crash isolation guarantee.
