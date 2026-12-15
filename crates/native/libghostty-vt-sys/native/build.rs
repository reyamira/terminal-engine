use std::{env, fs, path::{Path, PathBuf}, process::Command};

#[path = "source.rs"]
mod pinned_source;

fn replace(stage: &Path, path: &str, old: &str, new: &str) {
    let path = stage.join(path);
    let source = fs::read_to_string(&path).expect("read pinned native source");
    assert_eq!(source.matches(old).count(), 1, "native adapter no longer matches {}", path.display());
    fs::write(path, source.replacen(old, new, 1)).expect("adapt private staged source");
}

pub fn stage_source(out: &Path, stage: &Path) {
    pinned_source::extract_source(out, stage);
    if !cfg!(feature = "osc-context") { return; }
    // VT 1.1.0 recognizes OSC 3008 but drops it at stream dispatch. Use
    // Ghostty's bounded extension callback for terminals opting into capture.
    // Leave the standalone OSC parser and terminals without capture unchanged.
    replace(stage, "src/terminal/osc.zig", "    unknown_max_bytes: usize,",
        "    unknown_max_bytes: usize,\n    forward_context: bool = false,");
    replace(stage, "src/terminal/c/terminal.zig",
        "            wrapper.stream.parser.osc_parser.unknown_max_bytes = max_bytes;",
        "            wrapper.stream.parser.osc_parser.unknown_max_bytes = max_bytes;\n            wrapper.stream.parser.osc_parser.forward_context = max_bytes != 0;");
    replace(stage, "src/terminal/osc.zig",
        "                '8' => self.state = .@\"3008\",",
        "                '8' => if (self.forward_context) self.unknownOrInvalid(c) else { self.state = .@\"3008\"; },");
}

pub fn build() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("native");
    for name in ["ZIG", "GHOSTTY_SOURCE_DIR", "GHOSTTY_SOURCE_ARCHIVE", "GHOSTTY_ZIG_SYSTEM_DIR"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let host = env::var("HOST").unwrap();
    assert!(host == "x86_64-unknown-linux-gnu" && env::var("TARGET").unwrap() == host,
        "offscreen experiment supports native x86_64 Linux GNU only");
    assert!(env::var_os("CARGO_FEATURE_LINK_DYNAMIC").is_none(), "offscreen selects its private VT+renderer library; do not also set link-dynamic");
    let zig = env::var_os("ZIG").unwrap_or_else(|| "zig".into());
    let version = pinned_source::run(Command::new(&zig).arg("version"));
    assert!(String::from_utf8_lossy(&version).trim().starts_with("0.17."), "offscreen requires Zig 0.17.x");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let stage = out.join("ghostty-gpu-source");
    stage_source(&out, &stage);
    fs::copy(root.join("build.zig"), stage.join("build.zig")).unwrap();
    fs::copy(root.join("runtime.zig"), stage.join("src/gizmo_runtime.zig")).unwrap();
    fs::copy(root.join("bridge.zig"), stage.join("src/gizmo_gpu.zig")).unwrap();
    let bridge = stage.join("src/gizmo_gpu");
    fs::create_dir_all(&bridge).unwrap();
    for name in ["device.zig", "context.zig", "render.zig", "presentation.zig", "dmabuf.zig"] {
        fs::copy(root.join("bridge").join(name), bridge.join(name)).unwrap();
    }
    fs::copy(root.join("dmabuf.c"), stage.join("src/gizmo_dmabuf.c")).unwrap();
    fs::copy(root.join("snapshot.zig"), stage.join("src/gizmo_snapshot.zig")).unwrap();
    replace(&stage, "src/terminal/c/terminal.zig", "    effects: Effects = .{},", "    effects: Effects = .{},\n    gpu_hold_epoch: u64 = 0,\n    gpu_hold_start: ?std.Io.Timestamp = null,\n    gpu_hold_clock_failed: bool = false,");
    replace(&stage, "src/terminal/c/terminal.zig", "        const func = wrapper.effects.render_hold orelse return;", "        wrapper.gpu_hold_clock_failed = false;\n        if (held) {\n            wrapper.gpu_hold_epoch +%= 1;\n            if (@import(\"../../gizmo_runtime.zig\").monotonic()) |stamp| {\n                wrapper.gpu_hold_start = stamp;\n            } else |_| {\n                wrapper.gpu_hold_start = null;\n                wrapper.gpu_hold_clock_failed = true;\n            }\n        } else wrapper.gpu_hold_start = null;\n        const func = wrapper.effects.render_hold orelse return;");
    replace(&stage, "src/terminal/c/render.zig", "const RenderStateWrapper = struct {", "pub const RenderStateWrapper = struct {");
    replace(&stage, "src/terminal/c/render.zig", "    state: renderpkg.RenderState = .empty,", "    state: renderpkg.RenderState = .empty,\n    generations: std.ArrayList(u64) = .empty,\n    saved: std.ArrayList(bool) = .empty,\n    revision: u64 = 0,\n    full_generation: u64 = 0,");
    replace(&stage, "src/terminal/c/render.zig", "    state.state.deinit(alloc);", "    state.generations.deinit(alloc);\n    state.saved.deinit(alloc);\n    state.state.deinit(alloc);");
    replace(&stage, "src/terminal/c/render.zig", "    state.state.update(state.alloc, t) catch return .out_of_memory;", "    @import(\"../../gizmo_snapshot.zig\").update(state, t) catch return .out_of_memory;");
    replace(&stage, "src/terminal/c/render.zig", "    state.state.beginUpdate(state.alloc, t) catch return .out_of_memory;", "    @import(\"../../gizmo_snapshot.zig\").update(state, t) catch return .out_of_memory;");
    // GPU highlight arrays are swapped into the canonical capture only for
    // the update. Allocate their storage directly from the renderer allocator,
    // never from canonical row arenas (which can reset between GPU frames).
    replace(&stage, "src/terminal/render.zig",
        "                    var arena = row_arena.promote(alloc);\n                    defer row_arena.* = arena.state;\n                    const arena_alloc = arena.allocator();",
        "                    const shared = @import(\"../gizmo_runtime.zig\").shared_snapshot;\n                    var arena = if (shared) std.heap.ArenaAllocator.init(alloc) else row_arena.promote(alloc);\n                    defer { if (!shared) row_arena.* = arena.state; }\n                    const arena_alloc = if (shared) alloc else arena.allocator();");
    // The adapter borrows the canonical native capture. Upstream still owns
    // all shaping, colors, selection, images, and cell rebuilding.
    replace(&stage, "src/renderer/generic.zig", "                try self.terminal_state.beginUpdate(", "                if (!@import(\"../gizmo_runtime.zig\").shared_snapshot) try self.terminal_state.beginUpdate(");
    replace(&stage, "src/renderer/generic.zig", "            self.terminal_state.endUpdate();", "            if (!@import(\"../gizmo_runtime.zig\").shared_snapshot) self.terminal_state.endUpdate();");
    replace(&stage, "src/renderer/generic.zig", "            if (self.terminal_state_frame_count >= max_terminal_state_frame_count) {", "            if (!@import(\"../gizmo_runtime.zig\").shared_snapshot and self.terminal_state_frame_count >= max_terminal_state_frame_count) {");
    for name in ["raw", "cells", "dirty", "selection", "highlights"] {
        replace(&stage, "src/renderer/generic.zig",
            &format!("const row_{} = row_data.items(.{});", match name { "raw" => "raws", "dirty" => "dirty", other => other }, name),
            &format!("const row_{} = row_data.items(.{})[state.viewportStart()..];", match name { "raw" => "raws", "dirty" => "dirty", other => other }, name));
    }
    replace(&stage, "src/renderer/generic.zig", "                if (state.terminal.modes.get(.synchronized_output)) {", "                if (!@import(\"../gizmo_runtime.zig\").shared_snapshot and state.terminal.modes.get(.synchronized_output)) {");
    replace(&stage, "src/renderer/OpenGL.zig", "    const context = egl.Context.create(display, device.config, null, &.{", "    const context = egl.Context.create(display, device.config, @import(\"../gizmo_runtime.zig\").share_context, &.{");
    replace(&stage, "src/renderer/opengl/Device.zig", "    try egl.load();", "    try @import(\"../../gizmo_runtime.zig\").loadEgl();");
    replace(&stage, "src/renderer/OpenGL.zig", "    try self.device.display.makeCurrent(null, null, self.egl_context);", "    try egl.bindApi(egl.c.EGL_OPENGL_API);\n    try self.device.display.makeCurrent(null, null, self.egl_context);");
    replace(&stage, "src/renderer/OpenGL.zig", "    dmabuf: Dmabuf,", "    dmabuf: Dmabuf,\n    texture: struct { id: u32, width: u32, height: u32, fence: gl.c.GLsync },");
    replace(&stage, "src/renderer/OpenGL.zig", "            .dmabuf => |v| v.deinit(),", "            .texture => |v| { if (!gl.glad.abandon) gl.glad.context.DeleteSync.?(v.fence); },\n            .dmabuf => |v| v.deinit(),");
    replace(&stage, "src/renderer/OpenGL.zig", "    // We only export DMABUFs when the apprt can present them.", "    if (@import(\"../gizmo_runtime.zig\").shared_snapshot) {\n        const fence = gl.glad.context.FenceSync.?(gl.c.GL_SYNC_GPU_COMMANDS_COMPLETE, 0) orelse return error.FenceFailed;\n        gl.glad.context.Flush.?();\n        return .{ .texture = .{ .id = target.texture.id, .width = @intCast(target.width), .height = @intCast(target.height), .fence = fence } };\n    }\n    // We only export DMABUFs when the apprt can present them.");
    // The texture export inserts a producer fence and flushes its commands.
    // Keep leases asynchronous instead of using upstream's blocking finish.
    replace(&stage, "src/renderer/opengl/Frame.zig", "    gl.finish();", "    if (!@import(\"../../gizmo_runtime.zig\").shared_snapshot) gl.finish();");
    // Replace app-global I/O with a scoped context, not Ghostty app initialization.
    fs::write(stage.join("src/global.zig"), "const rt = @import(\"gizmo_runtime.zig\");\npub const io = rt.io;\npub const xev = rt.xev;\n").unwrap();
    replace(&stage, "src/apprt.zig", "pub const surface = @import(\"apprt/surface.zig\");", "pub const surface = @import(\"gizmo_runtime.zig\").surface;");
    replace(&stage, "src/apprt.zig", ".lib => embedded,", ".lib => @import(\"gizmo_runtime.zig\"),");
    replace(&stage, "src/renderer.zig", "pub const Thread = @import(\"renderer/Thread.zig\");", "pub const Thread = @import(\"gizmo_runtime.zig\").Thread;");
    // EGL supplies getProcAddress, so Glad never owns a dlopen handle. Its
    // generated context must start/reset to zero before loader teardown.
    replace(&stage, "pkg/opengl/glad.zig", "pub threadlocal var context: Context = undefined;", "pub threadlocal var context: Context = std.mem.zeroes(Context);");
    replace(&stage, "pkg/opengl/glad.zig", "    context = undefined;", "    context = std.mem.zeroes(Context);");
    // Lost contexts cannot execute GL deletion. Destroying the EGL contexts
    // releases their names; still run the renderer's ordinary CPU cleanup.
    replace(&stage, "pkg/opengl/glad.zig", "pub threadlocal var context:", "pub threadlocal var abandon: bool = false;\npub threadlocal var loss: ?*std.atomic.Value(u32) = null;\npub threadlocal var context:");
    replace(&stage, "pkg/opengl/glad.zig", "pub fn load(getProcAddress: anytype) !c_int {", "pub fn load(getProcAddress: anytype) !c_int {\n    abandon = false;\n    loss = null;");
    replace(&stage, "pkg/opengl/glad.zig", "    c.gladLoaderUnloadGLContext(&context);", "    c.gladLoaderUnloadGLContext(&context);\n    loss = null;");
    for (file, call) in [
        ("Buffer.zig", "    glad.context.DeleteBuffers"),
        ("Framebuffer.zig", "    glad.context.DeleteFramebuffers"),
        ("Program.zig", "    glad.context.DeleteProgram"),
        ("Renderbuffer.zig", "    glad.context.DeleteRenderbuffers"),
        ("Sampler.zig", "    glad.context.DeleteSamplers"),
        ("Shader.zig", "    glad.context.DeleteShader"),
        ("Texture.zig", "    glad.context.DeleteTextures"),
        ("VertexArray.zig", "    glad.context.DeleteVertexArrays"),
    ] {
        replace(&stage, &format!("pkg/opengl/{file}"), call, &call.replacen("    ", "    if (!glad.abandon) ", 1));
    }
    for (file, signature) in [
        ("Framebuffer.zig", "    pub fn unbind(self: Binding) void {"),
        ("Buffer.zig", "    pub fn unbind(b: Binding) void {"),
        ("Program.zig", "    pub fn unbind(_: Binding) void {"),
        ("Texture.zig", "    pub fn unbind(b: *const Binding) void {"),
        ("VertexArray.zig", "    pub fn unbind(self: Binding) void {"),
    ] {
        replace(&stage, &format!("pkg/opengl/{file}"), signature, &format!("{signature}\n        if (glad.abandon) return;"));
    }
    // The adapter owns checked, retryable EGL context destruction.
    replace(&stage, "src/renderer/OpenGL.zig", "    self.device.display.releaseCurrent();\n    self.egl_context.destroy(self.device.display) catch {};", "");
    replace(&stage, "pkg/opengl/errors.zig", "    OutOfMemory,", "    OutOfMemory,\n    ContextLost,");
    replace(&stage, "pkg/opengl/errors.zig", "        c.GL_OUT_OF_MEMORY => Error.OutOfMemory,", "        c.GL_OUT_OF_MEMORY => Error.OutOfMemory,\n        0x0507 => lost: {\n            if (glad.loss) |loss| loss.store(2, .release);\n            glad.abandon = true;\n            break :lost Error.ContextLost;\n        },");
    // The caller is the sole animation clock. Rendering must not advance its VT.
    let path = stage.join("src/renderer/generic.zig");
    let source = fs::read_to_string(&path).unwrap();
    let start = source.find("                self.kitty_animation_next_ms = next: {").expect("pinned animation block");
    let end = start + source[start..].find("\n                };").expect("animation block end") + "\n                };".len();
    fs::write(path, format!("{}                self.kitty_animation_next_ms = null; // Caller owns animation ticks.{}", &source[..start], &source[end..])).unwrap();
    let path = stage.join("src/lib_vt.zig");
    let mut source = fs::read_to_string(&path).unwrap();
    source.push_str("\ncomptime { _ = @import(\"gizmo_gpu.zig\"); }\n");
    fs::write(path, source).unwrap();
    let prefix = out.join("gpu-native");
    let mut build = Command::new(zig);
    build.current_dir(&stage).args([
        "build", "-Doptimize=safe", "-Demit-lib-vt=true", "-Demit-exe=false", "-Dapp-runtime=none",
        "-Dversion-string=1.4.1-dev", "-Dlib-version-string=1.1.0", "-fsys=freetype", "-fsys=harfbuzz", "-fsys=fontconfig",
    ]).arg("--prefix").arg(&prefix).arg("--cache-dir").arg(out.join("gpu-zig-cache"))
        .env("ZIG_GLOBAL_CACHE_DIR", out.join("gpu-zig-global-cache"));
    if let Some(dir) = env::var_os("GHOSTTY_ZIG_SYSTEM_DIR") {
        let dir = PathBuf::from(dir);
        assert!(dir.is_dir(), "GHOSTTY_ZIG_SYSTEM_DIR must name an existing directory");
        // --system also switches library integrations to system mode. The
        // renderer links these two pinned artifacts directly, not via pkg-config.
        build.arg("--system").arg(dir).args(["-fno-sys=oniguruma", "-fno-sys=spirv-cross"]);
    }
    pinned_source::run(&mut build);
    println!("cargo:rustc-link-search=native={}", prefix.join("lib").display());
    println!("cargo:rustc-link-lib=dylib=ghostty-vt");
    println!("cargo:rustc-env=LIBGHOSTTY_VT_SYS_INCLUDE_DIR={}", stage.join("include").display());
}
