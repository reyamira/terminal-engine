const std = @import("std");
const font = @import("../font/main.zig");
const renderer = @import("../renderer.zig");
const config = @import("../config.zig");
const runtime = @import("../gizmo_runtime.zig");
const gl = @import("opengl");
const alloc = std.heap.page_allocator;
const egl = @import("device.zig");

const Metrics = extern struct { width: u32, height: u32 };

pub const Frame = extern struct {
    texture: u32 = 0,
    width: u32 = 0,
    height: u32 = 0,
    format: u32 = gl.c.GL_SRGB8_ALPHA8,
    generation: u64 = 0,
    device: u64 = 0,
    context: u64 = 0,
};

const Stats = extern struct {
    requests: u64 = 0,
    updates: u64 = 0,
    draws: u64 = 0,
    skipped: u64 = 0,
    dirty_rows: u64 = 0,
    full_updates: u64 = 0,
    readbacks: u64 = 0,
    leases: u64 = 0,
    releases: u64 = 0,
    producer_fences: u64 = 0,
    consumer_fences: u64 = 0,
    waits: u64 = 0,
    failures: u64 = 0,
};

const RenderLimits = extern struct {
    texture: gl.c.GLint = 0,
    renderbuffer: gl.c.GLint = 0,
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
    pub fn validate(self: RenderLimits, width: u32, height: u32) !void {
        if (width == 0 or height == 0 or width > std.math.maxInt(gl.c.GLsizei) or height > std.math.maxInt(gl.c.GLsizei))
            return error.InvalidSize;
        // Targets use textures, not renderbuffers. Do not impose the unrelated
        // renderbuffer limit on otherwise supported texture-backed frames.
        if (width > @as(u32, @intCast(self.texture)) or height > @as(u32, @intCast(self.texture)) or
            width > @as(u32, @intCast(self.viewport[0])) or height > @as(u32, @intCast(self.viewport[1])))
            return error.RenderSizeExceedsDeviceLimits;
    }
};
pub const Context = struct {
    io: std.Io.Threaded = .init_single_threaded,
    library: font.Library,
    discovery: font.Discover,
    grid: *font.SharedGrid,
    device: *egl.SharedDevice,
    gpu: renderer.Renderer,
    notifications: runtime.Notifications = .{},
    surface: runtime.Surface = .{},
    thread: runtime.Thread = .{},
    frame: ?renderer.OpenGL.ExportedFrame = null,
    latest: Frame = .{},
    pixels: []u8 = &.{},
    seen: std.ArrayList(u64) = .empty,
    saved: std.ArrayList(bool) = .empty,
    // While swapped into native rows, shared_snapshot allocates these lists
    // directly from alloc, not the canonical row arenas.
    highlights: std.ArrayList(std.ArrayList(@import("../terminal/render.zig").RenderState.Highlight)) = .empty,
    revision: ?u64 = null,
    full_generation: ?u64 = null,
    local_dirty: bool = true,
    preedit: ?renderer.State.Preedit = null,
    identity: u64 = 0,
    generation: u64 = 0,
    blink: bool = true,
    leased: bool = false,
    poisoned: bool = false,
    resources_released: bool = false,
    context_destroyed: bool = false,
    external_context: ?*gl.egl.Context = null,
    reset: ?egl.Reset = null,
    limits: RenderLimits = .{},
    stats: Stats = .{},
    info: [1024:0]u8 = @splat(0),
};

export fn gizmo_gpu_new(family: [*:0]const u8, points: f32, dpi_x: u32, dpi_y: u32, external: ?*const egl.EglHost, group: u64, out: *?*Context, metrics: *Metrics) u32 {
    out.* = null;
    runtime.loadEgl() catch |err| return egl.failure(err);
    const current = egl.Current.save();
    defer current.restore();
    runtime.share_context = if (external) |host| @ptrCast(host.context) else null;
    defer runtime.share_context = null;
    validateFont(std.mem.span(family), points, dpi_x, dpi_y) catch |err| return egl.failure(err);
    const self = alloc.create(Context) catch return egl.failure(error.OutOfMemory);
    self.io = .init_single_threaded;
    runtime.enter(self.io.io());
    defer runtime.leave();
    initialize(self, std.mem.span(family), points, dpi_x, dpi_y, external, group) catch |err| {
        self.io.deinit();
        alloc.destroy(self);
        return egl.failure(err);
    };
    metrics.* = .{ .width = self.grid.metrics.cell_width, .height = self.grid.metrics.cell_height };
    out.* = self;
    return 0;
}

export fn gizmo_gpu_baseline(self: *const Context) u32 {
    // Ghostty stores the distance from the bottom; the public grid starts at the top.
    return self.grid.metrics.cell_height -| self.grid.metrics.cell_baseline;
}

fn initialize(self: *Context, family: [:0]const u8, points: f32, dpi_x: u32, dpi_y: u32, external: ?*const egl.EglHost, group: u64) !void {
    self.notifications = .{};
    self.surface = .{};
    self.thread = .{};
    self.frame = null;
    self.latest = .{};
    self.pixels = &.{};
    self.seen = .empty;
    self.saved = .empty;
    self.highlights = .empty;
    self.revision = null;
    self.full_generation = null;
    self.generation = 0;
    self.local_dirty = true;
    self.preedit = null;
    self.identity = egl.next_identity.fetchAdd(1, .monotonic);
    self.blink = true;
    self.leased = false;
    self.poisoned = false;
    self.stats = .{};
    self.info = @splat(0);
    self.resources_released = false;
    self.context_destroyed = false;
    self.external_context = if (external) |host| host.context else null;
    self.reset = null;
    self.library = try font.Library.init(alloc);
    errdefer self.library.deinit();
    self.discovery = try font.Discover.init(self.library);
    errdefer self.discovery.deinit();
    self.grid = try createGrid(self, family, points, dpi_x, dpi_y);
    errdefer {
        self.grid.deinit(alloc);
        alloc.destroy(self.grid);
    }
    self.device = try egl.acquireDevice(external, group);
    errdefer egl.releaseDevice(self.device) catch |err| {
        std.log.err("retaining device after failed initialization cleanup: {s}", .{@errorName(err)});
    };
    var cfg: config.Config = .{ ._arena = .init(alloc) };
    defer cfg.deinit();
    cfg.@"scroll-to-bottom".output = false;
    var derived = try renderer.Renderer.DerivedConfig.init(alloc, &cfg);
    var derived_owned = true;
    errdefer if (derived_owned) derived.deinit();
    self.gpu = try renderer.Renderer.init(alloc, .{
        .device = self.device.gpu,
        .config = derived,
        .font_grid = self.grid,
        .size = .{ .screen = .{ .width = 1, .height = 1 }, .cell = .{ .width = self.grid.metrics.cell_width, .height = self.grid.metrics.cell_height }, .padding = .{} },
        .surface_mailbox = .{ .notifications = &self.notifications },
        .rt_surface = &self.surface,
        .thread = &self.thread,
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
    self.reset = try egl.findReset();
    try egl.checkReset(self.device, self.reset);
    self.limits = try RenderLimits.query();
    const info = try std.fmt.bufPrint(&self.info, "vendor={s}\nrenderer={s}\nversion={s}\nmax_texture_size={d}\nmax_renderbuffer_size={d}\nmax_viewport_dims={d}x{d}\n", .{
        std.mem.span(gl.glad.context.GetString.?(gl.c.GL_VENDOR)),
        std.mem.span(gl.glad.context.GetString.?(gl.c.GL_RENDERER)),
        std.mem.span(gl.glad.context.GetString.?(gl.c.GL_VERSION)),
        self.limits.texture,
        self.limits.renderbuffer,
        self.limits.viewport[0],
        self.limits.viewport[1],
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
            .family = family,
            .size = points,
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
pub fn requireMutable(self: *Context) !void {
    try egl.requireDevice(self.device);
    if (self.resources_released) return error.CleanupPending;
    if (self.poisoned) return error.Poisoned;
    if (self.leased) return error.FrameStillLeased;
}
export fn gizmo_gpu_font(self: *Context, family: [*:0]const u8, points: f32, dpi_x: u32, dpi_y: u32, metrics: *Metrics) u32 {
    validateFont(std.mem.span(family), points, dpi_x, dpi_y) catch |err| return egl.failure(err);
    requireMutable(self) catch |err| return egl.failure(err);
    runtime.enter(self.io.io());
    defer runtime.leave();
    const grid = createGrid(self, std.mem.span(family), points, dpi_x, dpi_y) catch |err| return egl.failure(err);
    const old = self.grid;
    self.gpu.setFontGrid(grid);
    self.grid = grid;
    old.deinit(alloc);
    alloc.destroy(old);
    self.local_dirty = true;
    metrics.* = .{ .width = grid.metrics.cell_width, .height = grid.metrics.cell_height };
    return 0;
}

export fn gizmo_gpu_info(self: *const Context) [*:0]const u8 {
    return &self.info;
}
export fn gizmo_gpu_limits(self: *const Context, out: *RenderLimits) void {
    out.* = self.limits;
}
export fn gizmo_gpu_stats(self: *const Context, out: *Stats) void {
    out.* = self.stats;
}
export fn gizmo_gpu_poison(self: *Context) void {
    self.poisoned = true;
}
export fn gizmo_gpu_device_state(self: *Context, out: *egl.DeviceState) void {
    out.* = egl.deviceState(self.device);
}

export fn gizmo_gpu_device_lost(self: *Context) void {
    _ = self.device.loss.cmpxchgStrong(0, 1, .release, .monotonic);
}

export fn gizmo_gpu_free(self: *Context) u32 {
    const current = egl.Current.save();
    defer current.restore();
    if (self.leased) return egl.failure(error.FrameStillLeased);
    runtime.enter(self.io.io());
    defer runtime.leave();
    if (!self.resources_released) {
        if (self.device.loss.load(.acquire) == 0) {
            self.gpu.api.threadEnter(&self.surface) catch |err| return egl.deviceFailure(self.device, err);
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
        self.gpu.api.egl_context.destroy(self.device.gpu.display) catch |err| return egl.deviceFailure(self.device, err);
        self.context_destroyed = true;
    }
    egl.releaseDevice(self.device) catch |err| return egl.failure(err);
    self.gpu.deinit();
    self.grid.deinit(alloc);
    alloc.destroy(self.grid);
    self.discovery.deinit();
    self.library.deinit();
    if (self.preedit) |p| p.deinit(alloc);
    self.seen.deinit(alloc);
    self.saved.deinit(alloc);
    alloc.free(self.pixels);
    for (self.highlights.items) |*h| h.deinit(alloc);
    self.highlights.deinit(alloc);
    self.io.deinit();
    alloc.destroy(self);
    return 0;
}
