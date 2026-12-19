# Native Ghostty and portable rendering parity

## Scope and status

This audit compares the engine's native EGL bridge with its portable WGPU renderer. It also identifies upstream Ghostty features that neither engine API exposes.
Ghostty's VT core interprets terminal bytes and maintains the grid. It does not choose the pixels in a portable frame.
The native path uses Ghostty's renderer through EGL. Portable WGPU and CPU use a shared layout and font stack.
Compare the same grid, cell metrics, font fallback, theme, scale and cursor state before attributing a difference to a renderer.

Check the visible text first. For example, `gpu_parity` supplies `ni\u{301} 日本` during input composition.
The native bridge now retains complete graphemes and uses Ghostty's terminal shaping path for this preview.
`gpu_parity` checks the accent itself, unchanged following cells, canonical text, and ordinary shaped terminal text.
Treat lost marks, changed cell positions and clipped images as defects. Compare antialiasing separately under a fixed font profile.
Native preedit also checks multiple marks, ZWJ emoji, modifiers, variation selectors, flags, Arabic joining, and clipped suffixes.
The native proof compares each overlay with ordinary underlined terminal text through EGL.
Native candidate rectangles must match the final visible physical cell.
This is a glyph-content check, not a universal cross-renderer pixel-equality threshold.

The 2026-12-18 correction passed `gpu_parity` on the RX 9070 XT with Mesa `26.3.2-arch3.2`.
The native accent changed nine pixels in its own cell; following cells stayed identical.
The decomposed preview matched the precomposed preview exactly.
All 12 native shaping-reference cases matched ordinary terminal pixels and final-cell candidate anchors.
All 16 existing cases passed across EGL, WGPU, and CPU, including cancellation, recovery, and retained updates.
Evidence is in `target/readiness/parity/composition-fix/metrics.json` and its sibling PNG/RGBA files.
These checks cover the configured fonts and this Linux device, not OS candidate placement or other drivers.
The earlier visible-effect counts below did not establish accent fidelity.

The pinned Ghostty revision is `58deb5fb92503433c9da25047f9e7932b0ef1a2c`. The engine build verifies its source archive checksum. [N1]

**Implemented** means that the inspected source contains the complete stated path. It does not mean that this audit ran it.

**Partial** means that the path exists but differs in behavior, controls, coverage, or cost.

**Missing** means that the inspected renderer path has no implementation or public control for the stated behavior.

**Unverified** means that source inspection cannot establish the result. This status is separate from implementation status.

The source audit made no production changes. The acceptance section below records later Linux hardware checks and their limits.

## Decision summary

Portable WGPU supports retained textures, shaped text, selections, native search overlays, styled composition, caller-driven cursor timing, synchronized-output holds, and appearance controls. [P1–P6, P16–P20]

Host background images and trusted WGSL postprocessing also have source implementations. Neither API promises Ghostty configuration-file or shader-source compatibility. [P21, P22]

The GPU image path uploads native image resources and draws placements on the GPU. It no longer CPU-composites Kitty viewport layers. [P23]

These mechanisms do not establish complete native parity. Font output, decoration geometry, defaults, host integration, and runtime behavior still require profile-specific acceptance.

Batch, damage, managed visibility, and resource accounting complement these display features. None establishes platform support or performance results. [P7–P9, P15]

| Priority | Finding | Required migration result |
| --- | --- | --- |
| P0 gate | Plain preedit and CPU/WGPU `ImeComposition` expose a candidate anchor. | Check clipping, grapheme boundaries, cancellation, and host candidate placement. [P16] |
| P0 gate | Sessions, views and `RenderableFrame` support search overlays. | Check active matches, selection precedence, screen changes and observer isolation. [P17] |
| P0 gate | Cursor deadlines and mode-2026 holds now exist. | Check timeout release, activity resets, hidden-source service, and first-frame behavior without stopping input. [P18, P19] |
| P1 gate | `Appearance` exposes opacity, contrast, faint alpha, and cell-relative highlight colors. | Check transparent output, explicit backgrounds, decorations, and fallback normalization. [P20] |
| P1 | Font engines, decoration geometry, and selection defaults still differ. | Review matched-font fixtures and approve each required difference. [P2, P4, P20] |
| P1 gate | Kitty placements now use per-resource GPU textures and destination snapshots. | Check ordering, cropping, image generations, alpha, and retained output; measure costs separately. [P23] |
| P1 | Device-loss reporting requires callback installation or forwarding. | Reject stale resources; restore content and reapply host renderer controls on a fresh device. [P4, P10] |
| P1 gate | WGSL effects and host background images now exist. | Keep inputs trusted; check effect chains, alpha, full damage, and background ordering. [P21, P22] |
| P1 gate | WGPU backend availability does not prove engine portability. | Run the real hardware smoke on every supported OS/backend/toolchain. [V2] |
| P2 | Native preedit remains plain. Portable shaders use WGSL, not Ghostty shader source. | Check host translation instead of assuming upstream application parity. [P4, P16, P22, U1] |

## Public API and embedding

| Capability | Native engine | Portable engine | Status and evidence |
| --- | --- | --- | --- |
| Device ownership | Owned surfaceless EGL, or unsafe borrowed EGL/share group | Caller supplies WGPU device and queue; no adapter/device creation | Implemented; distinct embedding contracts. [N2, N5, P1, P4] |
| Source types | Native terminal/render state; `Session` and `View` adapters | `Source::{Session, View, Frame, Captured}` | Ordinary `Frame` excludes pixels and search. Opt into `RenderableFrame::capture` with bounded capture options for detached rendering. [N2, N4, P5] |
| Native output | Exclusive `GpuFrame` lease; GL texture identity | Retained WGPU texture through `native_texture()` | Implemented; not interchangeable handles. [N5, P1] |
| Policy API | `render_texture()` returns `Option<Texture>` | `render_portable_texture()` returns the retained texture | Partial API equivalence; native unchanged/held output can return `None`. [P10] |
| External output | Explicit EGL host and default framebuffer presentation | `set_target()` and `use_internal_target()` | Implemented; portable output requires exact-size RGBA8 Unorm and required usages. [N5, P1] |
| Presentation | EGL blit; host owns window swap | `encode_present()` supports RGBA/BGRA Unorm and sRGB | Implemented; portable targets must match dimensions. Neither path owns a window. [N5, P1, P8] |
| Command ownership | Native producer/consumer fences and exclusive lease | `encode()` uses the caller's encoder; `render()` submits | Implemented; plain portable encodes require submission before the next shared-pool update. [N5, P1] |
| Multi-view submission | Independent native renderer/context state | `GpuBatch::{encode, render, render_damage, submit}` | Implemented in source; one shared pool, pinned atlas, one submission. [P7] |
| Abandoned commands | Release/poison/recover contracts | Manual `invalidate()` for plain encodes; batch drop invalidates all touched renderers | Implemented; submission order remains a host contract. [N2, N5, P1, P7] |
| Persistent-target damage | Native dirty-row rebuilding; frame/host presentation remains separate | `PresentationTarget`, `encode_present_damage()`, receipt commit | Implemented in source; retain one baseline per persistent texture. Do not assume swapchain preservation. [N3, P8] |
| Hidden views | Native `set_visible(false)` stops draws/blink, but still observes hold expiry | Manager applies portable focus/cursor visibility and skips inactive capture/uploads/draws | Implemented scheduling path; supplied retained hidden sources service an already active same-source hold. Host must supply them at deadlines. [N2, P9, P18, P19] |
| View lifetime | Explicit native attach/detach; independent caches | Independent scenes; manager registration is lazy | Implemented; observer sessions remain caller-owned and must continue receiving output. [N2, N4, P2, P9] |
| CPU pixels | Optional borrowed native readback | Explicit `Readback::{read, read_into}` | Implemented; staging removes row padding and swaps BGRA channels, but does not normalize alpha. Rendering alone does not read pixels. [N5, P11] |
| Unified pixels/PNG | Native origin/alpha normalization | Policy capture unpremultiplies portable readback | Implemented conversion paths; `RgbaImage` promises top-left straight RGBA8 sRGB, unlike raw retained texture bytes. [P10, P12] |
| Cross-device/process output | Bounded native DMA-BUF snapshots/leases | Separate Linux Vulkan export pool, not ordinary texture export | Implemented, backend-specific; negotiate format and explicit fences. A WGPU texture clone is same-device only. [N6, X1] |
| Texture lifetime | Lease excludes render/resize/close/reuse | WGPU handles can be cloned; submission ordering controls reuse | Partial equivalence; a cloned retained output is not an immutable frame snapshot. [N5, P1, X1] |
| Native platform | Linux x86-64 GNU, EGL desktop OpenGL 4.3 | WGPU abstraction; caller selects backend | Native restriction implemented; portable OS/backend success unverified. [N1, N5, V2] |
| Native toolchain | Private pinned Ghostty renderer build | Portable renderer still uses the native Ghostty VT through `session` | Implemented dependency distinction; `render-gpu` does not mean a pure-Rust terminal or automatic WebAssembly support. [P13] |
| GUI services | No complete application/window frontend | No complete application/window frontend | Missing from both renderer APIs; host owns surface loss, scaling, clipping, focus, clipboard, accessibility registration, and OS IME. [N2, N5, P1, P14] |

### Alpha and color contracts

Native `GpuFrame` and `GpuPixels` use bottom-left RGBA. RGB is premultiplied in linear space, then sRGB-encoded. Native DMA-BUF output specifies top-left premultiplied BGRA. [N5, N6]

Portable retained output uses top-left premultiplied sRGB code values. Raw `Readback` retains that alpha representation while packing rows and normalizing RGBA/BGRA channels. [P1, P11, P23]

Policy `RgbaImage` capture converts both backends to straight alpha. Native conversion removes alpha in linear space; portable conversion removes it from sRGB code values. Do not unpremultiply normalized bytes again. [P12]

`BackgroundImage::new` accepts straight RGBA8 sRGB. WGSL postprocessing instead receives and returns premultiplied sRGB code values, not linear RGB. [P21, P22]

These are separate contracts. Opaque fixtures cannot prove transparent composition or conversion parity.

## Display behavior and input

| Feature | Portable status | Native comparison and source evidence |
| --- | --- | --- |
| VT parsing, palette, alternate screen, scrollback | Implemented, shared | Both use the same Ghostty terminal state, not separate emulators. [N3, N4, P5, P13] |
| RGB/palette colors and inverse | Implemented | Capture resolves cell colors before portable drawing. Do not apply inverse again. [P3] |
| Faint text | Implemented alpha mechanism; exact parity unverified | New captures preserve `pre_faint_foreground`; portable appearance applies foreground/decorative alpha. Legacy display-only frames avoid a second dimming. [P3, P20, U1] |
| Invisible text and decorations | Implemented | Portable skips text and decorations. Native also skips foreground elements. [P2, U1] |
| Bold, italic, fallback | Implemented mechanism; visual parity unverified | Cosmic/Swash versus native font discovery/rasterization. Portable synthesizes bold for static faces below weight 600 when the request is at least 600. [P2, P4, N3] |
| Ligatures, combining marks, Arabic joining | Implemented mechanism; full corpus unverified | Portable advanced shaping preserves terminal cell anchors and forces physical LTR order. This is not paragraph bidi layout. [P4, V1] |
| Wide cells and wide-tail cursor | Implemented mechanism; edge parity unverified | Portable uses captured widths and cursor wide-tail metadata. Check selection boundaries and clipped right-edge glyphs. [P2, P3] |
| Emoji and color glyphs | Implemented color-raster path; coverage unverified | Portable accepts Swash color rasters. Explicit VS15/VS16 selectors override `EmojiPresentation`, including `Auto`, when a suitable face exists. [P4] |
| Subpixel raster input | Missing | Portable explicitly returns `Unsupported` for `SwashContent::SubpixelMask`. Native equivalence was not established. [P4] |
| Blocks, box drawing, braille and terminal sprites | Implemented supported sprite set | Portable uses the maintained `qwertty-term-sprite` geometry, not a font for supported single scalars. Combining text stays with shaping. [P6] |
| Single/double/curly/dotted/dashed underline | Implemented ordering; exact geometry parity unverified | Portable CPU and GPU paint underlines before font and sprite glyphs, like native. Strike, overline, and foreground cursor geometry retain their later order. [P1, P2, P6, U1] |
| Underline color, strike, overline | Implemented alpha/contrast controls; exact parity unverified | Portable resolves explicit underline colors, faint alpha, and contrast. Font metrics and rasterization still differ. [P2, P20, U1] |
| Selection range and text extraction | Implemented, shared | Native gestures and terminal selections remain independent of renderer choice. [P14] |
| Selection paint | Implemented configurable colors; defaults remain partial | `Appearance` supports RGB and cell-relative colors. Unset portable selection colors retain `RenderOptions` defaults, unlike native theme-derived defaults. [P2, P20, N2, U1] |
| Search and selected-match paint | Implemented for sessions, views and explicit captures | Portable clips viewport ranges, includes wide tails, and dirties old/new highlights. Selection takes precedence. Detached captures own their search state. [P17, P20] |
| Cursor block/bar/underline/hollow | Implemented sprite geometry and color controls; exact pixels unverified | Portable uses terminal sprites plus `cursor_color`/`cursor_text_color`; fonts and rasterization still differ. [P19, P4, U2] |
| Cursor blink and activity reset | Implemented controller; lifecycle parity unverified | Portable exposes 600 ms phases, `next_deadline()`, and `reset_cursor_blink()`. Live sources use native activity counters; detached frames use revision. [P19, P5, N2] |
| Unfocused cursor | Implemented portable control | `set_focused()` selects a hollow cursor; manager forwards visible focus state. This native EGL bridge still exposes no renderer focus setter. [P9, P19, N2, U2] |
| Password-input lock cursor | Implemented mechanism; font coverage unverified | Portable consumes `password_input` and shapes the Nerd Font lock glyph. Check required font coverage and cursor priority. [P19, U2] |
| SGR text blink | Unverified | The frame preserves a cell blink flag, but the portable scene has no blink phase. Do not infer native support from the flag. [P2, P3] |
| Synchronized output, mode 2026 | Implemented hold/reset mechanism; initial output differs | Portable retains prior pixels or initializes a background-only first target. Native can return no frame. Live mode resets after one second; detached frames cannot change. [P18, P1, N2] |
| Plain composition/preedit | Implemented paint and anchor mechanism | Both paths preserve graphemes, use cluster widths, and expose the final visible cell. Native EGL uses Ghostty's ordinary font fallback and shaping. Both retain the native visible-suffix policy at the right edge. No PTY writes occur. [N2, P16] |
| Rich composition caret/selection | CPU and WGPU; not native EGL | `set_composition` takes single-line text, ordered attribute ranges, optional selection and caret. Use UTF-8 byte offsets at grapheme boundaries. The host converts platform offsets and owns candidate UI. [N2, P16] |
| Composition commit/cancel | Implemented, shared | Keyboard commit, `commit_text`, send, paste, Escape, and focus loss use session input rules. Rendering must not duplicate these writes. [P14] |
| Physical keys and keyboard protocols | Implemented, shared | Native encoder receives actions, modifiers, consumed modifiers, unshifted codepoint, UTF-8, and composing state. [P14] |
| Mouse, focus reports, bracketed paste | Implemented, shared | Session encoders derive active terminal protocols. Host maps physical coordinates and chooses pointer reports versus selection. [P14] |
| Native motion-tracking query | Partial public feature gating | `mouse_motion_tracking()` currently requires `native-offscreen`, although portable hosts also need pointer policy. [P14] |
| Selection gestures and autoscroll | Implemented, shared | Native click/drag/release supports configurable word/line behavior and Alt rectangles. Host schedules autoscroll ticks. [P14] |
| Hyperlink lookup and pointer shape | Metadata available; native hover paint missing | Portable targets accept an explicit viewport hover point. The host owns pointer tracking and link activation. [P3, P14, U1] |
| Independent views | Implemented | Source binding changes invalidate portable scenes. Native view rendering clears composition and copies observer-local search. [P2, N4] |
| Resize, DPI and baseline | Partial API equivalence | Native measures points/DPI and offers transactional session font/resize helpers. Portable takes pixel size, baseline, and cell geometry at construction. [N2, N4, P1, P4] |
| Render-induced PTY resize | Correctly absent | Portable source geometry does not resize the session. Native session rendering rejects mismatched cell metrics; explicit helpers perform resizing. [N4, P1] |
| Accessibility and clipboard | Host integration, not renderer parity | Accessibility snapshots and selection extraction do not depend on a rendering backend. Host owns OS adapters and clipboard policy. [P14] |

### Images and composition

| Feature | Status | Evidence and limit |
| --- | --- | --- |
| Kitty protocol state, image storage, animation | Implemented, shared | Both consume native resources. Source/session/view clocks advance animation; native renderer adaptation disables its independent animation tick. [N3, N4, P5] |
| Below-background, below-text, above-text placements | Implemented GPU draw path; integration unverified | Portable sorts `(z, image_id)` and draws each declared layer in terminal order. Other layers return `Unsupported`. [P23] |
| Cropping, offsets, clipping, scaling | Implemented GPU geometry/filtering mechanism; exhaustive parity unverified | Portable builds source UVs and destination vertices, then scissors placements to dirty viewport spans. [P23] |
| Image alpha and sRGB | Implemented shader mechanism; complete parity unverified | sRGB source textures filter straight linear RGB/alpha. The shader blends with a destination snapshot and writes premultiplied sRGB code values. [P23] |
| Image upload and retained invalidation | Implemented resource cache; performance unverified | Resource generations reuse unchanged textures. RGB sources expand on the CPU; RGBA uploads borrow native bytes. Placement changes invalidate scene rows. [P1, P23] |
| External target image composition | Implemented destination-snapshot path; runtime unverified | GPU composition samples a separate destination snapshot and writes RGBA8 Unorm output. It does not require an external sRGB-compatible view. [P23] |
| Captured-frame image rendering | Missing by design | `Source::Frame` has no native image storage and rejects placements. Use a session/view or supply a separate host image contract. [P2, P5] |
| File/shared-memory image access | Shared security policy | Switching renderers must not enable native external image access. Views do not acquire new file/shared-memory images. [P14] |

## Shader and configuration inventory

Upstream renderer support does not imply engine API support. The native bridge constructs default Ghostty configuration and exposes only its font and appearance subset. [N2, N3]

| Effect or control | Native engine API | Portable API | Classification |
| --- | --- | --- | --- |
| Background alpha and explicit-cell alpha policy | `GpuAppearance` | `RenderOptions.appearance` | Implemented controls; highlights/inverse stay opaque. Raw versus normalized alpha remains an explicit consumer contract. [N2, P20] |
| Cursor alpha | `GpuAppearance` | `Appearance.cursor_opacity` | Implemented controls; portable unfocused cursor stays opaque. [N2, P19, P20] |
| Minimum text contrast | `GpuAppearance`, native text shader | `Appearance.minimum_contrast` | Implemented portable color/alpha adjustment; native pixel equivalence unverified. [N2, U3, P20] |
| Selection and search cell-relative colors | `GpuColor` | `CellColor` and `Appearance` highlight fields | Implemented controls; portable selection defaults still differ. [N2, P17, P20] |
| Transfer-correct RGBA/BGRA/sRGB presentation | Native texture color/origin contract | Built-in WGSL presentation conversion | Implemented paths; profile-specific validation required, including premultiplied transparent output. [N5, P8] |
| User shader chains and Shadertoy uniforms | Not exposed | Trusted `PostprocessShader`, async `set_postprocess_shaders()` | WGSL function chains expose resolution, viewport, cell and grid geometry, focus, host time, delta and frame. No Ghostty GLSL/Shadertoy compatibility. [P22, U1] |
| Shader animation and focus policy | Not exposed | `set_postprocess_time()`; host schedules renders | Partial upstream equivalence; no internal effect timer or automatic focus-animation policy. Active effects repaint the full scene. [P22] |
| Background image path, position, fit, repeat, opacity | Not exposed | Trusted decoded `BackgroundImage`; fit/position/repeat/opacity | Implemented pixel-based background controls. No paths/URLs or terminal-controlled loading; cached viewport painting still executes on the CPU. [P21] |
| Alpha-blending mode and linear correction selection | Not exposed | Fixed pipeline choices | Missing configuration parity with upstream. [U1, P4] |
| Window colorspace, HDR/wide gamut, blur | Not exposed as engine window controls | Not exposed | Missing or host-owned; neither path proves HDR/blur support. [U1, N5, P1] |
| Font features and shaping boundaries | Not exposed | `Typography.features`, ligature controls, `ShapingBoundary::Cell` | Portable features depend on the font and shaper. This is not native configuration parity. |
| Font thickening, style enable/disable, bold color | Not exposed | Portable weight, face, fallback, emoji and thickening controls | Static faces can synthesize missing bold. Color glyphs skip thickening. Bold color and upstream style policies still differ. |
| Cursor-text color and native padding-color policy | Not exposed | `cursor_text_color`; uniform pixel padding | Cursor-text control implemented. Native padding-color policy remains absent; portable background images exclude padding. [P19, P21, U1] |
| Vsync, refresh policy and scanout | Host-owned | Host-owned | Not established by texture render or readback timings. [N5, P1] |

## Recovery, retention, and performance

| Area | Implemented path | Remaining criterion |
| --- | --- | --- |
| Native failure isolation | Poisoned renderer, shared device generations, stale-frame rejection, explicit recovery and borrowed-context replacement. [N2, N5] | Exercise real context loss and consumer teardown, not only injected notifications. |
| Portable device loss | Shared first-loss notifier; callback forwarding or opt-in installation. Fresh resources create a new renderer. [P4, P10] | Preserve the host callback; notify every pool on the failed device. Verify old resources stay rejected. |
| Automatic fallback | `Auto` falls back to CPU for GPU initialization/loss on pixel requests. Texture requests still fail. [P10] | Match CPU geometry/fonts explicitly. Do not treat a CPU screenshot as a replacement texture. |
| Recovery content | Native restores font, appearance, preedit and copied search. Portable policy rebind rebuilds source-derived state from configured options. [N2, P10] | Check unchanged source content. Reapply host focus, cursor visibility, effect shaders/time, and presentation targets where the host owns them. |
| Dirty work | Native tracks capture generations. Portable tracks terminal, search, composition, cursor, image, and hold-release changes. Active effects force full repaint. [N3, P2, P16–P23] | Compare retained/fresh output after metadata-only changes, scroll, resize, rebind, holds, and abandoned encodes. |
| Shared text resources | Portable pools share compatible fonts, shapes, rasters, and glyph atlas. Recent shapes and raster epochs support trimming. CPU rasters also have entry and payload limits. [P4] | Bound total resource use, including inactive targets and font groups; cache limits are not a process-memory cap. |
| Allocation accounting and trimming | `GpuMemoryUsage` reports texture/buffer payloads, cache estimates, and external targets separately. Renderer/pool `trim_caches()` preserves output and invalidates future scene state. [P15] | Sum shared usage once and local usage per renderer. `total_bytes()` excludes external textures, font databases, pipelines, bind groups, and driver/allocator overhead. |
| Multi-view GPU work | `GpuBatch` retains atlas pins until one submission; a failed batch cannot submit. [P7] | Verify many distinct glyph sets, mixed formats, aborted batches, and resource-pool rejection. |
| Presentation damage | Row-based damage and committed persistent-target baselines avoid unchanged presentation pixels. [P8] | Verify accumulated changes, discarded receipts, target replacement, and correct full fallback. |
| Inactive retention | Managers sharing `GpuResources` account for each other's managed allocations. Each manager can reclaim its own inactive views. Visible views stay resident. [P9] | Call `reclaim()` on each owner under pressure. `evict_inactive()` frees inactive allocations explicitly. Unmanaged views and driver costs are not covered by a hard VRAM cap. |
| GPU-only claim | Render/present APIs do not read GPU pixels. Kitty placements now compose on the GPU; font rasterization, RGB expansion, and host background painting still use the CPU. [P1, P4, P21, P23] | Report CPU work, resource uploads, destination copies, effect passes, submission time, and GPU completion separately. No speed result follows from this source change. |
| Allocation hints | Recommended WGPU descriptor selects `MemoryHints::MemoryUsage`. [P4] | It cannot change an existing device allocator or guarantee lower residency on every backend. |
| Transport pressure | Native and Vulkan export pools return no slot rather than queueing unlimited frames. [N6, X1] | Retain the latest revision retry state; wait for consumer completion before storage reuse. |
| Measurements | Comparison harness separates readback and direct GPU-complete batches and records adapter/CPU/memory data. [V3] | Do not substitute submission timing for GPU completion, or readback latency for presentation latency. |
| Effects trust and retention | Shader replacement validates WGSL before replacing a working chain. An empty chain releases effect state; scratch textures are reused and accounted. [P22] | Validation is not a runtime-cost or termination guarantee. Reject terminal/remote/document shader input and preserve premultiplied output. |

### Portable font and cache contracts

The current source honors explicit text/emoji variation selectors under `EmojiPresentation::Auto`.
It discovers system presentation families only when a run requests a presentation.
`system_fallback = false` still restricts selection to configured families.
Missing fonts can still prevent the requested presentation.

Static faces below weight 600 synthesize requests of 600 or more with Swash outline emboldening.
The added strength is `font_size / 24` pixels.
Variable fonts use their weight axis instead.
Color glyphs and terminal cell advances stay unchanged.
This rule does not establish native pixel equality.

The CPU raster cache retains at most 8192 entries, including missing glyphs.
Its retained pixel capacity is at most the smaller of 8 MiB and `max_svg_bytes`.
FIFO eviction does not invalidate retained screenshots or shaped rows.
An oversized raster serves its current draw without remaining cached.
Font databases, rasterizer scratch space, output pixels, and transient rasters remain outside this cache limit.

The hardware smoke checks transparent Unicode, emoji, complex scripts, decorations, and rich composition at pixel scales `1.0`, `1.5`, and `2.0`.
It checks sparse retention, fresh-render agreement, shared-cache trimming, released shared payloads, external replacement, and four transparent presentation formats.
With `render-cpu`, it compares CPU/GPU premultiplied bytes with a four-level maximum tolerance.
The current results appear under “Post-0.3.0 focused acceptance” below.

### Measured Linux acceptance

Acceptance ran on 2026-12-15, using Linux `7.3.8-1-cachyos`, Mesa `26.3.2-arch3.2`, Rust/Cargo `1.100.1`, and Zig `0.17.1`.
Both hardware adapters used native EGL/OpenGL 4.6 and portable Vulkan:

| DRM node | PCI device | Adapter |
| --- | --- | --- |
| `/dev/dri/renderD128` | `0000:03:00.0`, `1002:7550` | AMD Radeon RX 9070 XT; radeonsi/RADV GFX1201 |
| `/dev/dri/renderD129` | `0000:7b:00.0`, `1002:13c0` | AMD Ryzen 9 9950X3D integrated graphics; radeonsi/RADV RAPHAEL_MENDOCINO |

RADV printed its non-conformance warning. These results cover these devices and this driver, not Vulkan driver breadth.
No check opened a host window or measured display presentation.

#### Matched rendering and retained output

`gpu_parity` passed on both DRM nodes. Each run checked 13 cases across EGL, WGPU, and CPU: 39 backend/case combinations.
Each backend passed 21 visible-feature probes, semantic color/alpha probes, update markers, retained-feature checks, explicit synchronized holds/releases, and unchanged-frame checks.
The fixtures used DejaVu Sans Mono at 12 points, `/usr/share/fonts/TTF/DejaVuSansMono.ttf`, measured `10 × 19` cells, and baseline `15`.
The output size was `400 × 304`. Visual inspection covered the EGL/WGPU IME and combined-feature PNG pairs.
The combined-feature RGBA output was byte-identical between GPUs for each corresponding backend.

| Feature | Observed result |
| --- | --- |
| IME | Preedit `ni\u{301} 日本` changed 418 EGL pixels and 374 WGPU/CPU pixels in its region. |
| Search | Ordinary and active matches each changed 950 pixels per backend; both color probes passed. |
| Cursor | Block, opaque block, bar, underline, and hollow cases changed 190, 190, 19, 10, and 54 pixels per backend. |
| Appearance | Faint, contrast, selection, background opacity, and explicit-cell opacity cases passed their visible-effect and retention checks. |
| Alpha | Blank-background alpha was 140; explicit-cell alpha was 255 or 203, according to the enabled opacity policy. |
| Synchronized output | All 39 combinations per GPU retained the previous image during the hold and changed the update region after explicit release. |

Pixel equality between renderers did not pass as a general contract. The harness reports differences rather than rejecting them.
The largest enabled feature-region differences were the same on both GPUs:

| Pair | Case/region | Composite MAE /255 | p95 /255 | Maximum /255 | Pixels above 8 | Alpha MAE /255 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| EGL–WGPU | IME/IME | 5.751 | 40 | 184 | 8.53% | 0 |
| EGL–CPU | IME/IME | 5.755 | 40 | 184 | 8.53% | 0 |
| WGPU–CPU | combined/explicit-cell transparency | 0.324 | 1 | 2 | 0% | 0.000940 |

Composite errors compare straight-alpha pixels over black and white. They do not establish an approved visual tolerance.
The native/portable font and decoration differences therefore remain acceptance decisions, not missing-feature failures.

#### Focused behavior checks

The following 34 existing checks passed. Each group completed in at most 0.08 seconds, excluding artifact preparation.
The hardware filters explicitly included ignored tests. Vulkan hardware tests reject CPU adapters.

| Exact test filter | Passed | Covered behavior |
| --- | ---: | --- |
| `render_core::ime::tests::` | 6 | Wide/zero-width input, right-edge clipping, anchors, move/cancel retention, sparse rows, observer isolation |
| `render_core::search::tests::` | 5 | Navigation, output/clear invalidation, wrapping, wide tails, screen changes, selection precedence, observer isolation |
| `render_core::sync::tests::` | 5 | Native capture during holds, explicit release, resize, first target, external GPU target, detached deadlines, simulated timeout |
| `render_core::cursor::tests::` | 4 | 600 ms deadlines, activity reset, late wake, focus/visibility, composition suppression, lock priority, colors |
| `render_core::appearance::tests::` | 8 | Validation, highlight precedence, alpha, faint/decorations, contrast, native metadata, CPU/GPU retained transparent rows |
| `wgpu_renderer::effects::tests::` | 2 | Shader-chain output, invalid-shader retention, scratch reuse, external target, disable/restore, background CPU/GPU fixture agreement |
| `wgpu_renderer::images::tests::` | 3 | Crops, layer order, alpha, retention, aggregate budget rejection, cross-session texture reuse/release |
| `wgpu_renderer::recovery::tests::` | 1 | Fresh-device shader recovery, unchanged pixels, old external-target release |

`gpu_portability --backend vulkan` passed on both physical adapters.
It checked readback, repeated external/internal target replacement, four RGBA/BGRA Unorm/sRGB presentation formats, loss rejection, and fresh-device recovery.
`DRI_PRIME=pci-0000_7b_00_0!` selected the integrated adapter; its adapter report confirmed `IntegratedGpu` and PCI `0000:7b:00.0`.

The bounded `gpu_stability --workload loss` run also passed on the RX 9070 XT.
It used four batches, including one warmup, and finished in 0.40 seconds.
It destroyed real WGPU logical devices, forwarded loss callbacks, rejected stale resources, checked strict/texture errors, and restored unchanged owner/view content.
It also checked Auto CPU fallback against explicit CPU output. This was controlled logical-device destruction, not a physical reset or GPU hang.

#### Kitty acceptance

The bounded `gpu_images` run passed on the RX 9070 XT in 0.66 seconds.
It used two `512 × 512` RGBA images, one warmup and three measured frames per workload, with `960 × 608` output.
EGL and WGPU passed repeated overlap, sparse reuse, movement, and replacement/upload checks.
The overlap fixtures retained 12 placements; movement/replacement used one. These example fixtures used one image layer.
Source-reference RGB MAE ranged from 0.123 to 0.160 byte levels across the sampled outputs.
The separate three-test hardware image group covered additional layers and crops.
Three timing samples do not support a performance ranking or tail-latency claim.

#### Evidence and reproduction limits

Raw PNG/RGBA output, JSON metrics, logs, timings, and remote-query responses reside in `/tmp/terminal-engine-platform.bnBrTP`.
This temporary evidence directory is not a release artifact.
The parity report is `parity/metrics.json`; its SHA-256 is `717c02265e65c049c29f9ff0c84a4ef61920f1f18e9139fcb52ee4f304cb8f19`.
The integrated report is `integrated/parity/metrics.json`; Kitty and recovery evidence are `images/comparison.json` and `recovery.jsonl`.

The parity and portability commands rebuilt their examples successfully with `--release --locked --offline --no-default-features`.
Parity used `--features render-cpu,render-gpu,native-offscreen,vulkan-interop`; portability used `--features render-cpu,render-gpu`.
The environment resolved `$PWD/target/graphics`, `$PWD/target/sources/ghostty.tar.gz`, and `$PWD/target/sources/deps` before running.
These supplied `CARGO_TARGET_DIR`, `GHOSTTY_SOURCE_ARCHIVE`, and `GHOSTTY_ZIG_SYSTEM_DIR`, respectively.
Parity selected each node with `--drm-node`; Kitty used `--frames 3 --warmup 1 --image-size 512x512`.
Recovery used `--workload loss --batches 4 --warmup-batches 1 --deadline-secs 20`.

A later focused-test build waited for the shared Cargo lock and reached its 180-second command deadline.
The checks therefore used the existing release test executable, built at `2026-12-15 22:32:58 -0500`, rather than a fresh test build.
Its SHA-256 is `35e174b4f1579b8a0a0199282bf5ccdb8fc7b46b2ab978bd36501d60bdea3284`.
Each listed filter ran with `--include-ignored --nocapture`; these results do not certify later source changes.
Kitty and stability used existing release examples; their SHA-256 values were:

- `gpu_images`: `e79821d5837b47a62643e03df75dd2042c459d6ff80f4ca6fa097452da7a7038`
- `gpu_stability`: `2277e0acf92185c8e6c74eb40ab4ffce3c04c9141212b5df50017ab2fc51839c`

Direct artifact runs used the existing GPU-native `libghostty-vt.so` through `LD_LIBRARY_PATH`.
Its SHA-256 is `e8f831bde1b556d74b3fef53cd22d0a9ab78890d401397fa121e85711dff1472`.

### Post-0.3.0 focused acceptance

The expanded `gpu_portability --backend vulkan` passed on 2026-12-17 with both physical adapters listed above.
Adapter reports confirmed Vulkan, RADV Mesa `26.3.2-arch3.2`, and the expected discrete/integrated device identities.
The integrated run used `DRI_PRIME=pci-0000_7b_00_0!`.
RADV printed its non-conformance warning on both devices.
No check opened a host window or used an external connection.

Each adapter passed the following checks:

- Straight-alpha CPU output matched premultiplied GPU output within four byte levels at pixel scales `1.0`, `1.5`, and `2.0`.
- Fixtures included combining accents, Arabic, Japanese, Devanagari, VS15/VS16 hearts, ZWJ emoji, skin-tone modifiers, and decorations.
- Each script row contained visible ink. This does not reject missing-glyph boxes or establish correct linguistic shaping.
- Sparse updates preserved other rows. Fresh rendering, cache trimming, and external target replacement preserved output.
- Shared CPU cache payloads reached zero after trimming. Shared accounted payloads reached zero after each scaled fixture released its renderers.
- Rich IME paint and candidate rectangles matched CPU output. Cancellation restored the original GPU pixels at each scale.
- Four opaque and four transparent RGBA/BGRA Unorm/sRGB presentation paths preserved their expected bytes.
- Logical-device destruction rejected strict rendering, stale-device rebinding, and Auto texture requests.
- Auto pixel requests fell back to explicit CPU output. A fresh device restored strict and Auto GPU output without source changes.

The release build used `--locked --offline --no-default-features --features render-cpu,render-gpu`.
The exact library filter `render_core::shaping::tests::` passed 13 tests in `0.27` seconds, excluding compilation.
These checks covered real fallback font selection, blocked/configured fallback, variation-selector raster content, cell anchors, and typography controls.

The bounded `gpu_stability` checks used `render-cpu,render-gpu,native-offscreen,vulkan-interop` on the RX 9070 XT.
Both used four batches, one warmup batch, and a 20-second deadline:

| Workload | Configuration | Result |
| --- | --- | --- |
| `portable` | `--rounds 1 --views 2 --resize-steps 2` | Passed in `113.6` ms; all FD/RSS/VRAM growth checks passed. |
| `loss` | Existing owner/view fallback and recovery fixture | Passed in `305.5` ms; all resource-growth checks passed. |

Reports are `/tmp/terminal-engine-graphics-portable.jsonl` and `/tmp/terminal-engine-graphics-loss.jsonl`.
Both were freshly built with the pinned offline environment described above.

These checks establish bounded cache reclamation, not actual out-of-memory handling or a hard process-memory limit.
Scaled pixels do not establish OS HiDPI events, compositor scaling, or runtime monitor transitions.
Rendered IME rectangles do not establish OS candidate-window placement.
Device destruction is controlled logical-device loss, not a physical reset or hang.
Metal remains unavailable and unverified.

#### Linux edge acceptance

Additional checks passed on 2026-12-17 with Linux `7.3.9-2-cachyos` and the two Mesa adapters above.
All commands used the pinned offline environment and release profile.
No check opened a host window.

`gpu_parity` passed 16 cases across EGL, WGPU, and CPU at 12, 18, and 24 points on the RX 9070 XT.
Measured cells were `10 × 19`, `14 × 28`, and `19 × 37`, respectively.
The integrated GPU passed the same 16 cases at 12 points.
Each native case preserved pixels after renderer poisoning and explicit recovery on its live EGL context.
The combined fixture also passed runtime DPI changes to 144 and 192, then restored the original pixels and physical IME geometry.
IME cases covered right-edge clipping, overlong preedit, cancellation, and restoration.
The Unicode case checked combining text, wide-cell tails, and a joined emoji with DEC mode 2027 enabled.
Visual inspection covered the native and portable 24-point Unicode PNGs; neither showed missing-glyph boxes in that fixture.

The expanded portable smoke passed on both physical adapters at pixel scales `1.0`, `1.5`, and `2.0`.
It also rejected split-grapheme caret offsets without replacing working composition.
Right-edge and overlong rich composition preserved expected candidate cells, CPU/GPU agreement, cache-trim output, and cancellation.
Explicit VS15/VS16 composition used one or two terminal cells, respectively, with correct right-edge anchors at every tested scale.

The following focused library groups passed: IME 12, shaping 14, native alpha 2, portable target 1, recovery 1, effects/background 2, native ownership 6.
Each group completed within `0.30` seconds, excluding compilation.
Shaping checks rejected missing glyphs and broken emoji ligatures, and matched canonical accent forms.
Native policy screenshots preserved transparent background colors at opacity `0`, `0.25`, `0.55`, `0.95`, and `1`.
Portable effects preserved premultiplied alpha through inversion, chained shaders, external output, and disabling effects.
Fresh-device recovery preserved rich composition, its candidate rectangle, shader output, and loaded font bytes after deleting the font file.

Bounded `gpu_stability` runs passed for `portable`, `egl`, and `loss`, with four batches, one warmup, two views, and two resize steps.
Their elapsed times were `137.1`, `157.5`, and `333.7` ms. All configured FD/RSS/VRAM growth checks passed.
Evidence resides in `/tmp/terminal-engine-linux-rendering.XpECGW`: `parity-{12,18,24}/metrics.json`, `integrated/metrics.json`, and `{portable,egl,loss}.jsonl`.
These temporary artifacts are not release artifacts.

The native recovery check replaces renderer resources on a live context; it does not cause EGL context loss.
Portable device destruction remains logical-device loss, not a GPU reset.
No result establishes OS candidate-window placement, monitor transitions, compositor recovery, actual out-of-memory handling, or linguistic correctness across an exhaustive Unicode corpus.

### Remote Metal availability

Read-only GitHub queries found zero repository self-hosted runners.
The optional Metal job requires `self-hosted`, `macOS`, and `gpu`. It does not wait for the hosted compilation matrix.
On a Mac outside Actions, run `bash scripts/check-gpu-portability.sh hardware --backend metal`.
The organization runner query returned HTTP 403, so organization-level availability remains unknown.
The configured SSH host inventory exposed no identifiable macOS acceptance host.

[Existing workflow run 49713645598](https://github.com/reyamira/terminal-engine/actions/runs/49713645598) passed its hosted `macos-15` compile/link job.
Its hardware job was skipped. This is compilation evidence, not a Metal rendering result.
No workflow was dispatched, no new runner was registered, and no external CI was triggered by this acceptance work.
Metal hardware acceptance remains unverified through the available authorized infrastructure.

### Unverified results

The measured subsets above do not establish the following results:

- Exact native/portable pixels, including fonts, antialiasing, sprites, decoration order, faint/contrast rules, composition clipping, lock glyphs, and cursor overlap.
- Real OS IME placement, focus transitions, selection gestures, accessibility registration, clipboard integration, and surface recovery.
- New GPU Kitty composition across every format, source crop, placement tie, alpha value, animation, resize, and scrollback transition.
- Linux Vulkan driver breadth, Metal, DX12, GLES, software adapters, Windows native toolchain support, and WebAssembly.
- Real device resets, GPU hangs, out-of-memory behavior, stale cross-process resources, and compositor teardown races.
- Long-session cache steady state, actual allocator residency, transient memory peaks, and multi-view image-heavy throughput.
- End-to-end input-to-present latency, display pacing, power use, hidden-session CPU use, and scanout.
- Arbitrary shader cost, exhaustive full-damage behavior, and all host-background sampling configurations. The transparent effect fixture above covers only its stated chain.
- Real host scheduling of hidden synchronized-output deadlines, cursor animation/activity under live input, and native EGL context-loss recovery.

## Migration criteria

1. Define the supported appearance, input, image, and platform profile before changing the default backend.
2. Accept each required P0 mechanism with focused behavior checks; do not treat source implementation as completed runtime parity.
3. Match font files, pixel size, native measured cells, baseline, DPI, theme, and padding before comparing images.
4. Keep session input and animation service independent of rendering; supply retained hidden sources at active output-hold deadlines.
5. Check search/selection precedence, composition lifecycle, wide-cell boundaries, cursor activity, and independent view state.
6. Submit plain encodes in the required order, or use `GpuBatch` for shared-pool multi-view updates.
7. Use damage receipts only for preserved textures, and commit them only after submission.
8. Test external target replacement, discarded commands, callback forwarding, fresh-device recovery, and texture-request failure without CPU substitution.
9. Keep raw premultiplied textures/readback separate from normalized straight-alpha screenshots throughout host composition and export.
10. Accept only trusted decoded backgrounds and host WGSL; check complete effect output and reapply host controls after device replacement.
11. Measure a small representative view set on one identified physical GPU with validation separate from timing.
12. Compare sparse text, scrolling, full repaint, Unicode, and changing images with the same source and completion boundary.
13. Record median/p95 latency, CPU time, uploads, accounted allocations, actual driver memory, and all excluded costs.
14. Accept a platform only after its hardware smoke and host integration pass; WGPU compilation alone is insufficient.

The focused acceptance above ran existing composition, appearance, search, synchronized-output, cursor, background, effect, image, and recovery checks. [P16–P23]

GPU image checks are explicitly ignored hardware tests. A normal test run does not execute them without the ignored-test filter. [P23]

Existing scene, shaping, texture-consumer, presentation-format, and retained-output checks cover additional subsets. They do not establish complete native parity. [V1]

`gpu_portability` provides a bounded hardware smoke with explicit Vulkan, Metal, or DX12 selection. With `render-cpu`, it also checks CPU/GPU transparent output and device replacement. [V2]

`gpu_compare` provides matched-source fixtures and separate readback/direct measurement paths. Its hidden cursor fixture does not establish cursor, composition, or search parity. [V3]

For focused checks, use the repository's pinned offline environment and exact test filters. Do not run a full benchmark merely to approve this document.

These additional commands identify available checks; only results explicitly recorded above were measured:

```sh
cargo test --release --offline --no-default-features --features render-cpu,render-gpu,native-offscreen,vulkan-interop --lib render_core::scene::tests::
cargo test --release --offline --no-default-features --features render-cpu,render-gpu,native-offscreen,vulkan-interop --lib wgpu_renderer::tests::
cargo test --release --offline --no-default-features --features render-cpu,render-gpu --lib render_core::shaping::tests::
cargo test --release --offline --no-default-features --features render-cpu --lib render_core::text_raster::tests::
cargo run --release --offline --no-default-features --features render-cpu,render-gpu --example gpu_portability -- --backend vulkan
cargo test --release --offline --no-default-features --features render-cpu,render-gpu,native-offscreen,vulkan-interop --lib wgpu_renderer::images::tests:: -- --ignored
```

On supported hosts, replace `vulkan` with `metal` or `dx12` for the hardware smoke. Use each host's required native toolchain and fonts.

## Source index

Repository links refer to the inspected worktree. Symbol names are stable evidence points when concurrent changes move line numbers.

- **N1:** [`build.rs`](../crates/native/libghostty-vt-sys/build.rs), `GHOSTTY_COMMIT`; [`native/source.rs`](../crates/native/libghostty-vt-sys/native/source.rs), `extract_source`/`verify_archive`; [`native/build.rs`](../crates/native/libghostty-vt-sys/native/build.rs), platform/toolchain checks.
- **N2:** [`offscreen/renderer.rs`](../crates/native/libghostty-vt/src/offscreen/renderer.rs), renderer API, `cursor_phase`, `render`, `replace`, `next_deadline`; [`offscreen/options.rs`](../crates/native/libghostty-vt/src/offscreen/options.rs), font/color/appearance contracts.
- **N3:** [`bridge/context.zig`](../crates/native/libghostty-vt-sys/native/bridge/context.zig), `initialize`/`createGrid`; [`bridge/render.zig`](../crates/native/libghostty-vt-sys/native/bridge/render.zig), appearance/preedit/search/dirty-generation rendering; [`native/build/renderer.rs`](../crates/native/libghostty-vt-sys/native/build/renderer.rs), canonical capture and animation adaptation.
- **N4:** [`runtime/session/render.rs`](../src/runtime/session/render.rs), native session forwarding and font/resize helpers; [`runtime/session/view/gpu.rs`](../src/runtime/session/view/gpu.rs), independent observer forwarding.
- **N5:** [`offscreen/frame.rs`](../crates/native/libghostty-vt/src/offscreen/frame.rs), texture/pixel/fence contracts; [`offscreen/host.rs`](../crates/native/libghostty-vt/src/offscreen/host.rs), EGL host and device generation.
- **N6:** [`offscreen/dmabuf.rs`](../crates/native/libghostty-vt/src/offscreen/dmabuf.rs), bounded export leases, readiness and backpressure.
- **P1:** [`graphics/wgpu_renderer.rs`](../src/graphics/wgpu_renderer.rs), `GpuRenderer`, hold gating, target validation, GPU image draw order, premultiplied clear, effects, and presentation damage.
- **P2:** [`graphics/render_core/scene.rs`](../src/graphics/render_core/scene.rs), `capture`, `build_row`, dirty rows, selection/cursor/decorations.
- **P3:** [`model/frame.rs`](../src/model/frame.rs), frame metadata and display-color contract; [`terminal/vt/render.rs`](../src/terminal/vt/render.rs), native-to-frame style conversion.
- **P4:** [`graphics/render_core/options.rs`](../src/graphics/render_core/options.rs), portable controls/limits; [`graphics/render_core/shaping.rs`](../src/graphics/render_core/shaping.rs), font database, anchored shaping, raster/cache behavior; [`graphics/wgpu_renderer/resources.rs`](../src/graphics/wgpu_renderer/resources.rs), atlas sharing, pipelines, loss callbacks, device hint.
- **P5:** [`graphics/render_core/source.rs`](../src/graphics/render_core/source.rs), source/image/search/hold contracts and live-versus-detached cursor activity; [`graphics/render_core/images.rs`](../src/graphics/render_core/images.rs) and [`graphics/render_core/images/sampling.rs`](../src/graphics/render_core/images/sampling.rs), CPU-renderer image layers, validation and sampling.
- **P6:** [`graphics/render_core/grid.rs`](../src/graphics/render_core/grid.rs), supported sprite adapter and coverage rectangles.
- **P7:** [`graphics/wgpu_renderer/batch.rs`](../src/graphics/wgpu_renderer/batch.rs), atlas-pinned multi-view submission, failure and drop behavior.
- **P8:** [`graphics/wgpu_renderer/damage.rs`](../src/graphics/wgpu_renderer/damage.rs), persistent target/receipt/damage baseline; [`graphics/wgpu_renderer/present.rs`](../src/graphics/wgpu_renderer/present.rs), copies/scissored draws; [`graphics/wgpu_renderer/shaders/present.wgsl`](../src/graphics/wgpu_renderer/shaders/present.wgsl), sRGB transfer conversion.
- **P9:** [`graphics/wgpu_renderer/managed.rs`](../src/graphics/wgpu_renderer/managed.rs), visibility states, lazy allocation, inactive eviction, pressure, batched rendering.
- **P15:** [`graphics/wgpu_renderer/budget.rs`](../src/graphics/wgpu_renderer/budget.rs), `GpuMemoryUsage`, local/shared `memory_usage`, cache trimming, and raster-epoch invalidation.
- **P16:** [`graphics/render_core/ime.rs`](../src/graphics/render_core/ime.rs), width-aware preedit cells, clipping/run boundaries, dirty rows, `ImeRect`, CPU/GPU anchor methods.
- **P17:** [`graphics/render_core/search.rs`](../src/graphics/render_core/search.rs), native search capture, viewport/wide-tail clipping, ordinary/active match classes and dirty rows.
- **P18:** [`graphics/render_core/sync.rs`](../src/graphics/render_core/sync.rs), native epochs, one-second deadline, live mode reset, detached-frame release and source identity.
- **P19:** [`graphics/render_core/cursor.rs`](../src/graphics/render_core/cursor.rs), focus/visibility controls, 600 ms clock, activity reset, sprite geometry, lock glyph and colors.
- **P20:** [`graphics/render_core/appearance.rs`](../src/graphics/render_core/appearance.rs), `Appearance`, `CellColor`, faint recovery, highlight precedence, alpha and contrast.
- **P21:** [`graphics/render_core/background.rs`](../src/graphics/render_core/background.rs), trusted straight-RGBA image input, fit/position/repeat, cached premultiplied viewport painting.
- **P22:** [`graphics/wgpu_renderer/effects.rs`](../src/graphics/wgpu_renderer/effects.rs) and [`graphics/wgpu_renderer/shaders/effects.wgsl`](../src/graphics/wgpu_renderer/shaders/effects.wgsl), trusted WGSL chain, validation, host uniforms, scratch targets, complete-scene repaint.
- **P23:** [`graphics/wgpu_renderer/images.rs`](../src/graphics/wgpu_renderer/images.rs) and [`graphics/wgpu_renderer/shaders/images.wgsl`](../src/graphics/wgpu_renderer/shaders/images.wgsl), native-resource texture cache, RGB expansion, placement geometry, dirty-span snapshots and linear-alpha composition.
- **P10:** [`graphics/rendering.rs`](../src/graphics/rendering.rs), selection/fallback and texture policy; [`graphics/rendering/portable.rs`](../src/graphics/rendering/portable.rs), capture, rebind and portable leases.
- **P11:** [`graphics/wgpu_renderer/readback.rs`](../src/graphics/wgpu_renderer/readback.rs), explicit reusable blocking staging/readback.
- **P12:** [`graphics/rendering/image.rs`](../src/graphics/rendering/image.rs), origin/channel/alpha normalization and PNG output.
- **P13:** [`Cargo.toml`](../Cargo.toml), `session`, `render-cpu`, `render-gpu`, `native-offscreen`, and native dependency graph.
- **P14:** [`runtime/session/input.rs`](../src/runtime/session/input.rs), composition/paste/focus; [`runtime/session/input/keyboard.rs`](../src/runtime/session/input/keyboard.rs), composing and commit encoding; [`runtime/session/input/mouse.rs`](../src/runtime/session/input/mouse.rs), protocol/motion queries; [`runtime/session/input/gesture.rs`](../src/runtime/session/input/gesture.rs), native selection gestures; [`runtime/session/view.rs`](../src/runtime/session/view.rs), observer state; [`README.md`](../README.md), host/security/accessibility contracts.
- **U1:** Pinned upstream [`renderer/generic.zig`](https://github.com/ghostty-org/ghostty/blob/58deb5fb92503433c9da25047f9e7932b0ef1a2c/src/renderer/generic.zig), `DerivedConfig`, `animationWake`, selected-cell precedence, faint alpha, underline ordering, links and preedit.
- **U2:** Pinned upstream [`renderer/cursor.zig`](https://github.com/ghostty-org/ghostty/blob/58deb5fb92503433c9da25047f9e7932b0ef1a2c/src/renderer/cursor.zig), cursor priority, password lock, focus, blink and preedit.
- **U3:** Pinned upstream [`cell_text.v.glsl`](https://github.com/ghostty-org/ghostty/blob/58deb5fb92503433c9da25047f9e7932b0ef1a2c/src/renderer/shaders/glsl/cell_text.v.glsl), linear colors, minimum contrast and cursor foreground.
- **X1:** [`render-interop/src/vulkan.rs`](../crates/native/render-interop/src/vulkan.rs), same-device/import restrictions; [`native.rs`](../crates/native/render-interop/src/native.rs), exportable allocations and explicit sync.
- **V1:** [`graphics/wgpu_renderer/tests.rs`](../src/graphics/wgpu_renderer/tests.rs), [`graphics/render_core/scene_tests.rs`](../src/graphics/render_core/scene_tests.rs), [`graphics/render_core/shaping_tests.rs`](../src/graphics/render_core/shaping_tests.rs), [`graphics/render_core/images/tests.rs`](../src/graphics/render_core/images/tests.rs), [`graphics/render_core/grid/tests.rs`](../src/graphics/render_core/grid/tests.rs). These cover portable behavior, not complete native feature parity.
- **V2:** [`gpu_portability/main.rs`](../examples/gpu_portability/main.rs), selected hardware backend, opaque/transparent pixels, Unicode/decorations, retained/fresh output, cache trimming, external targets, presentation formats, optional CPU comparison and recovery.
- **V3:** [`gpu_compare/workload.rs`](../examples/gpu_compare/workload.rs), fixture and marker; [`direct.rs`](../examples/gpu_compare/direct.rs), independent view targets; [`report.rs`](../examples/gpu_compare/report.rs), CPU/completion/fidelity statistics.
