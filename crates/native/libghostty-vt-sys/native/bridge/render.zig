const std = @import("std");
const renderer = @import("../renderer.zig");
const terminal_c = @import("../terminal/c/terminal.zig");
const render_c = @import("../terminal/c/render.zig");
const config = @import("../config.zig");
const runtime = @import("../gizmo_runtime.zig");
const gl = @import("opengl");
const alloc = std.heap.page_allocator;
const egl = @import("device.zig");
const producer = @import("context.zig");

const Appearance = extern struct {
    background_opacity: f64,
    cursor_opacity: f64,
    minimum_contrast: f32,
    background_opacity_cells: u32,
    selection_foreground: u32,
    selection_background: u32,
    search_foreground: u32,
    search_background: u32,
    search_selected_foreground: u32,
    search_selected_background: u32,
};
const ImeRect = extern struct { x: u32 = 0, y: u32 = 0, width: u32 = 0, height: u32 = 0 };

fn styleColor(value: u32) !?config.Config.TerminalColor {
    return switch (value) {
        0 => null,
        1 => .@"cell-foreground",
        2 => .@"cell-background",
        0x01000000...0x01ffffff => .{ .color = .{ .r = @truncate(value >> 16), .g = @truncate(value >> 8), .b = @truncate(value) } },
        else => error.InvalidColor,
    };
}
export fn gizmo_gpu_appearance(self: *producer.Context, options: *const Appearance) u32 {
    if (!std.math.isFinite(options.background_opacity) or options.background_opacity < 0 or options.background_opacity > 1 or
        !std.math.isFinite(options.cursor_opacity) or options.cursor_opacity < 0 or options.cursor_opacity > 1 or
        !std.math.isFinite(options.minimum_contrast) or options.minimum_contrast < 1 or options.minimum_contrast > 21 or
        options.background_opacity_cells > 1) return egl.failure(error.InvalidAppearance);
    producer.requireMutable(self) catch |err| return egl.failure(err);
    runtime.enter(self.io.io());
    defer runtime.leave();
    var cfg: config.Config = .{ ._arena = .init(alloc) };
    defer cfg.deinit();
    cfg.@"scroll-to-bottom".output = false;
    cfg.@"background-opacity" = options.background_opacity;
    cfg.@"background-opacity-cells" = options.background_opacity_cells != 0;
    cfg.@"cursor-opacity" = options.cursor_opacity;
    cfg.@"minimum-contrast" = options.minimum_contrast;
    cfg.@"selection-foreground" = styleColor(options.selection_foreground) catch |err| return egl.failure(err);
    cfg.@"selection-background" = styleColor(options.selection_background) catch |err| return egl.failure(err);
    if (styleColor(options.search_foreground) catch |err| return egl.failure(err)) |v| cfg.@"search-foreground" = v;
    if (styleColor(options.search_background) catch |err| return egl.failure(err)) |v| cfg.@"search-background" = v;
    if (styleColor(options.search_selected_foreground) catch |err| return egl.failure(err)) |v| cfg.@"search-selected-foreground" = v;
    if (styleColor(options.search_selected_background) catch |err| return egl.failure(err)) |v| cfg.@"search-selected-background" = v;
    var derived = renderer.Renderer.DerivedConfig.init(alloc, &cfg) catch |err| return egl.failure(err);
    // These options leave shaders, blending and background images unchanged.
    // changeConfig can fail only before transferring ownership in this subset.
    self.gpu.changeConfig(&derived) catch |err| {
        derived.deinit();
        return egl.failure(err);
    };
    self.local_dirty = true;
    return 0;
}
export fn gizmo_gpu_preedit(self: *producer.Context, text: [*]const u8, len: usize) u32 {
    const view = std.unicode.Utf8View.init(text[0..len]) catch |err| return egl.failure(err);
    producer.requireMutable(self) catch |err| return egl.failure(err);
    var codepoints: std.ArrayList(renderer.State.Preedit.Codepoint) = .empty;
    defer codepoints.deinit(alloc);
    var it = view.iterator();
    while (it.nextCodepoint()) |cp| {
        const width = @import("../unicode/main.zig").table.get(cp).width;
        if (width <= 0) continue;
        codepoints.append(alloc, .{ .codepoint = cp, .wide = width >= 2 }) catch |err| return egl.failure(err);
    }
    const replacement: ?renderer.State.Preedit = if (codepoints.items.len == 0) null else .{
        .codepoints = codepoints.toOwnedSlice(alloc) catch |err| return egl.failure(err),
    };
    if (self.preedit) |p| p.deinit(alloc);
    self.preedit = replacement;
    self.local_dirty = true;
    return 0;
}
export fn gizmo_gpu_ime_rect(self: *const producer.Context, snapshot: render_c.RenderState, out: *ImeRect, visible: *bool) u32 {
    out.* = .{};
    visible.* = false;
    const state = &(snapshot orelse return egl.failure(error.NullSnapshot)).state;
    const cursor = state.cursor.viewport orelse return 0;
    if (state.cols == 0 or state.rows == 0 or cursor.x >= state.cols or cursor.y >= state.rows) return 0;
    const x = if (self.preedit) |p| @min(state.cols - 1, p.range(cursor.x, state.cols - 1).end) else cursor.x;
    out.* = .{ .x = std.math.mul(u32, x, self.grid.metrics.cell_width) catch return egl.failure(error.InvalidSize), .y = std.math.mul(u32, cursor.y, self.grid.metrics.cell_height) catch return egl.failure(error.InvalidSize), .width = self.grid.metrics.cell_width, .height = self.grid.metrics.cell_height };
    visible.* = true;
    return 0;
}
const FlatHighlight = @import("../terminal/highlight.zig").Flattened;
fn highlightEqual(a: FlatHighlight, b: FlatHighlight) bool {
    if (a.top_x != b.top_x or a.bot_x != b.bot_x or a.chunks.len != b.chunks.len) return false;
    const aa = a.chunks.slice();
    const bb = b.chunks.slice();
    inline for (.{ .node, .serial, .start, .end }) |field| {
        if (!std.mem.eql(@TypeOf(aa.items(field)[0]), aa.items(field), bb.items(field))) return false;
    }
    return true;
}
fn replaceSearch(self: *producer.Context, matches: []const FlatHighlight, selected: ?FlatHighlight) !void {
    const old: []const FlatHighlight = if (self.gpu.search_matches) |m| m.matches else &.{};
    var equal = old.len == matches.len;
    if (equal) {
        for (old, matches) |a, b| {
            if (!highlightEqual(a, b)) {
                equal = false;
                break;
            }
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
export fn gizmo_gpu_search(self: *producer.Context, handle: terminal_c.Terminal, search: @import("../terminal/c/search.zig").Search) u32 {
    producer.requireMutable(self) catch |err| return egl.failure(err);
    runtime.enter(self.io.io());
    defer runtime.leave();
    var matches: []const FlatHighlight = &.{};
    var selected: ?FlatHighlight = null;
    if (search) |wrapper| {
        if (wrapper.terminal != handle or handle == null) return egl.failure(error.WrongSearchTerminal);
        if (wrapper.search) |*s| {
            matches = s.viewportMatches() catch |err| return egl.failure(err);
            if (s.activeScreenSearch()) |ss| selected = ss.selectedMatch();
        }
    }
    replaceSearch(self, matches, selected) catch |err| return egl.failure(err);
    return 0;
}
export fn gizmo_gpu_copy_search(self: *const producer.Context, destination: *producer.Context) u32 {
    replaceSearch(destination, if (self.gpu.search_matches) |m| m.matches else &.{}, if (self.gpu.search_selected_match) |m| m.match else null) catch |err| return egl.failure(err);
    return 0;
}
export fn gizmo_gpu_detach(self: *producer.Context) u32 {
    producer.requireMutable(self) catch |err| return egl.failure(err);
    runtime.enter(self.io.io());
    defer runtime.leave();
    replaceSearch(self, &.{}, null) catch |err| return egl.failure(err);
    if (self.preedit) |p| p.deinit(alloc);
    self.preedit = null;
    for (self.highlights.items) |*h| h.deinit(alloc);
    self.highlights.clearRetainingCapacity();
    self.seen.clearRetainingCapacity();
    self.saved.clearRetainingCapacity();
    self.revision = null;
    self.full_generation = null;
    self.latest = .{};
    self.local_dirty = true;
    return 0;
}

export fn gizmo_terminal_mouse_motion_tracking(handle: terminal_c.Terminal, out: *bool) u32 {
    out.* = false;
    const wrapper = handle orelse return egl.failure(error.NullTerminal);
    out.* = wrapper.terminal.flags.mouse_event == .any;
    return 0;
}
const HoldState = extern struct { epoch: u64 = 0, elapsed_ns: u64 = 0 };
export fn gizmo_gpu_hold_state(handle: terminal_c.Terminal, out: *HoldState) u32 {
    out.* = .{};
    const wrapper = handle orelse return egl.failure(error.NullTerminal);
    out.epoch = wrapper.gpu_hold_epoch;
    if (wrapper.gpu_hold_clock_failed) return egl.failure(error.MonotonicClockFailed);
    if (wrapper.gpu_hold_start) |start| {
        const now = runtime.monotonic() catch |err| return egl.failure(err);
        out.elapsed_ns = @intCast(@min(std.math.maxInt(u64), @max(0, start.durationTo(now).nanoseconds)));
    }
    return 0;
}

export fn gizmo_gpu_render(self: *producer.Context, handle: terminal_c.Terminal, snapshot: render_c.RenderState, blink: bool, out: *producer.Frame) u32 {
    const current = egl.Current.save();
    defer current.restore();
    out.* = .{};
    self.stats.requests += 1;
    egl.requireDevice(self.device) catch |err| return egl.failure(err);
    if (self.resources_released) return egl.failure(error.CleanupPending);
    if (self.poisoned) return egl.failure(error.Poisoned);
    if (self.leased) return egl.failure(error.FrameStillLeased);
    runtime.enter(self.io.io());
    defer runtime.leave();
    render(self, handle, snapshot orelse return egl.failure(error.NullSnapshot), blink, out) catch |err| {
        self.poisoned = true;
        self.stats.failures += 1;
        return egl.deviceFailure(self.device, err);
    };
    return 0;
}
fn render(self: *producer.Context, handle: terminal_c.Terminal, snapshot: *render_c.RenderStateWrapper, blink: bool, out: *producer.Frame) !void {
    const terminal = terminal_c.zigTerminal(handle) orelse return error.NullTerminal;
    if (!self.local_dirty and self.revision == snapshot.revision and self.blink == blink) {
        self.stats.skipped += 1;
        return;
    }
    const width = try std.math.mul(u32, terminal.cols, self.grid.metrics.cell_width);
    const height = try std.math.mul(u32, terminal.rows, self.grid.metrics.cell_height);
    try self.limits.validate(width, height);
    try self.gpu.api.threadEnter(&self.surface);
    defer self.gpu.api.threadExit();
    gl.glad.loss = &self.device.loss;
    try egl.checkReset(self.device, self.reset);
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
    try egl.requireDevice(self.device);
    try egl.checkReset(self.device, self.reset);
    if (self.notifications.health == .unhealthy) return error.UnhealthyFrame;
    self.revision = snapshot.revision;
    self.full_generation = snapshot.full_generation;
    @memcpy(self.seen.items, snapshot.generations.items);
    self.blink = blink;
    self.local_dirty = false;
    const frame = self.gpu.takeFrame() orelse {
        self.stats.skipped += 1;
        return;
    };
    self.frame = frame;
    const texture = switch (frame) {
        .texture => |v| v,
        else => return error.UnexpectedReadback,
    };
    self.generation +%= 1;
    self.leased = true;
    self.stats.draws += 1;
    self.stats.leases += 1;
    self.stats.producer_fences += 1;
    out.* = .{ .texture = texture.id, .width = texture.width, .height = texture.height, .generation = self.generation, .device = self.device.id, .context = self.identity };
    self.latest = out.*;
}
export fn gizmo_gpu_lease_latest(self: *producer.Context, out: *producer.Frame) u32 {
    out.* = .{};
    egl.requireDevice(self.device) catch |err| return egl.failure(err);
    if (self.resources_released or self.poisoned or self.leased) return egl.failure(error.IncompatibleFrame);
    if (self.latest.texture == 0) return 0;
    const current = egl.Current.save();
    defer current.restore();
    runtime.enter(self.io.io());
    defer runtime.leave();
    self.gpu.api.threadEnter(&self.surface) catch |err| return egl.deviceFailure(self.device, err);
    defer self.gpu.api.threadExit();
    gl.glad.loss = &self.device.loss;
    egl.checkReset(self.device, self.reset) catch |err| return egl.deviceFailure(self.device, err);
    const fence = gl.glad.context.FenceSync.?(gl.c.GL_SYNC_GPU_COMMANDS_COMPLETE, 0) orelse return egl.failure(error.FenceFailed);
    gl.glad.context.Flush.?();
    self.frame = .{ .texture = .{ .id = self.latest.texture, .width = self.latest.width, .height = self.latest.height, .fence = fence } };
    self.leased = true;
    self.stats.leases += 1;
    self.stats.producer_fences += 1;
    out.* = self.latest;
    return 0;
}

export fn gizmo_gpu_release(self: *producer.Context, consumer: gl.c.GLsync) u32 {
    const current = egl.Current.save();
    defer current.restore();
    if (!self.leased) return egl.failure(error.NoLease);
    if (self.device.loss.load(.acquire) != 0) {
        // The driver owns all old names and fences until context destruction.
        // Do not wait, delete a sync, or enter a context in a lost generation.
        self.frame = null;
        self.leased = false;
        self.stats.releases += 1;
        return 0;
    }
    runtime.enter(self.io.io());
    defer runtime.leave();
    self.gpu.api.threadEnter(&self.surface) catch |err| {
        self.poisoned = true;
        return egl.deviceFailure(self.device, err);
    };
    defer self.gpu.api.threadExit();
    gl.glad.loss = &self.device.loss;
    egl.checkReset(self.device, self.reset) catch |err| return egl.deviceFailure(self.device, err);
    if (consumer) |_| {
        gl.glad.context.WaitSync.?(consumer, 0, gl.c.GL_TIMEOUT_IGNORED);
        egl.checkReset(self.device, self.reset) catch |err| return egl.deviceFailure(self.device, err);
        gl.glad.context.DeleteSync.?(consumer);
        self.stats.consumer_fences += 1;
        self.stats.waits += 1;
    }
    if (self.frame) |frame| frame.deinit();
    self.frame = null;
    self.leased = false;
    self.stats.releases += 1;
    return 0;
}
