# Native Ghostty and portable rendering parity

## Scope and status

This audit compares the engine's native EGL bridge with its portable WGPU renderer. It also identifies upstream Ghostty features that neither engine API exposes.

The pinned Ghostty revision is `58deb5fb92503433c9da25047f9e7932b0ef1a2c`. The engine build verifies its source archive checksum. [N1]

**Implemented** means that the inspected source contains the complete stated path. It does not mean that this audit ran it.

**Partial** means that the path exists but differs in behavior, controls, coverage, or cost.

**Missing** means that the inspected renderer path has no implementation or public control for the stated behavior.

**Unverified** means that source inspection cannot establish the result. This status is separate from implementation status.

This audit made no production changes and ran no builds, tests, GUI checks, or benchmarks. Test and harness references describe available checks, not passing results.

## Decision summary

Portable WGPU supports retained terminal textures, application-owned devices, direct GPU composition, shaped text, selections, decorations, and Kitty image layers. [P1–P6]

It is not a drop-in native-renderer replacement. Composition, search highlights, cursor timing, synchronized output, appearance controls, and some display semantics still differ. [P2, P3, N2–N4]

New batch, damage, and managed-visibility APIs improve composition and resource control. They do not implement missing terminal display behavior. [P7–P9]

Use portable rendering now for an explicitly limited, opaque presentation profile. Do not claim full native parity or general platform validation.

| Priority | Finding | Required migration result |
| --- | --- | --- |
| P0 | Portable rendering ignores `Frame.preedit`; native session rendering forwards it. | Render composition without terminal writes; provide the correct candidate-window anchor. |
| P0 | Portable frames contain selection bits, but no search-highlight classes. | Preserve ordinary and selected search matches, selection precedence, and observer isolation. |
| P0 | Portable rendering has no native cursor-blink or mode-2026 hold/reset controller. | Preserve output holds and deadlines without stopping terminal input, capture, or hidden-session service. |
| P1 | Opacity, minimum contrast, and cell-relative style colors have no portable controls. | Implement required native appearance, or reject that profile explicitly. |
| P1 | Native faint uses foreground alpha; captured portable colors halve RGB. | Match colored-background behavior and decoration opacity. |
| P1 | Font engines, decoration layering, cursor defaults, and password cursors differ. | Review matched-font fixtures and approve each difference. |
| P1 | Portable image layers are CPU-composited and uploaded when changed. | Measure image-heavy cost separately from text-only GPU rendering. |
| P1 | Device-loss reporting requires callback installation or forwarding. | Reject stale resources and restore unchanged content on a fresh device. |
| P1 | WGPU backend availability does not prove engine portability. | Run the real hardware smoke on every supported OS/backend/toolchain. |
| P2 | Upstream custom shaders and background-image controls are not engine APIs. | Define an explicit effects contract before promising upstream application parity. |

## Public API and embedding

| Capability | Native engine | Portable engine | Status and evidence |
| --- | --- | --- | --- |
| Device ownership | Owned surfaceless EGL, or unsafe borrowed EGL/share group | Caller supplies WGPU device and queue; no adapter/device creation | Implemented; distinct embedding contracts. [N2, N5, P1, P4] |
| Source types | Native terminal/render state; `Session` and `View` adapters | `Source::{Session, View, Frame}` | Implemented; detached `Frame` cannot supply image pixels. [N2, N4, P5] |
| Native output | Exclusive `GpuFrame` lease; GL texture identity | Retained WGPU texture through `native_texture()` | Implemented; not interchangeable handles. [N5, P1] |
| Policy API | `render_texture()` returns `Option<Texture>` | `render_portable_texture()` returns the retained texture | Partial API equivalence; native unchanged/held output can return `None`. [P10] |
| External output | Explicit EGL host and default framebuffer presentation | `set_target()` and `use_internal_target()` | Implemented; portable output requires exact-size RGBA8 Unorm and required usages. [N5, P1] |
| Presentation | EGL blit; host owns window swap | `encode_present()` supports RGBA/BGRA Unorm and sRGB | Implemented; portable targets must match dimensions. Neither path owns a window. [N5, P1, P8] |
| Command ownership | Native producer/consumer fences and exclusive lease | `encode()` uses the caller's encoder; `render()` submits | Implemented; plain portable encodes require submission before the next shared-pool update. [N5, P1] |
| Multi-view submission | Independent native renderer/context state | `GpuBatch::{encode, render, render_damage, submit}` | Implemented in source; one shared pool, pinned atlas, one submission. [P7] |
| Abandoned commands | Release/poison/recover contracts | Manual `invalidate()` for plain encodes; batch drop invalidates all touched renderers | Implemented; submission order remains a host contract. [N2, N5, P1, P7] |
| Persistent-target damage | Native dirty-row rebuilding; frame/host presentation remains separate | `PresentationTarget`, `encode_present_damage()`, receipt commit | Implemented in source; retain one baseline per persistent texture. Do not assume swapchain preservation. [N3, P8] |
| Hidden views | Native `set_visible(false)` stops draws/blink, but still observes hold expiry | `ManagedRenderer` skips inactive source capture, uploads, encoding, and submission | Partial equivalence; manager visibility does not implement cursor focus or synchronized-output deadlines. [N2, P9] |
| View lifetime | Explicit native attach/detach; independent caches | Independent scenes; manager registration is lazy | Implemented; observer sessions remain caller-owned and must continue receiving output. [N2, N4, P2, P9] |
| CPU pixels | Optional borrowed native readback | Explicit `Readback::{read, read_into}` | Implemented; readback blocks for GPU copy completion. Rendering alone does not read pixels. [N5, P11] |
| Unified pixels/PNG | Native origin/alpha normalization | Portable RGBA through policy capture | Implemented; `RgbaImage` promises top-left straight RGBA8 sRGB. [P10, P12] |
| Cross-device/process output | Bounded native DMA-BUF snapshots/leases | Separate Linux Vulkan export pool, not ordinary texture export | Implemented, backend-specific; negotiate format and explicit fences. A WGPU texture clone is same-device only. [N6, X1] |
| Texture lifetime | Lease excludes render/resize/close/reuse | WGPU handles can be cloned; submission ordering controls reuse | Partial equivalence; a cloned retained output is not an immutable frame snapshot. [N5, P1, X1] |
| Native platform | Linux x86-64 GNU, EGL desktop OpenGL 4.3 | WGPU abstraction; caller selects backend | Native restriction implemented; portable OS/backend success unverified. [N1, N5, V2] |
| Native toolchain | Private pinned Ghostty renderer build | Portable renderer still uses the native Ghostty VT through `render-core`/`session` | Implemented dependency distinction; `render-gpu` does not mean a pure-Rust terminal or automatic WebAssembly support. [P13] |
| GUI services | No complete application/window frontend | No complete application/window frontend | Missing from both renderer APIs; host owns surface loss, scaling, clipping, focus, clipboard, accessibility registration, and OS IME. [N2, N5, P1, P14] |

## Display behavior and input

| Feature | Portable status | Native comparison and source evidence |
| --- | --- | --- |
| VT parsing, palette, alternate screen, scrollback | Implemented, shared | Both use the same Ghostty terminal state, not separate emulators. [N3, N4, P5, P13] |
| RGB/palette colors and inverse | Implemented | Capture resolves cell colors before portable drawing. Do not apply inverse again. [P3] |
| Faint text | Partial | Capture halves RGB. Native uses `faint_opacity` alpha over the actual background, including foreground decorations. [P3, U1] |
| Invisible text and decorations | Implemented | Portable skips text and decorations. Native also skips foreground elements. [P2, U1] |
| Bold, italic, fallback | Implemented mechanism; visual parity unverified | Cosmic/Swash versus native font discovery/rasterization. Native also synthesizes missing styles. [P2, P4, N3] |
| Ligatures, combining marks, Arabic joining | Implemented mechanism; full corpus unverified | Portable advanced shaping preserves terminal cell anchors and forces physical LTR order. This is not paragraph bidi layout. [P4, V1] |
| Wide cells and wide-tail cursor | Implemented mechanism; edge parity unverified | Portable uses captured widths and cursor wide-tail metadata. Check selection boundaries and clipped right-edge glyphs. [P2, P3] |
| Emoji and color glyphs | Implemented color-raster path; coverage unverified | Portable accepts Swash color rasters. Font fallback and raster differences remain. [P4] |
| Subpixel raster input | Missing | Portable explicitly returns `Unsupported` for `SwashContent::SubpixelMask`. Native equivalence was not established. [P4] |
| Blocks, box drawing, braille and terminal sprites | Implemented supported sprite set | Portable uses the maintained `qwertty-term-sprite` geometry, not a font for supported single scalars. Combining text stays with shaping. [P6] |
| Single/double/curly/dotted/dashed underline | Implemented; geometry and layering partial | Portable uses sprite metrics and draws decorations after text. Native puts underline geometry before text to protect descenders. [P2, P6, U1] |
| Underline color, strike, overline | Implemented; faint behavior partial | Portable resolves explicit underline colors and font metrics. Native applies foreground alpha to decorations. [P2, P3, U1] |
| Selection range and text extraction | Implemented, shared | Native gestures and terminal selections remain independent of renderer choice. [P14] |
| Selection paint | Partial | Portable uses fixed RGB foreground/background. Native supports defaults and per-cell foreground/background references. [P2, N2, U1] |
| Search and selected-match paint | Missing | Native forwards copied search matches and selected match. Portable `FrameCell` has no equivalent highlight class. [N2–N4, P3] |
| Cursor block/bar/underline/hollow | Implemented shapes; exact styling partial | Portable uses fixed geometric thickness and a fallback cursor color. Native uses font sprites and native color rules. [P2, U2] |
| Cursor blink and activity reset | Missing | Portable captures `Cursor.blink` but has no phase/deadline controller. Native has caller-driven 600 ms phases and activity reset. [P2, P3, N2] |
| Unfocused cursor | Missing renderer control | Native upstream supports hollow unfocused cursors, but this EGL bridge exposes no focus setter. Manager focus only changes scheduling. [N2, P9, U2] |
| Password-input lock cursor | Missing | Portable preserves `password_input` metadata but does not consume it. Native upstream selects the lock sprite. [P2, P3, U2] |
| SGR text blink | Unverified | The frame preserves a cell blink flag, but the portable scene has no blink phase. Do not infer native support from the flag. [P2, P3] |
| Synchronized output, mode 2026 | Missing presentation behavior | Portable ignores `Frame.synchronized_output`. Native holds presentation, observes the native epoch, and resets the mode after one second. [P2, P3, N2] |
| Plain composition/preedit | Missing paint and anchor | Session stores preedit without PTY writes. Native forwards it and exposes `gpu_ime_rect()`. Portable scene does not consume it. [P2, P3, N2, N4] |
| Rich composition caret/selection | Missing in both renderer APIs | Native preedit ignores zero-width codepoints and has no internal caret or selection. OS candidate UI remains host-owned. [N2] |
| Composition commit/cancel | Implemented, shared | Keyboard commit, `commit_text`, send, paste, Escape, and focus loss use session input rules. Rendering must not duplicate these writes. [P14] |
| Physical keys and keyboard protocols | Implemented, shared | Native encoder receives actions, modifiers, consumed modifiers, unshifted codepoint, UTF-8, and composing state. [P14] |
| Mouse, focus reports, bracketed paste | Implemented, shared | Session encoders derive active terminal protocols. Host maps physical coordinates and chooses pointer reports versus selection. [P14] |
| Native motion-tracking query | Partial public feature gating | `mouse_motion_tracking()` currently requires `gpu-experiment`, although portable hosts also need pointer policy. [P14] |
| Selection gestures and autoscroll | Implemented, shared | Native click/drag/release supports configurable word/line behavior and Alt rectangles. Host schedules autoscroll ticks. [P14] |
| Hyperlink lookup and pointer shape | Metadata available; hover paint missing | Engine exposes hyperlink lookup and frame mouse shape. Neither bridge exposes upstream renderer link-hover state. [P3, P14, U1] |
| Independent views | Implemented | Source binding changes invalidate portable scenes. Native view rendering clears composition and copies observer-local search. [P2, N4] |
| Resize, DPI and baseline | Partial API equivalence | Native measures points/DPI and offers transactional session font/resize helpers. Portable takes pixel size, baseline, and cell geometry at construction. [N2, N4, P1, P4] |
| Render-induced PTY resize | Correctly absent | Portable source geometry does not resize the session. Native session rendering rejects mismatched cell metrics; explicit helpers perform resizing. [N4, P1] |
| Accessibility and clipboard | Host integration, not renderer parity | Accessibility snapshots and selection extraction do not depend on a rendering backend. Host owns OS adapters and clipboard policy. [P14] |

### Images and composition

| Feature | Status | Evidence and limit |
| --- | --- | --- |
| Kitty protocol state, image storage, animation | Implemented, shared | Both consume native resources. Source/session/view clocks advance animation; native renderer adaptation disables its independent animation tick. [N3, N4, P5] |
| Below-background, below-text, above-text placements | Implemented | Portable orders by `(z, image_id)` and composes the three declared layers. Other layers return `Unsupported`. [P5] |
| Cropping, offsets, clipping, scaling | Implemented mechanism; exhaustive sampling parity unverified | Portable clips viewport coordinates and samples RGB/RGBA resources. [P5] |
| Image alpha and sRGB | Implemented mechanism; complete parity unverified | Portable CPU layers use linear-premultiplied blending; above-text GPU blending uses an sRGB view. [P5, P1] |
| Image upload and retained invalidation | Partial performance parity | Portable CPU-composites viewport layers, then uploads changed layers. Layer changes dirty the complete scene. Native uses its own image renderer. [P1, P2, P5, U1] |
| External target image composition | Implemented | Portable uses a reusable sRGB intermediate when the external texture has no compatible view. [P1] |
| Captured-frame image rendering | Missing by design | `Source::Frame` has no native image storage and rejects placements. Use a session/view or supply a separate host image contract. [P2, P5] |
| File/shared-memory image access | Shared security policy | Switching renderers must not enable native external image access. Views do not acquire new file/shared-memory images. [P14] |

## Shader and configuration inventory

Upstream renderer support does not imply engine API support. The native bridge constructs default Ghostty configuration and exposes only its font and appearance subset. [N2, N3]

| Effect or control | Native engine API | Portable API | Classification |
| --- | --- | --- | --- |
| Background alpha and explicit-cell alpha policy | `GpuAppearance` | None; opaque scene clear/backgrounds | Missing portable parity. [N2, P1, P2] |
| Cursor alpha | `GpuAppearance` | None | Missing portable parity. [N2, P2] |
| Minimum text contrast | `GpuAppearance`, native text shader | None | Missing portable parity. [N2, U3, P2] |
| Selection and search cell-relative colors | `GpuColor` | Fixed selection RGB only; no search colors | Partial/missing portable parity. [N2, P4] |
| Transfer-correct RGBA/BGRA/sRGB presentation | Native texture color/origin contract | Built-in WGSL presentation conversion | Implemented paths; profile-specific validation required. [N5, P8] |
| User shader chains and Shadertoy uniforms | Not exposed | Not exposed | Upstream-only capability, missing from both engine APIs. [U1] |
| Shader animation and focus policy | Not exposed | Not exposed | Missing from both; do not add continuous wakes for nonexistent effects. [U1] |
| Background image path, position, fit, repeat, opacity | Not exposed | Not exposed | Missing from both; Kitty images are not this feature. [U1] |
| Alpha-blending mode and linear correction selection | Not exposed | Fixed pipeline choices | Missing configuration parity with upstream. [U1, P4] |
| Window colorspace, HDR/wide gamut, blur | Not exposed as engine window controls | Not exposed | Missing or host-owned; neither path proves HDR/blur support. [U1, N5, P1] |
| Font feature strings and shaping-break policy | Not exposed | Not exposed | Missing upstream configuration parity; default ligatures are not configurable feature parity. [U1, P4] |
| Font thickening, style enable/disable, bold color, faint opacity | Not exposed | Not exposed | Missing upstream controls; backend defaults differ. [U1, P3, P4] |
| Cursor-text color and native padding-color policy | Not exposed | Not exposed; portable has uniform pixel padding | Missing upstream controls. [U1, P4] |
| Vsync, refresh policy and scanout | Host-owned | Host-owned | Not established by texture render or readback timings. [N5, P1] |

## Recovery, retention, and performance

| Area | Implemented path | Remaining criterion |
| --- | --- | --- |
| Native failure isolation | Poisoned renderer, shared device generations, stale-frame rejection, explicit recovery and borrowed-context replacement. [N2, N5] | Exercise real context loss and consumer teardown, not only injected notifications. |
| Portable device loss | Shared first-loss notifier; callback forwarding or opt-in installation. Fresh resources create a new renderer. [P4, P10] | Preserve the host callback; notify every pool on the failed device. Verify old resources stay rejected. |
| Automatic fallback | `Auto` falls back to CPU for GPU initialization/loss on pixel requests. Texture requests still fail. [P10] | Match CPU geometry/fonts explicitly. Do not treat a CPU screenshot as a replacement texture. |
| Recovery content | Native restores font, appearance, preedit and copied search. Portable policy `rebind_gpu()` rebuilds retained state. [N2, P10] | Confirm unchanged content after replacement, plus observer selection and host target replacement. |
| Dirty work | Native tracks capture generations. Portable rebuilds dirty rows and preserves unchanged texture pixels. [N3, P2] | Check retained output against a fresh render after scroll, resize, rebind, images, and abandoned encodes. |
| Shared text resources | Portable pools share compatible fonts, shapes, rasters, and glyph atlas. Recent shapes and raster epochs support trimming. [P4] | Bound total resource use, including inactive targets and font groups; cache limits are not a process-memory cap. |
| Allocation accounting and trimming | `GpuMemoryUsage` reports texture/buffer payloads, cache estimates, and external targets separately. Renderer/pool `trim_caches()` preserves output and invalidates future scene state. [P15] | Sum shared usage once and local usage per renderer. `total_bytes()` excludes external textures, font databases, pipelines, bind groups, and driver/allocator overhead. |
| Multi-view GPU work | `GpuBatch` retains atlas pins until one submission; a failed batch cannot submit. [P7] | Verify many distinct glyph sets, mixed formats, aborted batches, and resource-pool rejection. |
| Presentation damage | Row-based damage and committed persistent-target baselines avoid unchanged presentation pixels. [P8] | Verify accumulated changes, discarded receipts, target replacement, and correct full fallback. |
| Inactive retention | Manager lazily allocates renderers and evicts least-recently-used inactive entries under accounted pressure. Visible views stay resident. [P9] | Treat excess pressure as reported state, not a hard VRAM cap. Confirm full repaint on restore. |
| GPU-only claim | Render/present APIs do not read GPU pixels. Portable image composition and font rasterization still execute on the CPU. [P1, P4, P5] | Report CPU work, uploads, submission time, and GPU completion separately. |
| Allocation hints | Recommended WGPU descriptor selects `MemoryHints::MemoryUsage`. [P4] | It cannot change an existing device allocator or guarantee lower residency on every backend. |
| Transport pressure | Native and Vulkan export pools return no slot rather than queueing unlimited frames. [N6, X1] | Retain the latest revision retry state; wait for consumer completion before storage reuse. |
| Measurements | Comparison harness separates readback and direct GPU-complete batches and records adapter/CPU/memory data. [V3] | Do not substitute submission timing for GPU completion, or readback latency for presentation latency. |

### Unverified results

No runtime result in this section was measured by this audit.

- Exact native/portable pixels, including font fallback, antialiasing, emoji, sprites, ligatures, descenders, faint colors, and cursor overlap.
- Real OS IME integration, candidate placement, focus transitions, selection gestures, accessibility registration, clipboard integration, and surface recovery.
- Native/portable visual equivalence for every Kitty format, placement tie, source crop, animation, and scrollback transition.
- Linux Vulkan driver breadth, Metal, DX12, GLES, software adapters, Windows native toolchain support, and WebAssembly.
- Real device resets, GPU hangs, out-of-memory behavior, stale cross-process resources, and compositor teardown races.
- Long-session cache steady state, actual allocator residency, transient memory peaks, and multi-view image-heavy throughput.
- End-to-end input-to-present latency, display pacing, power use, hidden-session CPU use, and scanout.

## Migration criteria

1. Define the supported appearance, input, image, and platform profile before changing the default backend.
2. Close each required P0 gap, or keep native rendering for profiles that require it.
3. Match font files, pixel size, native measured cells, baseline, DPI, theme, and padding before comparing images.
4. Keep session input, animation service, and transport progress independent of render visibility and output holds.
5. Preserve search/selection precedence, composition lifecycle, wide-cell boundaries, and independent view state.
6. Submit plain encodes in the required order, or use `GpuBatch` for shared-pool multi-view updates.
7. Use damage receipts only for preserved textures, and commit them only after submission.
8. Test external target replacement, discarded commands, callback forwarding, fresh-device recovery, and texture-request failure without CPU substitution.
9. Measure a small representative view set on one identified physical GPU with validation separate from timing.
10. Compare sparse text, scrolling, full repaint, Unicode, and changing images with the same source and completion boundary.
11. Record median/p95 latency, CPU time, uploads, accounted allocations, actual driver memory, and all excluded costs.
12. Accept a platform only after its hardware smoke and host integration pass; WGPU compilation alone is insufficient.

The existing checks cover useful subsets. `src/render_core/*_tests.rs` covers geometry, shaping, limits, and retained scenes. [V1]

`src/wgpu_renderer/tests.rs` covers texture consumers, target replacement, resize, four presentation formats, and image-layer transitions. [V1]

`gpu_portability` provides a bounded hardware smoke with explicit Vulkan, Metal, or DX12 selection. With `headless`, it also checks device replacement. [V2]

`gpu_compare` provides matched-source fixtures and separate readback/direct measurement paths. Its hidden cursor fixture does not establish cursor, composition, or search parity. [V3]

For focused checks, use the repository's pinned offline environment and exact test filters. Do not run a full benchmark merely to approve this document.

These commands are proposed checks, not results from this audit:

```sh
cargo test --release --offline --no-default-features --features headless,render-gpu,gpu-experiment,vulkan-interop --lib render_core::scene::tests::
cargo test --release --offline --no-default-features --features headless,render-gpu,gpu-experiment,vulkan-interop --lib wgpu_renderer::tests::
cargo run --release --offline --no-default-features --features headless,render-gpu --example gpu_portability -- --backend vulkan
```

On supported hosts, replace `vulkan` with `metal` or `dx12` for the hardware smoke. Use each host's required native toolchain and fonts.

## Source index

Repository links refer to the inspected worktree. Symbol names are stable evidence points when concurrent changes move line numbers.

- **N1:** [`build.rs`](../crates/native/libghostty-vt-sys/build.rs), `GHOSTTY_COMMIT`; [`native/source.rs`](../crates/native/libghostty-vt-sys/native/source.rs), `extract_source`/`verify_archive`; [`native/build.rs`](../crates/native/libghostty-vt-sys/native/build.rs), platform/toolchain checks.
- **N2:** [`offscreen/renderer.rs`](../crates/native/libghostty-vt/src/offscreen/renderer.rs), renderer API, `cursor_phase`, `render`, `replace`, `next_deadline`; [`offscreen/options.rs`](../crates/native/libghostty-vt/src/offscreen/options.rs), font/color/appearance contracts.
- **N3:** [`bridge/context.zig`](../crates/native/libghostty-vt-sys/native/bridge/context.zig), `initialize`/`createGrid`; [`bridge/render.zig`](../crates/native/libghostty-vt-sys/native/bridge/render.zig), appearance/preedit/search/dirty-generation rendering; [`native/build/renderer.rs`](../crates/native/libghostty-vt-sys/native/build/renderer.rs), canonical capture and animation adaptation.
- **N4:** [`session/render.rs`](../src/session/render.rs), native session forwarding and font/resize helpers; [`session/view/gpu.rs`](../src/session/view/gpu.rs), independent observer forwarding.
- **N5:** [`offscreen/frame.rs`](../crates/native/libghostty-vt/src/offscreen/frame.rs), texture/pixel/fence contracts; [`offscreen/host.rs`](../crates/native/libghostty-vt/src/offscreen/host.rs), EGL host and device generation.
- **N6:** [`offscreen/dmabuf.rs`](../crates/native/libghostty-vt/src/offscreen/dmabuf.rs), bounded export leases, readiness and backpressure.
- **P1:** [`wgpu_renderer.rs`](../src/wgpu_renderer.rs), `GpuRenderer`, target validation, encode/draw order, image uploads/intermediate, texture allocation.
- **P2:** [`render_core/scene.rs`](../src/render_core/scene.rs), `capture`, `build_row`, dirty rows, selection/cursor/decorations.
- **P3:** [`model/frame.rs`](../src/model/frame.rs), frame metadata and display-color contract; [`vt/render.rs`](../src/vt/render.rs), native-to-frame style conversion.
- **P4:** [`render_core/options.rs`](../src/render_core/options.rs), portable controls/limits; [`render_core/shaping.rs`](../src/render_core/shaping.rs), font database, anchored shaping, raster/cache behavior; [`wgpu_renderer/resources.rs`](../src/wgpu_renderer/resources.rs), atlas sharing, pipelines, loss callbacks, device hint.
- **P5:** [`render_core/source.rs`](../src/render_core/source.rs), source/image-resource contract; [`render_core/images.rs`](../src/render_core/images.rs) and [`images/sampling.rs`](../src/render_core/images/sampling.rs), placement layers, CPU sampling and composition.
- **P6:** [`render_core/grid.rs`](../src/render_core/grid.rs), supported sprite adapter and coverage rectangles.
- **P7:** [`wgpu_renderer/batch.rs`](../src/wgpu_renderer/batch.rs), atlas-pinned multi-view submission, failure and drop behavior.
- **P8:** [`wgpu_renderer/damage.rs`](../src/wgpu_renderer/damage.rs), persistent target/receipt/damage baseline; [`wgpu_renderer/present.rs`](../src/wgpu_renderer/present.rs), copies/scissored draws; [`present.wgsl`](../src/wgpu_renderer/present.wgsl), sRGB transfer conversion.
- **P9:** [`wgpu_renderer/managed.rs`](../src/wgpu_renderer/managed.rs), visibility states, lazy allocation, inactive eviction, pressure, batched rendering.
- **P15:** [`wgpu_renderer/budget.rs`](../src/wgpu_renderer/budget.rs), `GpuMemoryUsage`, local/shared `memory_usage`, cache trimming, and raster-epoch invalidation.
- **P10:** [`rendering.rs`](../src/rendering.rs), selection/fallback and texture policy; [`rendering/portable.rs`](../src/rendering/portable.rs), capture, rebind and portable leases.
- **P11:** [`wgpu_renderer/readback.rs`](../src/wgpu_renderer/readback.rs), explicit reusable blocking staging/readback.
- **P12:** [`rendering/image.rs`](../src/rendering/image.rs), origin/channel/alpha normalization and PNG output.
- **P13:** [`Cargo.toml`](../Cargo.toml), `render-core`, `render-gpu`, `gpu-experiment`, and native dependency graph.
- **P14:** [`session/input.rs`](../src/session/input.rs), composition/paste/focus; [`input/keyboard.rs`](../src/session/input/keyboard.rs), composing and commit encoding; [`input/mouse.rs`](../src/session/input/mouse.rs), protocol/motion queries; [`input/gesture.rs`](../src/session/input/gesture.rs), native selection gestures; [`session/view.rs`](../src/session/view.rs), observer state; [`README.md`](../README.md), host/security/accessibility contracts.
- **U1:** Pinned upstream [`renderer/generic.zig`](https://github.com/ghostty-org/ghostty/blob/58deb5fb92503433c9da25047f9e7932b0ef1a2c/src/renderer/generic.zig), `DerivedConfig`, `animationWake`, selected-cell precedence, faint alpha, underline ordering, links and preedit.
- **U2:** Pinned upstream [`renderer/cursor.zig`](https://github.com/ghostty-org/ghostty/blob/58deb5fb92503433c9da25047f9e7932b0ef1a2c/src/renderer/cursor.zig), cursor priority, password lock, focus, blink and preedit.
- **U3:** Pinned upstream [`cell_text.v.glsl`](https://github.com/ghostty-org/ghostty/blob/58deb5fb92503433c9da25047f9e7932b0ef1a2c/src/renderer/shaders/glsl/cell_text.v.glsl), linear colors, minimum contrast and cursor foreground.
- **X1:** [`render-interop/src/vulkan.rs`](../crates/native/render-interop/src/vulkan.rs), same-device/import restrictions; [`native.rs`](../crates/native/render-interop/src/native.rs), exportable allocations and explicit sync.
- **V1:** [`wgpu_renderer/tests.rs`](../src/wgpu_renderer/tests.rs), [`scene_tests.rs`](../src/render_core/scene_tests.rs), [`shaping_tests.rs`](../src/render_core/shaping_tests.rs), [`images/tests.rs`](../src/render_core/images/tests.rs), [`grid/tests.rs`](../src/render_core/grid/tests.rs). These cover portable behavior, not complete native feature parity.
- **V2:** [`gpu_portability/main.rs`](../examples/gpu_portability/main.rs), selected hardware backend, pixels, external targets, presentation formats, and optional recovery.
- **V3:** [`gpu_compare/workload.rs`](../examples/gpu_compare/workload.rs), fixture and marker; [`direct.rs`](../examples/gpu_compare/direct.rs), independent view targets; [`report.rs`](../examples/gpu_compare/report.rs), CPU/completion/fidelity statistics.
