//! Synchronous, thread-affine VT snapshot borrowing and EGL texture leases.
const std = @import("std");
const font = @import("font/main.zig");
const renderer = @import("renderer.zig");
const terminal_c = @import("terminal/c/terminal.zig");
const render_c = @import("terminal/c/render.zig");
const config = @import("config.zig");
const runtime = @import("gizmo_runtime.zig");
const gl = @import("opengl");
const alloc = std.heap.page_allocator;

const Pixels = extern struct { data: ?[*]const u8 = null, len: usize = 0, width: u32 = 0, height: u32 = 0 };
const Metrics = extern struct { width: u32, height: u32 };
const Appearance = extern struct {
    background_opacity: f64, cursor_opacity: f64, minimum_contrast: f32, background_opacity_cells: u32,
    selection_foreground: u32, selection_background: u32, search_foreground: u32, search_background: u32,
    search_selected_foreground: u32, search_selected_background: u32,
};
const ImeRect = extern struct { x: u32 = 0, y: u32 = 0, width: u32 = 0, height: u32 = 0 };
const Frame = extern struct {
    texture: u32 = 0, width: u32 = 0, height: u32 = 0, format: u32 = gl.c.GL_SRGB8_ALPHA8,
    generation: u64 = 0, device: u64 = 0, context: u64 = 0,
};
const Dmabuf = extern struct {
    fd: c_int = -1, width: u32 = 0, height: u32 = 0, stride: u32 = 0,
    offset: u32 = 0, fourcc: u32 = 0, modifier: u64 = 0, fence: c_int = -1,
};
const ExportStats = extern struct {
    allocations: u64 = 0, reuses: u64 = 0, submissions: u64 = 0,
    allocated_bytes: u64 = 0, peak_bytes: u64 = 0, reuse_polls: u64 = 0,
};
extern fn gizmo_dmabuf_pool_new(node: [*:0]const u8, count: u32, budget: u64, out: *?*anyopaque) c_int;
extern fn gizmo_dmabuf_pool_copy(pool: *anyopaque, index: u32, idle: [*]const u8, source: u32, width: u32, height: u32, out: *Dmabuf) c_int;
extern fn gizmo_dmabuf_pool_stats(pool: *anyopaque, out: *ExportStats) void;
extern fn gizmo_dmabuf_pool_free(pool: *anyopaque, lost: c_int) void;
extern fn gizmo_dmabuf_error() [*:0]const u8;
const Stats = extern struct {
    requests: u64 = 0, updates: u64 = 0, draws: u64 = 0, skipped: u64 = 0,
    dirty_rows: u64 = 0, full_updates: u64 = 0, readbacks: u64 = 0,
    leases: u64 = 0, releases: u64 = 0, producer_fences: u64 = 0,
    consumer_fences: u64 = 0, waits: u64 = 0, failures: u64 = 0,
};
const DisplayOwner = struct { display: *gl.egl.Display, refs: usize = 1, owned: bool };
const SharedDevice = struct {
    gpu: *renderer.Device, refs: usize, id: u64, group: u64,
    external_context: ?*gl.egl.Context, owner: *DisplayOwner,
    members: std.ArrayList(*gl.egl.Context) = .empty,
    loss: std.atomic.Value(u32) = .init(0), next: ?*SharedDevice = null,
};
const DeviceState = extern struct { group: u64, generation: u64, loss: u32, external: u32 };
var device_lock = std.atomic.Value(bool).init(false);
var devices: ?*SharedDevice = null;
var next_identity = std.atomic.Value(u64).init(2);
fn lockDevice() void {
    while (device_lock.cmpxchgWeak(false, true, .acquire, .monotonic) != null) std.atomic.spinLoopHint();
}
fn acquireDevice(external: ?*const EglHost, group: u64) !*SharedDevice {
    lockDevice();
    defer device_lock.store(false, .release);
    const key = if (external != null) group else 1;
    // Reject a retired sharing context even if a newer generation is live.
    if (external) |host| {
        var previous = devices;
        while (previous) |d| : (previous = d.next) {
            if (d.group == key and d.gpu.display == host.display and d.loss.load(.acquire) != 0 and
                std.mem.indexOfScalar(*gl.egl.Context, d.members.items, host.context.?) != null)
                return error.ReplacementHostRequired;
        }
    }
    var cursor = devices;
    while (cursor) |d| : (cursor = d.next) {
        if (d.group != key or (d.external_context != null) != (external != null)) continue;
        if (external) |host| {
            if (d.gpu.display != host.display) continue;
            if (d.loss.load(.acquire) != 0 and std.mem.indexOfScalar(*gl.egl.Context, d.members.items, host.context.?) != null)
                return error.ReplacementHostRequired;
        }
        if (d.loss.load(.acquire) == 0) {
            if (external) |host| {
                if (std.mem.indexOfScalar(*gl.egl.Context, d.members.items, host.context.?) == null)
                    try d.members.append(alloc, host.context.?);
            }
            d.refs += 1; return d;
        }
    }
    const d = try alloc.create(SharedDevice);
    errdefer alloc.destroy(d);
    var members: std.ArrayList(*gl.egl.Context) = .empty;
    errdefer members.deinit(alloc);
    if (external) |host| try members.append(alloc, host.context.?);
    const gpu = try renderer.Device.init(alloc, .{ .display = if (external) |host| host.display else null });
    errdefer gpu.deinit(alloc);
    var owner: ?*DisplayOwner = null;
    cursor = devices;
    while (cursor) |old| : (cursor = old.next) {
        if (old.gpu.display == gpu.display) {
            owner = old.owner; owner.?.refs += 1;
            // A caller-imported display must never be terminated by us.
            if (external != null) owner.?.owned = false;
            break;
        }
    }
    if (owner == null) {
        owner = try alloc.create(DisplayOwner);
        owner.?.* = .{ .display = gpu.display, .owned = external == null };
    }
    d.* = .{ .gpu = gpu, .refs = 1, .id = next_identity.fetchAdd(1, .monotonic),
        .group = key, .external_context = if (external) |host| host.context else null,
        .owner = owner.?, .members = members, .next = devices };
    devices = d;
    return d;
}
fn retainDevice(d: *SharedDevice) void {
    lockDevice();
    defer device_lock.store(false, .release);
    d.refs += 1;
}
fn releaseDevice(d: *SharedDevice) !void {
    lockDevice();
    defer device_lock.store(false, .release);
    if (d.refs > 1) { d.refs -= 1; return; }
    if (d.owner.refs == 1 and d.owner.owned) {
        if (gl.egl.c.eglTerminate(d.owner.display) != gl.egl.c.EGL_TRUE)
            return gl.egl.mustError();
    }
    var link = &devices;
    while (link.* != d) link = &link.*.?.next;
    link.* = d.next;
    d.owner.refs -= 1;
    if (d.owner.refs == 0) {
        // Termination was checked before releasing the final reference.
        alloc.destroy(d.owner);
    }
    d.gpu.deinit(alloc);
    d.members.deinit(alloc);
    alloc.destroy(d);
}
fn deviceState(d: *SharedDevice) DeviceState {
    return .{ .group = d.group, .generation = d.id, .loss = d.loss.load(.acquire),
        .external = @intFromBool(d.external_context != null) };
}
fn requireDevice(d: *SharedDevice) !void {
    if (d.loss.load(.acquire) != 0) return error.DeviceGroupLost;
}
fn deviceFailure(d: *SharedDevice, err: anyerror) u32 {
    if (err == error.ContextLost) d.loss.store(2, .release);
    return failure(err);
}
const Reset = *const fn () callconv(.c) gl.c.GLenum;
fn findReset() !?Reset {
    var extensions = try gl.ext.iterator();
    while (try extensions.next()) |name| {
        if (!std.mem.eql(u8, name, "GL_KHR_robustness") and !std.mem.eql(u8, name, "GL_ARB_robustness")) continue;
        const ptr = gl.egl.getProcAddress("glGetGraphicsResetStatus") orelse
            gl.egl.getProcAddress("glGetGraphicsResetStatusARB") orelse return null;
        return @ptrCast(ptr);
    }
    return null;
}
fn checkReset(d: *SharedDevice, reset: ?Reset) !void {
    if (reset) |query| {
        if (query() != 0) { d.loss.store(2, .release); gl.glad.abandon = true; return error.ContextLost; }
    }
    gl.errors.getError() catch |err| {
        if (err == error.ContextLost) { d.loss.store(2, .release); gl.glad.abandon = true; }
        return err;
    };
}
const RenderLimits = extern struct {
    texture: gl.c.GLint = 0, renderbuffer: gl.c.GLint = 0,
    viewport: [2]gl.c.GLint = .{ 0, 0 },
    fn query() !RenderLimits {
        var limits: RenderLimits = .{};
        gl.glad.context.GetIntegerv.?(gl.c.GL_MAX_TEXTURE_SIZE, &limits.texture);
        gl.glad.context.GetIntegerv.?(gl.c.GL_MAX_RENDERBUFFER_SIZE, &limits.renderbuffer);
        gl.glad.context.GetIntegerv.?(gl.c.GL_MAX_VIEWPORT_DIMS, &limits.viewport);
        try gl.errors.getError();
        if (limits.texture <= 0 or limits.renderbuffer <= 0 or limits.viewport[0] <= 0 or limits.viewport[1] <= 0)
            return error.InvalidRenderLimits;
        return limits;
    }
    fn validate(self: RenderLimits, width: u32, height: u32) !void {
        if (width == 0 or height == 0 or width > std.math.maxInt(gl.c.GLsizei) or height > std.math.maxInt(gl.c.GLsizei))
            return error.InvalidSize;
        // Targets use textures, not renderbuffers. Do not impose the unrelated
        // renderbuffer limit on otherwise supported texture-backed frames.
        if (width > @as(u32, @intCast(self.texture)) or height > @as(u32, @intCast(self.texture)) or
            width > @as(u32, @intCast(self.viewport[0])) or height > @as(u32, @intCast(self.viewport[1])))
            return error.RenderSizeExceedsDeviceLimits;
    }
};
const Context = struct {
    io: std.Io.Threaded = .init_single_threaded,
    library: font.Library, discovery: font.Discover, grid: *font.SharedGrid,
    device: *SharedDevice, gpu: renderer.Renderer,
    notifications: runtime.Notifications = .{}, surface: runtime.Surface = .{}, thread: runtime.Thread = .{},
    frame: ?renderer.OpenGL.ExportedFrame = null,
    latest: Frame = .{},
    pixels: []u8 = &.{},
    seen: std.ArrayList(u64) = .empty,
    saved: std.ArrayList(bool) = .empty,
    // While swapped into native rows, shared_snapshot allocates these lists
    // directly from alloc, not the canonical row arenas.
    highlights: std.ArrayList(std.ArrayList(@import("terminal/render.zig").RenderState.Highlight)) = .empty,
    revision: ?u64 = null, full_generation: ?u64 = null,
    local_dirty: bool = true, preedit: ?renderer.State.Preedit = null,
    identity: u64 = 0, generation: u64 = 0,
    blink: bool = true, leased: bool = false, poisoned: bool = false, resources_released: bool = false,
    context_destroyed: bool = false, external_context: ?*gl.egl.Context = null,
    reset: ?Reset = null,
    limits: RenderLimits = .{},
    stats: Stats = .{}, info: [1024:0]u8 = @splat(0),
};
const Host = struct {
    device: *SharedDevice, context: *gl.egl.Context, source_identity: u64,
    target: renderer.OpenGL.Target, source_fbo: gl.Framebuffer,
    pixels: []u8 = &.{}, presentations: u64 = 0, readbacks: u64 = 0,
    resources_released: bool = false, context_destroyed: bool = false,
    reset: ?Reset = null,
};
const ExportPool = struct {
    device: *SharedDevice, context: *gl.egl.Context, native: ?*anyopaque = null,
    context_destroyed: bool = false, source_identity: u64, stats: ExportStats = .{},
};
fn exportEnter(pool: *ExportPool) !void {
    try requireDevice(pool.device);
    try gl.egl.bindApi(gl.egl.c.EGL_OPENGL_API);
    try pool.device.gpu.display.makeCurrent(null, null, pool.context);
    _ = try gl.glad.load(&gl.egl.getProcAddress);
    gl.glad.loss = &pool.device.loss;
}
fn exportExit(pool: *ExportPool) void {
    pool.device.gpu.display.releaseCurrent();
    gl.glad.unload();
}
const EglHost = extern struct { display: ?*gl.egl.Display, context: ?*gl.egl.Context, surface: ?*gl.egl.Surface };
const Current = struct {
    display: gl.egl.c.EGLDisplay, context: gl.egl.c.EGLContext,
    draw: gl.egl.c.EGLSurface, read: gl.egl.c.EGLSurface, api: gl.egl.c.EGLenum,
    fn save() Current { return .{ .display = gl.egl.c.eglGetCurrentDisplay(), .context = gl.egl.c.eglGetCurrentContext(),
        .draw = gl.egl.c.eglGetCurrentSurface(gl.egl.c.EGL_DRAW), .read = gl.egl.c.eglGetCurrentSurface(gl.egl.c.EGL_READ), .api = gl.egl.c.eglQueryAPI() }; }
    fn restore(self: Current) void {
        // A failed context entry can leave a producer current. Release it
        // before switching client APIs when the caller had no context.
        if (self.display == null) {
            if (gl.egl.c.eglGetCurrentDisplay()) |display| {
                if (gl.egl.c.eglMakeCurrent(display, null, null, null) != gl.egl.c.EGL_TRUE)
                    std.log.err("failed to release producer EGL context: {s}", .{@errorName(gl.egl.mustError())});
            }
            _ = gl.egl.c.eglBindAPI(self.api);
            return;
        }
        _ = gl.egl.c.eglBindAPI(self.api);
        if (gl.egl.c.eglMakeCurrent(self.display, self.draw, self.read, self.context) != gl.egl.c.EGL_TRUE)
            std.log.err("failed to restore host EGL context: {s}", .{@errorName(gl.egl.mustError())});
    }
};
threadlocal var last_error: [:0]const u8 = "none";
export fn gizmo_gpu_error() [*:0]const u8 { return last_error.ptr; }
fn failure(err: anyerror) u32 {
    last_error = @errorName(err);
    std.log.err("Ghostty GPU adapter: {s}", .{@errorName(err)});
    return 1;
}
export fn gizmo_gpu_new(family: [*:0]const u8, points: f32, dpi_x: u32, dpi_y: u32, external: ?*const EglHost, group: u64, out: *?*Context, metrics: *Metrics) u32 {
    out.* = null;
    runtime.loadEgl() catch |err| return failure(err);
    const current = Current.save();
    defer current.restore();
    runtime.share_context = if (external) |host| @ptrCast(host.context) else null;
    defer runtime.share_context = null;
    validateFont(std.mem.span(family), points, dpi_x, dpi_y) catch |err| return failure(err);
    const self = alloc.create(Context) catch return 1;
    self.io = .init_single_threaded;
    runtime.enter(self.io.io());
    defer runtime.leave();
    initialize(self, std.mem.span(family), points, dpi_x, dpi_y, external, group) catch |err| {
        self.io.deinit();
        alloc.destroy(self);
        return failure(err);
    };
    metrics.* = .{ .width = self.grid.metrics.cell_width, .height = self.grid.metrics.cell_height };
    out.* = self;
    return 0;
}
fn initialize(self: *Context, family: [:0]const u8, points: f32, dpi_x: u32, dpi_y: u32, external: ?*const EglHost, group: u64) !void {
    self.notifications = .{}; self.surface = .{}; self.thread = .{};
    self.frame = null; self.latest = .{}; self.pixels = &.{}; self.seen = .empty; self.saved = .empty; self.highlights = .empty;
    self.revision = null; self.full_generation = null; self.generation = 0;
    self.local_dirty = true; self.preedit = null;
    self.identity = next_identity.fetchAdd(1, .monotonic);
    self.blink = true; self.leased = false; self.poisoned = false; self.stats = .{}; self.info = @splat(0);
    self.resources_released = false;
    self.context_destroyed = false;
    self.external_context = if (external) |host| host.context else null;
    self.reset = null;
    self.library = try font.Library.init(alloc);
    errdefer self.library.deinit();
    self.discovery = try font.Discover.init(self.library);
    errdefer self.discovery.deinit();
    self.grid = try createGrid(self, family, points, dpi_x, dpi_y);
    errdefer { self.grid.deinit(alloc); alloc.destroy(self.grid); }
    self.device = try acquireDevice(external, group);
    errdefer releaseDevice(self.device) catch |err| {
        std.log.err("retaining device after failed initialization cleanup: {s}", .{@errorName(err)});
    };
    var cfg: config.Config = .{ ._arena = .init(alloc) };
    defer cfg.deinit();
    cfg.@"scroll-to-bottom".output = false;
    var derived = try renderer.Renderer.DerivedConfig.init(alloc, &cfg);
    var derived_owned = true;
    errdefer if (derived_owned) derived.deinit();
    self.gpu = try renderer.Renderer.init(alloc, .{
        .device = self.device.gpu, .config = derived, .font_grid = self.grid,
        .size = .{ .screen = .{ .width = 1, .height = 1 }, .cell = .{ .width = self.grid.metrics.cell_width, .height = self.grid.metrics.cell_height }, .padding = .{} },
        .surface_mailbox = .{ .notifications = &self.notifications }, .rt_surface = &self.surface, .thread = &self.thread,
    });
    derived_owned = false;
    errdefer self.gpu.deinit();
    errdefer self.gpu.api.egl_context.destroy(self.device.gpu.display) catch |err| {
        std.log.err("failed initialization context cleanup: {s}", .{@errorName(err)});
    };
    try self.gpu.threadEnter(&self.surface);
    gl.glad.loss = &self.device.loss;
    errdefer self.gpu.threadExit();
    try self.gpu.displayRealized();
    self.reset = try findReset();
    try checkReset(self.device, self.reset);
    self.limits = try RenderLimits.query();
    const info = try std.fmt.bufPrint(&self.info, "vendor={s}\nrenderer={s}\nversion={s}\nmax_texture_size={d}\nmax_renderbuffer_size={d}\nmax_viewport_dims={d}x{d}\n", .{
        std.mem.span(gl.glad.context.GetString.?(gl.c.GL_VENDOR)),
        std.mem.span(gl.glad.context.GetString.?(gl.c.GL_RENDERER)),
        std.mem.span(gl.glad.context.GetString.?(gl.c.GL_VERSION)),
        self.limits.texture, self.limits.renderbuffer, self.limits.viewport[0], self.limits.viewport[1],
    });
    self.info[info.len] = 0;
    self.gpu.api.threadExit();
}
fn validateFont(family: []const u8, points: f32, dpi_x: u32, dpi_y: u32) !void {
    if (family.len == 0 or !std.math.isFinite(points) or points <= 0) return error.InvalidFontSize;
    if (dpi_x == 0 or dpi_y == 0) return error.InvalidDpi;
    if (dpi_x > std.math.maxInt(u16) or dpi_y > std.math.maxInt(u16)) return error.DpiNotRepresentable;
    // Ghostty's FreeType metrics require uniform scaling, including lazy fallbacks.
    if (dpi_x != dpi_y) return error.NonuniformDpiUnsupported;
    // These are the actual upstream conversions, not a UI point-size policy:
    // scalable faces use signed 26.6; bitmap size selection narrows pixels to i32.
    const fixed = @round(points * 64);
    const pixels = @round((points * @as(f32, @floatFromInt(dpi_y))) / 72);
    if (!std.math.isFinite(fixed) or @as(f64, fixed) > std.math.maxInt(i32) or
        !std.math.isFinite(pixels) or @as(f64, pixels) > std.math.maxInt(i32))
        return error.FontSizeNotRepresentable;
}
fn createGrid(self: *Context, family: [:0]const u8, points: f32, dpi_x: u32, dpi_y: u32) !*font.SharedGrid {
    const grid = try alloc.create(font.SharedGrid);
    errdefer alloc.destroy(grid);
    var collection = font.Collection.init();
    collection.load_options = .{ .library = self.library, .size = .{ .points = points, .xdpi = @intCast(dpi_x), .ydpi = @intCast(dpi_y) } };
    var owned = true;
    errdefer if (owned) collection.deinit(alloc);
    for ([_]font.Style{ .regular, .bold, .italic, .bold_italic }) |style| {
        var it = try self.discovery.discover(alloc, .{
            .family = family, .size = points,
            .bold = style == .bold or style == .bold_italic,
            .italic = style == .italic or style == .bold_italic,
        });
        defer it.deinit();
        var face = (try it.next()) orelse {
            if (style == .regular) return error.FontNotFound;
            continue;
        };
        defer face.deinit();
        var loaded = try face.load(self.library, .{ .size = collection.load_options.?.size });
        var loaded_owned = true;
        defer if (loaded_owned) loaded.deinit();
        // Check real faces before upstream getMetrics asserts equal ppem.
        // Bitmap strikes can scale independently from the requested DPI.
        const native_metrics = loaded.face.handle.*.size.*.metrics;
        if (native_metrics.x_ppem != native_metrics.y_ppem) return error.NonuniformFontScalingUnsupported;
        _ = try collection.add(alloc, loaded, .{ .style = style, .fallback = false, .size_adjustment = .none });
        loaded_owned = false;
    }
    // Match Ghostty's native synthesis when a family lacks a style face.
    try collection.completeStyles(alloc, .{});
    grid.* = try font.SharedGrid.init(alloc, .{ .collection = collection, .discover = &self.discovery });
    owned = false;
    return grid;
}
fn requireMutable(self: *Context) !void {
    try requireDevice(self.device);
    if (self.resources_released) return error.CleanupPending;
    if (self.poisoned) return error.Poisoned;
    if (self.leased) return error.FrameStillLeased;
}
export fn gizmo_gpu_font(self: *Context, family: [*:0]const u8, points: f32, dpi_x: u32, dpi_y: u32, metrics: *Metrics) u32 {
    validateFont(std.mem.span(family), points, dpi_x, dpi_y) catch |err| return failure(err);
    requireMutable(self) catch |err| return failure(err);
    runtime.enter(self.io.io());
    defer runtime.leave();
    const grid = createGrid(self, std.mem.span(family), points, dpi_x, dpi_y) catch |err| return failure(err);
    const old = self.grid;
    self.gpu.setFontGrid(grid);
    self.grid = grid;
    old.deinit(alloc); alloc.destroy(old);
    self.local_dirty = true;
    metrics.* = .{ .width = grid.metrics.cell_width, .height = grid.metrics.cell_height };
    return 0;
}
fn styleColor(value: u32) !?config.Config.TerminalColor {
    return switch (value) {
        0 => null,
        1 => .@"cell-foreground",
        2 => .@"cell-background",
        0x01000000...0x01ffffff => .{ .color = .{ .r = @truncate(value >> 16), .g = @truncate(value >> 8), .b = @truncate(value) } },
        else => error.InvalidColor,
    };
}
export fn gizmo_gpu_appearance(self: *Context, options: *const Appearance) u32 {
    if (!std.math.isFinite(options.background_opacity) or options.background_opacity < 0 or options.background_opacity > 1 or
        !std.math.isFinite(options.cursor_opacity) or options.cursor_opacity < 0 or options.cursor_opacity > 1 or
        !std.math.isFinite(options.minimum_contrast) or options.minimum_contrast < 1 or options.minimum_contrast > 21 or
        options.background_opacity_cells > 1) return failure(error.InvalidAppearance);
    requireMutable(self) catch |err| return failure(err);
    runtime.enter(self.io.io());
    defer runtime.leave();
    var cfg: config.Config = .{ ._arena = .init(alloc) };
    defer cfg.deinit();
    cfg.@"scroll-to-bottom".output = false;
    cfg.@"background-opacity" = options.background_opacity;
    cfg.@"background-opacity-cells" = options.background_opacity_cells != 0;
    cfg.@"cursor-opacity" = options.cursor_opacity;
    cfg.@"minimum-contrast" = options.minimum_contrast;
    cfg.@"selection-foreground" = styleColor(options.selection_foreground) catch |err| return failure(err);
    cfg.@"selection-background" = styleColor(options.selection_background) catch |err| return failure(err);
    if (styleColor(options.search_foreground) catch |err| return failure(err)) |v| cfg.@"search-foreground" = v;
    if (styleColor(options.search_background) catch |err| return failure(err)) |v| cfg.@"search-background" = v;
    if (styleColor(options.search_selected_foreground) catch |err| return failure(err)) |v| cfg.@"search-selected-foreground" = v;
    if (styleColor(options.search_selected_background) catch |err| return failure(err)) |v| cfg.@"search-selected-background" = v;
    var derived = renderer.Renderer.DerivedConfig.init(alloc, &cfg) catch |err| return failure(err);
    // These options leave shaders, blending and background images unchanged.
    // changeConfig can fail only before transferring ownership in this subset.
    self.gpu.changeConfig(&derived) catch |err| { derived.deinit(); return failure(err); };
    self.local_dirty = true;
    return 0;
}
export fn gizmo_gpu_preedit(self: *Context, text: [*]const u8, len: usize) u32 {
    const view = std.unicode.Utf8View.init(text[0..len]) catch |err| return failure(err);
    requireMutable(self) catch |err| return failure(err);
    var codepoints: std.ArrayList(renderer.State.Preedit.Codepoint) = .empty;
    defer codepoints.deinit(alloc);
    var it = view.iterator();
    while (it.nextCodepoint()) |cp| {
        const width = @import("unicode/main.zig").table.get(cp).width;
        if (width <= 0) continue;
        codepoints.append(alloc, .{ .codepoint = cp, .wide = width >= 2 }) catch |err| return failure(err);
    }
    const replacement: ?renderer.State.Preedit = if (codepoints.items.len == 0) null else .{
        .codepoints = codepoints.toOwnedSlice(alloc) catch |err| return failure(err),
    };
    if (self.preedit) |p| p.deinit(alloc);
    self.preedit = replacement;
    self.local_dirty = true;
    return 0;
}
export fn gizmo_gpu_ime_rect(self: *const Context, snapshot: render_c.RenderState, out: *ImeRect, visible: *bool) u32 {
    out.* = .{}; visible.* = false;
    const state = &(snapshot orelse return failure(error.NullSnapshot)).state;
    const cursor = state.cursor.viewport orelse return 0;
    if (state.cols == 0 or state.rows == 0 or cursor.x >= state.cols or cursor.y >= state.rows) return 0;
    const x = if (self.preedit) |p| @min(state.cols - 1, p.range(cursor.x, state.cols - 1).end) else cursor.x;
    out.* = .{ .x = std.math.mul(u32, x, self.grid.metrics.cell_width) catch return failure(error.InvalidSize),
        .y = std.math.mul(u32, cursor.y, self.grid.metrics.cell_height) catch return failure(error.InvalidSize),
        .width = self.grid.metrics.cell_width, .height = self.grid.metrics.cell_height };
    visible.* = true;
    return 0;
}
const FlatHighlight = @import("terminal/highlight.zig").Flattened;
fn highlightEqual(a: FlatHighlight, b: FlatHighlight) bool {
    if (a.top_x != b.top_x or a.bot_x != b.bot_x or a.chunks.len != b.chunks.len) return false;
    const aa = a.chunks.slice(); const bb = b.chunks.slice();
    inline for (.{ .node, .serial, .start, .end }) |field| {
        if (!std.mem.eql(@TypeOf(aa.items(field)[0]), aa.items(field), bb.items(field))) return false;
    }
    return true;
}
fn replaceSearch(self: *Context, matches: []const FlatHighlight, selected: ?FlatHighlight) !void {
    const old: []const FlatHighlight = if (self.gpu.search_matches) |m| m.matches else &.{};
    var equal = old.len == matches.len;
    if (equal) {
        for (old, matches) |a, b| {
            if (!highlightEqual(a, b)) { equal = false; break; }
        }
    }
    if (equal) {
        const previous = self.gpu.search_selected_match;
        equal = if (selected) |s| if (previous) |p| highlightEqual(s, p.match) else false else previous == null;
    }
    if (equal) return;
    var arena = std.heap.ArenaAllocator.init(alloc);
    errdefer arena.deinit();
    const copied = try arena.allocator().alloc(FlatHighlight, matches.len);
    for (copied, matches) |*dst, src| dst.* = try src.clone(arena.allocator());
    var selected_arena = std.heap.ArenaAllocator.init(alloc);
    errdefer selected_arena.deinit();
    const selected_copy = if (selected) |s| try s.clone(selected_arena.allocator()) else null;
    if (self.gpu.search_matches) |*m| m.arena.deinit();
    if (self.gpu.search_selected_match) |*m| m.arena.deinit();
    self.gpu.search_matches = .{ .arena = arena, .matches = copied };
    self.gpu.search_selected_match = if (selected_copy) |s| .{ .arena = selected_arena, .match = s } else null;
    if (selected_copy == null) selected_arena.deinit();
    self.gpu.search_matches_dirty = true;
    self.local_dirty = true;
}
export fn gizmo_gpu_search(self: *Context, handle: terminal_c.Terminal, search: @import("terminal/c/search.zig").Search) u32 {
    requireMutable(self) catch |err| return failure(err);
    runtime.enter(self.io.io());
    defer runtime.leave();
    var matches: []const FlatHighlight = &.{};
    var selected: ?FlatHighlight = null;
    if (search) |wrapper| {
        if (wrapper.terminal != handle or handle == null) return failure(error.WrongSearchTerminal);
        if (wrapper.search) |*s| {
            matches = s.viewportMatches() catch |err| return failure(err);
            if (s.activeScreenSearch()) |ss| selected = ss.selectedMatch();
        }
    }
    replaceSearch(self, matches, selected) catch |err| return failure(err);
    return 0;
}
export fn gizmo_gpu_copy_search(self: *const Context, destination: *Context) u32 {
    replaceSearch(destination, if (self.gpu.search_matches) |m| m.matches else &.{},
        if (self.gpu.search_selected_match) |m| m.match else null) catch |err| return failure(err);
    return 0;
}
export fn gizmo_gpu_info(self: *const Context) [*:0]const u8 { return &self.info; }
export fn gizmo_gpu_limits(self: *const Context, out: *RenderLimits) void { out.* = self.limits; }
export fn gizmo_gpu_stats(self: *const Context, out: *Stats) void { out.* = self.stats; }
export fn gizmo_gpu_poison(self: *Context) void { self.poisoned = true; }
export fn gizmo_gpu_device_state(self: *Context, out: *DeviceState) void { out.* = deviceState(self.device); }
export fn gizmo_terminal_mouse_motion_tracking(handle: terminal_c.Terminal, out: *bool) u32 {
    out.* = false;
    const wrapper = handle orelse return failure(error.NullTerminal);
    out.* = wrapper.terminal.flags.mouse_event == .any;
    return 0;
}
const HoldState = extern struct { epoch: u64 = 0, elapsed_ns: u64 = 0 };
export fn gizmo_gpu_hold_state(handle: terminal_c.Terminal, out: *HoldState) u32 {
    out.* = .{};
    const wrapper = handle orelse return failure(error.NullTerminal);
    out.epoch = wrapper.gpu_hold_epoch;
    if (wrapper.gpu_hold_clock_failed) return failure(error.MonotonicClockFailed);
    if (wrapper.gpu_hold_start) |start| {
        const now = runtime.monotonic() catch |err| return failure(err);
        out.elapsed_ns = @intCast(@min(std.math.maxInt(u64), @max(0, start.durationTo(now).nanoseconds)));
    }
    return 0;
}
export fn gizmo_gpu_device_lost(self: *Context) void { _ = self.device.loss.cmpxchgStrong(0, 1, .release, .monotonic); }
export fn gizmo_gpu_host_device_state(host: *Host, out: *DeviceState) void { out.* = deviceState(host.device); }
export fn gizmo_gpu_host_device_lost(host: *Host) void { _ = host.device.loss.cmpxchgStrong(0, 1, .release, .monotonic); }
export fn gizmo_gpu_render(self: *Context, handle: terminal_c.Terminal, snapshot: render_c.RenderState, blink: bool, out: *Frame) u32 {
    const current = Current.save();
    defer current.restore();
    out.* = .{};
    self.stats.requests += 1;
    requireDevice(self.device) catch |err| return failure(err);
    if (self.resources_released) return failure(error.CleanupPending);
    if (self.poisoned) return failure(error.Poisoned);
    if (self.leased) return failure(error.FrameStillLeased);
    runtime.enter(self.io.io());
    defer runtime.leave();
    render(self, handle, snapshot orelse return failure(error.NullSnapshot), blink, out) catch |err| {
        self.poisoned = true;
        self.stats.failures += 1;
        return deviceFailure(self.device, err);
    };
    return 0;
}
fn render(self: *Context, handle: terminal_c.Terminal, snapshot: *render_c.RenderStateWrapper, blink: bool, out: *Frame) !void {
    const terminal = terminal_c.zigTerminal(handle) orelse return error.NullTerminal;
    if (!self.local_dirty and self.revision == snapshot.revision and self.blink == blink) { self.stats.skipped += 1; return; }
    const width = try std.math.mul(u32, terminal.cols, self.grid.metrics.cell_width);
    const height = try std.math.mul(u32, terminal.rows, self.grid.metrics.cell_height);
    try self.limits.validate(width, height);
    try self.gpu.api.threadEnter(&self.surface);
    defer self.gpu.api.threadExit();
    gl.glad.loss = &self.device.loss;
    try checkReset(self.device, self.reset);
    runtime.shared_snapshot = true;
    defer runtime.shared_snapshot = false;
    if (self.gpu.size.screen.width != width or self.gpu.size.screen.height != height) {
        self.gpu.setScreenSize(.{ .screen = .{ .width = width, .height = height }, .cell = .{ .width = self.grid.metrics.cell_width, .height = self.grid.metrics.cell_height }, .padding = .{} });
    }
    self.gpu.api.setViewport(width, height);
    const full = self.local_dirty or self.full_generation != snapshot.full_generation or self.seen.items.len != snapshot.generations.items.len;
    try self.saved.resize(alloc, snapshot.state.row_data.len);
    const highlight_count = self.highlights.items.len;
    if (snapshot.state.row_data.len < highlight_count) {
        for (self.highlights.items[snapshot.state.row_data.len..]) |*h| h.deinit(alloc);
    }
    try self.highlights.resize(alloc, snapshot.state.row_data.len);
    if (self.highlights.items.len > highlight_count) @memset(self.highlights.items[highlight_count..], .empty);
    for (snapshot.state.row_data.items(.highlights), self.highlights.items) |*canonical, *local| std.mem.swap(@TypeOf(local.*), canonical, local);
    defer {
        for (snapshot.state.row_data.items(.highlights), self.highlights.items) |*canonical, *local| std.mem.swap(@TypeOf(local.*), canonical, local);
    }
    @memcpy(self.saved.items, snapshot.state.row_data.items(.dirty));
    const old_dirty = snapshot.state.dirty;
    const previous = self.seen.items.len;
    try self.seen.resize(alloc, snapshot.generations.items.len);
    if (self.seen.items.len > previous) @memset(self.seen.items[previous..], 0);
    var dirty_rows: u64 = 0;
    const first = snapshot.state.viewportStart();
    const last = first + snapshot.state.rows;
    for (snapshot.state.row_data.items(.dirty), snapshot.generations.items, self.seen.items, 0..) |*dirty, generation, seen, index| {
        dirty.* = index >= first and index < last and (full or generation != seen);
        if (dirty.*) dirty_rows += 1;
    }
    snapshot.state.dirty = if (full) .full else if (dirty_rows != 0) .partial else .false;
    std.mem.swap(@TypeOf(snapshot.state), &self.gpu.terminal_state, &snapshot.state);
    defer {
        std.mem.swap(@TypeOf(snapshot.state), &self.gpu.terminal_state, &snapshot.state);
        @memcpy(snapshot.state.row_data.items(.dirty), self.saved.items);
        snapshot.state.dirty = old_dirty;
    }
    var mutex: std.Io.Mutex = .init;
    var state: renderer.State = .{ .terminal = terminal, .mutex = &mutex, .preedit = self.preedit };
    self.notifications.health = .healthy;
    try self.gpu.updateFrame(&state, blink);
    self.stats.updates += 1;
    self.stats.dirty_rows += dirty_rows;
    if (full) self.stats.full_updates += 1;
    try self.gpu.drawFrame(false);
    try requireDevice(self.device);
    try checkReset(self.device, self.reset);
    if (self.notifications.health == .unhealthy) return error.UnhealthyFrame;
    self.revision = snapshot.revision;
    self.full_generation = snapshot.full_generation;
    @memcpy(self.seen.items, snapshot.generations.items);
    self.blink = blink;
    self.local_dirty = false;
    const frame = self.gpu.takeFrame() orelse { self.stats.skipped += 1; return; };
    self.frame = frame;
    const texture = switch (frame) { .texture => |v| v, else => return error.UnexpectedReadback };
    self.generation +%= 1;
    self.leased = true;
    self.stats.draws += 1; self.stats.leases += 1; self.stats.producer_fences += 1;
    out.* = .{ .texture = texture.id, .width = texture.width, .height = texture.height,
        .generation = self.generation, .device = self.device.id, .context = self.identity };
    self.latest = out.*;
}
export fn gizmo_gpu_lease_latest(self: *Context, out: *Frame) u32 {
    out.* = .{};
    requireDevice(self.device) catch |err| return failure(err);
    if (self.resources_released or self.poisoned or self.leased) return failure(error.IncompatibleFrame);
    if (self.latest.texture == 0) return 0;
    const current = Current.save();
    defer current.restore();
    runtime.enter(self.io.io());
    defer runtime.leave();
    self.gpu.api.threadEnter(&self.surface) catch |err| return deviceFailure(self.device, err);
    defer self.gpu.api.threadExit();
    gl.glad.loss = &self.device.loss;
    checkReset(self.device, self.reset) catch |err| return deviceFailure(self.device, err);
    const fence = gl.glad.context.FenceSync.?(gl.c.GL_SYNC_GPU_COMMANDS_COMPLETE, 0) orelse return failure(error.FenceFailed);
    gl.glad.context.Flush.?();
    self.frame = .{ .texture = .{ .id = self.latest.texture, .width = self.latest.width, .height = self.latest.height, .fence = fence } };
    self.leased = true;
    self.stats.leases += 1; self.stats.producer_fences += 1;
    out.* = self.latest;
    return 0;
}
export fn gizmo_gpu_dmabuf_pool_new(self: *Context, node: [*:0]const u8, count: u32, budget: u64, out: *?*ExportPool) u32 {
    out.* = null;
    requireDevice(self.device) catch |err| return failure(err);
    if (self.resources_released or self.poisoned) return failure(error.IncompatibleFrame);
    const current = Current.save();
    defer current.restore();
    const pool = alloc.create(ExportPool) catch return failure(error.OutOfMemory);
    const context = createSharedContext(self.device, self.gpu.api.egl_context) catch |err| {
        alloc.destroy(pool); return deviceFailure(self.device, err);
    };
    pool.* = .{ .device = self.device, .context = context, .source_identity = self.identity };
    exportEnter(pool) catch |err| {
        context.destroy(self.device.gpu.display) catch {};
        alloc.destroy(pool); return deviceFailure(self.device, err);
    };
    const status = gizmo_dmabuf_pool_new(node, count, budget, &pool.native);
    exportExit(pool);
    if (status != 0) {
        context.destroy(self.device.gpu.display) catch {};
        alloc.destroy(pool);
        if (status == 2) return deviceFailure(self.device, error.ContextLost);
        last_error = std.mem.span(gizmo_dmabuf_error()); return 1;
    }
    retainDevice(pool.device);
    out.* = pool;
    return 0;
}
export fn gizmo_gpu_dmabuf_pool_copy(pool: *ExportPool, self: *Context, index: u32, idle: [*]const u8, out: *Dmabuf, completion: *gl.c.GLsync) u32 {
    out.* = .{}; completion.* = null;
    requireDevice(self.device) catch |err| return failure(err);
    if (pool.device != self.device or pool.source_identity != self.identity or !self.leased or self.poisoned) return failure(error.IncompatibleFrame);
    if (pool.native == null) return failure(error.CleanupPending);
    const current = Current.save();
    defer current.restore();
    exportEnter(pool) catch |err| return deviceFailure(pool.device, err);
    defer exportExit(pool);
    const frame = self.frame.?.texture;
    gl.glad.context.WaitSync.?(frame.fence, 0, gl.c.GL_TIMEOUT_IGNORED);
    self.stats.waits += 1;
    const status = gizmo_dmabuf_pool_copy(pool.native.?, index, idle, frame.id, frame.width, frame.height, out);
    if (status == 2) { gl.glad.abandon = true; return deviceFailure(pool.device, error.ContextLost); }
    if (status == 3) return 3;
    // This fence protects source reuse after the pool context's copy, including a failed export.
    completion.* = gl.glad.context.FenceSync.?(gl.c.GL_SYNC_GPU_COMMANDS_COMPLETE, 0) orelse {
        self.poisoned = true;
        if (out.fd >= 0) _ = std.posix.system.close(out.fd);
        if (out.fence >= 0) _ = std.posix.system.close(out.fence);
        out.* = .{};
        return failure(error.FenceFailed);
    };
    gl.glad.context.Flush.?();
    checkReset(pool.device, self.reset) catch |err| {
        if (out.fd >= 0) _ = std.posix.system.close(out.fd);
        if (out.fence >= 0) _ = std.posix.system.close(out.fence);
        out.* = .{};
        return deviceFailure(pool.device, err);
    };
    if (status != 0) { last_error = std.mem.span(gizmo_dmabuf_error()); return 1; }
    return 0;
}
export fn gizmo_gpu_dmabuf_pool_stats(pool: *ExportPool, out: *ExportStats) void {
    if (pool.native) |native| gizmo_dmabuf_pool_stats(native, &pool.stats);
    out.* = pool.stats;
}
export fn gizmo_gpu_dmabuf_pool_free(pool: *ExportPool) u32 {
    const current = Current.save();
    defer current.restore();
    if (pool.native) |native| {
        const lost = pool.device.loss.load(.acquire) != 0;
        if (!lost) exportEnter(pool) catch |err| return deviceFailure(pool.device, err);
        gizmo_dmabuf_pool_stats(native, &pool.stats);
        gizmo_dmabuf_pool_free(native, @intFromBool(lost));
        if (!lost) exportExit(pool);
        pool.native = null;
        pool.stats.allocated_bytes = 0;
    }
    if (!pool.context_destroyed) {
        pool.context.destroy(pool.device.gpu.display) catch |err| return deviceFailure(pool.device, err);
        pool.context_destroyed = true;
    }
    releaseDevice(pool.device) catch |err| return failure(err);
    alloc.destroy(pool);
    return 0;
}
export fn gizmo_gpu_release(self: *Context, consumer: gl.c.GLsync) u32 {
    const current = Current.save();
    defer current.restore();
    if (!self.leased) return failure(error.NoLease);
    if (self.device.loss.load(.acquire) != 0) {
        // The driver owns all old names and fences until context destruction.
        // Do not wait, delete a sync, or enter a context in a lost generation.
        self.frame = null; self.leased = false; self.stats.releases += 1;
        return 0;
    }
    runtime.enter(self.io.io());
    defer runtime.leave();
    self.gpu.api.threadEnter(&self.surface) catch |err| { self.poisoned = true; return deviceFailure(self.device, err); };
    defer self.gpu.api.threadExit();
    gl.glad.loss = &self.device.loss;
    checkReset(self.device, self.reset) catch |err| return deviceFailure(self.device, err);
    if (consumer) |_| {
        gl.glad.context.WaitSync.?(consumer, 0, gl.c.GL_TIMEOUT_IGNORED);
        checkReset(self.device, self.reset) catch |err| return deviceFailure(self.device, err);
        gl.glad.context.DeleteSync.?(consumer);
        self.stats.consumer_fences += 1; self.stats.waits += 1;
    }
    if (self.frame) |frame| frame.deinit();
    self.frame = null; self.leased = false; self.stats.releases += 1;
    return 0;
}
fn readTexture(texture: u32, width: u32, height: u32, storage: *[]u8, out: *Pixels) !void {
    const framebuffer = try gl.Framebuffer.create();
    defer framebuffer.destroy();
    const bound = try framebuffer.bind(.read);
    defer bound.unbind();
    try bound.texture2D(.color0, .@"2d", .{ .id = texture }, 0);
    const len = try std.math.mul(usize, try std.math.mul(usize, width, height), 4);
    if (storage.len != len) {
        const next = try alloc.alloc(u8, len);
        alloc.free(storage.*); storage.* = next;
    }
    try gl.readPixels(0, 0, @intCast(width), @intCast(height), .rgba, .unsigned_byte, storage.ptr);
    out.* = .{ .data = storage.ptr, .len = len, .width = width, .height = height };
}
// Readback-specific readiness status, shared with the Rust offscreen ABI.
const readback_no_frame: u32 = 2;
export fn gizmo_gpu_readback(self: *Context, out: *Pixels) u32 {
    const current = Current.save();
    defer current.restore();
    out.* = .{};
    requireDevice(self.device) catch |err| return failure(err);
    if (self.resources_released) return failure(error.CleanupPending);
    if (self.latest.texture == 0) {
        _ = failure(error.NoFrame);
        return readback_no_frame;
    }
    runtime.enter(self.io.io());
    defer runtime.leave();
    self.gpu.api.threadEnter(&self.surface) catch |err| return deviceFailure(self.device, err);
    defer self.gpu.api.threadExit();
    gl.glad.loss = &self.device.loss;
    checkReset(self.device, self.reset) catch |err| return deviceFailure(self.device, err);
    const frame = self.latest;
    readTexture(frame.texture, frame.width, frame.height, &self.pixels, out) catch |err| return deviceFailure(self.device, err);
    self.stats.readbacks += 1;
    return 0;
}
fn hostEnter(self: *Host) !void {
    try requireDevice(self.device);
    if (self.resources_released) return error.CleanupPending;
    try gl.egl.bindApi(gl.egl.c.EGL_OPENGL_API);
    try self.device.gpu.display.makeCurrent(null, null, self.context);
    _ = try gl.glad.load(&gl.egl.getProcAddress);
    gl.glad.loss = &self.device.loss;
    try checkReset(self.device, self.reset);
}
fn hostExit(self: *Host) void { self.device.gpu.display.releaseCurrent(); gl.glad.unload(); }
export fn gizmo_gpu_host_new(self: *Context, out: *?*Host) u32 {
    const current = Current.save();
    defer current.restore();
    out.* = null;
    requireDevice(self.device) catch |err| return failure(err);
    if (self.resources_released) return failure(error.CleanupPending);
    if (self.poisoned) return failure(error.Poisoned);
    const host = alloc.create(Host) catch return 1;
    host.device = self.device; host.source_identity = self.identity; host.pixels = &.{};
    host.presentations = 0; host.readbacks = 0; host.resources_released = false; host.context_destroyed = false;
    host.reset = null;
    initializeHost(host, self.gpu.api.egl_context) catch |err| { alloc.destroy(host); return deviceFailure(self.device, err); };
    retainDevice(host.device);
    out.* = host;
    return 0;
}
fn initializeHost(host: *Host, share: *gl.egl.Context) !void {
    host.context = try createSharedContext(host.device, share);
    errdefer host.context.destroy(host.device.gpu.display) catch {};
    try hostEnter(host);
    defer hostExit(host);
    host.reset = try findReset();
    host.target = try renderer.OpenGL.Target.init(.{ .width = 1, .height = 1 });
    errdefer host.target.deinit();
    host.source_fbo = try gl.Framebuffer.create();
}
fn createSharedContext(device: *SharedDevice, share: *gl.egl.Context) !*gl.egl.Context {
    try gl.egl.bindApi(gl.egl.c.EGL_OPENGL_API);
    return gl.egl.Context.create(device.gpu.display, device.gpu.config, @ptrCast(share), &.{
        gl.egl.c.EGL_CONTEXT_MAJOR_VERSION, 4, gl.egl.c.EGL_CONTEXT_MINOR_VERSION, 3,
        gl.egl.c.EGL_CONTEXT_OPENGL_PROFILE_MASK, gl.egl.c.EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
    });
}
export fn gizmo_gpu_host_present(host: *Host, self: *Context, completion: *gl.c.GLsync) u32 {
    const current = Current.save();
    defer current.restore();
    completion.* = null;
    requireDevice(host.device) catch |err| return failure(err);
    requireDevice(self.device) catch |err| return failure(err);
    if (host.device != self.device) return failure(error.IncompatibleDeviceGeneration);
    if (host.source_identity != self.identity or !self.leased or self.poisoned) return failure(error.IncompatibleFrame);
    hostEnter(host) catch |err| { self.poisoned = true; return deviceFailure(host.device, err); };
    defer hostExit(host);
    present(host, self, completion) catch |err| { self.poisoned = true; return deviceFailure(host.device, err); };
    checkReset(host.device, host.reset) catch |err| return deviceFailure(host.device, err);
    return 0;
}
fn present(host: *Host, self: *Context, completion: *gl.c.GLsync) !void {
    const frame = self.frame.?.texture;
    gl.glad.context.WaitSync.?(frame.fence, 0, gl.c.GL_TIMEOUT_IGNORED);
    self.stats.waits += 1;
    if (host.target.width != frame.width or host.target.height != frame.height) {
        const target = try renderer.OpenGL.Target.init(.{ .width = frame.width, .height = frame.height });
        host.target.deinit(); host.target = target;
    }
    try gl.disable(gl.c.GL_FRAMEBUFFER_SRGB);
    const read = try host.source_fbo.bind(.read);
    defer read.unbind();
    try read.texture2D(.color0, .@"2d", .{ .id = frame.id }, 0);
    const draw = try host.target.framebuffer.bind(.draw);
    defer draw.unbind();
    try gl.blitFramebuffer(0, 0, @intCast(frame.width), @intCast(frame.height), 0, 0,
        @intCast(frame.width), @intCast(frame.height), .{ .color_buffer_bit = true }, .nearest);
    try gl.errors.getError();
    completion.* = gl.glad.context.FenceSync.?(gl.c.GL_SYNC_GPU_COMMANDS_COMPLETE, 0) orelse return error.FenceFailed;
    gl.glad.context.Flush.?();
    // Check after framebuffer defers have restored their bindings.
    host.presentations += 1;
}
export fn gizmo_gpu_host_readback(host: *Host, out: *Pixels) u32 {
    const current = Current.save();
    defer current.restore();
    hostEnter(host) catch |err| return deviceFailure(host.device, err);
    defer hostExit(host);
    readTexture(host.target.texture.id, @intCast(host.target.width), @intCast(host.target.height), &host.pixels, out) catch |err| return deviceFailure(host.device, err);
    host.readbacks += 1;
    return 0;
}
export fn gizmo_gpu_host_free(host: *Host) u32 {
    const current = Current.save();
    defer current.restore();
    if (!host.resources_released) {
        if (host.device.loss.load(.acquire) == 0) {
            hostEnter(host) catch |err| return deviceFailure(host.device, err);
            host.target.deinit(); host.source_fbo.destroy();
            hostExit(host);
        }
        host.resources_released = true;
    }
    if (!host.context_destroyed) {
        host.context.destroy(host.device.gpu.display) catch |err| return deviceFailure(host.device, err);
        host.context_destroyed = true;
    }
    releaseDevice(host.device) catch |err| return failure(err);
    alloc.free(host.pixels); alloc.destroy(host);
    return 0;
}
export fn gizmo_gpu_free(self: *Context) u32 {
    const current = Current.save();
    defer current.restore();
    if (self.leased) return failure(error.FrameStillLeased);
    runtime.enter(self.io.io());
    defer runtime.leave();
    if (!self.resources_released) {
        if (self.device.loss.load(.acquire) == 0) {
            self.gpu.api.threadEnter(&self.surface) catch |err| return deviceFailure(self.device, err);
        } else {
            // CPU cleanup still runs; context destruction releases GPU names.
            gl.glad.abandon = true;
        }
        defer gl.glad.abandon = false;
        gl.glad.loss = &self.device.loss;
        if (self.frame) |frame| frame.deinit();
        self.frame = null;
        if (self.gpu.takeFrame()) |frame| frame.deinit();
        self.gpu.threadExit();
        self.resources_released = true;
    }
    if (!self.context_destroyed) {
        self.gpu.api.egl_context.destroy(self.device.gpu.display) catch |err| return deviceFailure(self.device, err);
        self.context_destroyed = true;
    }
    releaseDevice(self.device) catch |err| return failure(err);
    self.gpu.deinit();
    self.grid.deinit(alloc); alloc.destroy(self.grid); self.discovery.deinit(); self.library.deinit();
    if (self.preedit) |p| p.deinit(alloc);
    self.seen.deinit(alloc); self.saved.deinit(alloc); alloc.free(self.pixels);
    for (self.highlights.items) |*h| h.deinit(alloc);
    self.highlights.deinit(alloc);
    self.io.deinit(); alloc.destroy(self);
    return 0;
}

export fn gizmo_gpu_present_egl(self: *Context, host: *const EglHost, width: u32, height: u32, completion: *gl.c.GLsync) u32 {
    completion.* = null;
    requireDevice(self.device) catch |err| return failure(err);
    if (host.context != self.external_context) return failure(error.IncompatibleHostContext);
    if (!self.leased or self.poisoned or host.display != self.device.gpu.display or width == 0 or height == 0)
        return failure(error.IncompatibleHost);
    const current = Current.save();
    defer current.restore();
    const display = host.display orelse return failure(error.NullDisplay);
    display.makeCurrent(host.surface, host.surface, host.context) catch |err| return deviceFailure(self.device, err);
    _ = gl.glad.load(&gl.egl.getProcAddress) catch |err| return failure(err);
    defer gl.glad.unload();
    gl.glad.loss = &self.device.loss;
    checkReset(self.device, self.reset) catch |err| return deviceFailure(self.device, err);
    presentExternal(self, width, height, completion) catch |err| { self.poisoned = true; return deviceFailure(self.device, err); };
    checkReset(self.device, self.reset) catch |err| return deviceFailure(self.device, err);
    return 0;
}
fn presentExternal(self: *Context, width: u32, height: u32, completion: *gl.c.GLsync) !void {
    if (width > std.math.maxInt(gl.c.GLint) or height > std.math.maxInt(gl.c.GLint))
        return error.InvalidSize;
    const frame = self.frame.?.texture;
    var old_read: gl.c.GLint = 0; var old_draw: gl.c.GLint = 0;
    gl.glad.context.GetIntegerv.?(gl.c.GL_READ_FRAMEBUFFER_BINDING, &old_read);
    gl.glad.context.GetIntegerv.?(gl.c.GL_DRAW_FRAMEBUFFER_BINDING, &old_draw);
    const srgb = gl.glad.context.IsEnabled.?(gl.c.GL_FRAMEBUFFER_SRGB);
    const scissor = gl.glad.context.IsEnabled.?(gl.c.GL_SCISSOR_TEST);
    defer if (!gl.glad.abandon) {
        gl.glad.context.BindFramebuffer.?(gl.c.GL_READ_FRAMEBUFFER, @intCast(old_read));
        gl.glad.context.BindFramebuffer.?(gl.c.GL_DRAW_FRAMEBUFFER, @intCast(old_draw));
        if (srgb != 0) gl.glad.context.Enable.?(gl.c.GL_FRAMEBUFFER_SRGB);
        if (scissor != 0) gl.glad.context.Enable.?(gl.c.GL_SCISSOR_TEST);
    };
    gl.glad.context.Disable.?(gl.c.GL_FRAMEBUFFER_SRGB);
    gl.glad.context.Disable.?(gl.c.GL_SCISSOR_TEST);
    gl.glad.context.WaitSync.?(frame.fence, 0, gl.c.GL_TIMEOUT_IGNORED);
    self.stats.waits += 1;
    const fbo = try gl.Framebuffer.create();
    defer fbo.destroy();
    const read = try fbo.bind(.read);
    try read.texture2D(.color0, .@"2d", .{ .id = frame.id }, 0);
    gl.glad.context.BindFramebuffer.?(gl.c.GL_DRAW_FRAMEBUFFER, 0);
    try gl.blitFramebuffer(0, 0, @intCast(frame.width), @intCast(frame.height),
        0, 0, @intCast(width), @intCast(height), .{ .color_buffer_bit = true }, .nearest);
    try gl.errors.getError();
    completion.* = gl.glad.context.FenceSync.?(gl.c.GL_SYNC_GPU_COMMANDS_COMPLETE, 0) orelse return error.FenceFailed;
    gl.glad.context.Flush.?();
    // Caller checks reset status after restoring host framebuffer state.
}
