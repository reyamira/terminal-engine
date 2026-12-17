use super::staging::replace;
use std::path::Path;

pub(super) fn adapt(stage: &Path) {
    replace(
        stage,
        "src/renderer/OpenGL.zig",
        "    const context = egl.Context.create(display, device.config, null, &.{",
        "    const context = egl.Context.create(display, device.config, @import(\"../gizmo_runtime.zig\").share_context, &.{",
    );
    replace(
        stage,
        "src/renderer/opengl/Device.zig",
        "    try egl.load();",
        "    try @import(\"../../gizmo_runtime.zig\").loadEgl();",
    );
    replace(
        stage,
        "src/renderer/OpenGL.zig",
        "    try self.device.display.makeCurrent(null, null, self.egl_context);",
        "    try egl.bindApi(egl.c.EGL_OPENGL_API);\n    try self.device.display.makeCurrent(null, null, self.egl_context);",
    );
    replace(
        stage,
        "src/renderer/OpenGL.zig",
        "    dmabuf: Dmabuf,",
        "    dmabuf: Dmabuf,\n    texture: struct { id: u32, width: u32, height: u32, fence: gl.c.GLsync },",
    );
    replace(
        stage,
        "src/renderer/OpenGL.zig",
        "            .dmabuf => |v| v.deinit(),",
        "            .texture => |v| { if (!gl.glad.abandon) gl.glad.context.DeleteSync.?(v.fence); },\n            .dmabuf => |v| v.deinit(),",
    );
    replace(
        stage,
        "src/renderer/OpenGL.zig",
        "    // We only export DMABUFs when the apprt can present them.",
        "    if (@import(\"../gizmo_runtime.zig\").shared_snapshot) {\n        const fence = gl.glad.context.FenceSync.?(gl.c.GL_SYNC_GPU_COMMANDS_COMPLETE, 0) orelse return error.FenceFailed;\n        gl.glad.context.Flush.?();\n        return .{ .texture = .{ .id = target.texture.id, .width = @intCast(target.width), .height = @intCast(target.height), .fence = fence } };\n    }\n    // We only export DMABUFs when the apprt can present them.",
    );
    // The texture export inserts a producer fence and flushes its commands.
    // Keep leases asynchronous instead of using upstream's blocking finish.
    replace(
        stage,
        "src/renderer/opengl/Frame.zig",
        "    gl.finish();",
        "    if (!@import(\"../../gizmo_runtime.zig\").shared_snapshot) gl.finish();",
    );
    // The pinned pipeline cleans up all three objects on initialization
    // failure, but only its program on success. Release the VAO and FBO
    // while their owning context is still current, even on shader reload.
    replace(
        stage,
        "src/renderer/opengl/Pipeline.zig",
        "    self.program.destroy();",
        "    self.vao.destroy();\n    self.fbo.destroy();\n    self.program.destroy();",
    );
    // EGL supplies getProcAddress, so Glad never owns a dlopen handle. Its
    // generated context must start/reset to zero before loader teardown.
    replace(
        stage,
        "pkg/opengl/glad.zig",
        "pub threadlocal var context: Context = undefined;",
        "pub threadlocal var context: Context = std.mem.zeroes(Context);",
    );
    replace(
        stage,
        "pkg/opengl/glad.zig",
        "    context = undefined;",
        "    context = std.mem.zeroes(Context);",
    );
    // Lost contexts cannot execute GL deletion. Destroying the EGL contexts
    // releases their names; still run the renderer's ordinary CPU cleanup.
    replace(
        stage,
        "pkg/opengl/glad.zig",
        "pub threadlocal var context:",
        "pub threadlocal var abandon: bool = false;\npub threadlocal var loss: ?*std.atomic.Value(u32) = null;\npub threadlocal var context:",
    );
    replace(
        stage,
        "pkg/opengl/glad.zig",
        "pub fn load(getProcAddress: anytype) !c_int {",
        "pub fn load(getProcAddress: anytype) !c_int {\n    abandon = false;\n    loss = null;",
    );
    replace(
        stage,
        "pkg/opengl/glad.zig",
        "    c.gladLoaderUnloadGLContext(&context);",
        "    c.gladLoaderUnloadGLContext(&context);\n    loss = null;",
    );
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
        replace(
            stage,
            &format!("pkg/opengl/{file}"),
            call,
            &call.replacen("    ", "    if (!glad.abandon) ", 1),
        );
    }
    for (file, signature) in [
        ("Framebuffer.zig", "    pub fn unbind(self: Binding) void {"),
        ("Buffer.zig", "    pub fn unbind(b: Binding) void {"),
        ("Program.zig", "    pub fn unbind(_: Binding) void {"),
        ("Texture.zig", "    pub fn unbind(b: *const Binding) void {"),
        ("VertexArray.zig", "    pub fn unbind(self: Binding) void {"),
    ] {
        replace(
            stage,
            &format!("pkg/opengl/{file}"),
            signature,
            &format!("{signature}\n        if (glad.abandon) return;"),
        );
    }
    // The adapter owns checked, retryable EGL context destruction.
    replace(
        stage,
        "src/renderer/OpenGL.zig",
        "    self.device.display.releaseCurrent();\n    self.egl_context.destroy(self.device.display) catch {};",
        "",
    );
    replace(
        stage,
        "pkg/opengl/errors.zig",
        "    OutOfMemory,",
        "    OutOfMemory,\n    ContextLost,",
    );
    replace(
        stage,
        "pkg/opengl/errors.zig",
        "        c.GL_OUT_OF_MEMORY => Error.OutOfMemory,",
        "        c.GL_OUT_OF_MEMORY => Error.OutOfMemory,\n        0x0507 => lost: {\n            if (glad.loss) |loss| loss.store(2, .release);\n            glad.abandon = true;\n            break :lost Error.ContextLost;\n        },",
    );
}
