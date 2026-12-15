//! One destructive native VT capture, independent consumer generations.
const std = @import("std");
pub fn update(w: anytype, terminal: anytype) !void {
    const old_global = w.state.dirty;
    const old_cursor = w.state.cursor;
    const old_colors = w.state.colors;
    const old_images = w.state.imagePlacementsGeneration();
    const old_len = w.state.row_data.len;
    try w.saved.resize(w.alloc, old_len);
    @memcpy(w.saved.items, w.state.row_data.items(.dirty));
    w.state.clean();
    errdefer w.state.dirty = .full;
    try w.state.update(w.alloc, terminal);
    const len = w.state.row_data.len;
    const full = w.state.dirty == .full or len != old_len;
    const previous = w.generations.items.len;
    try w.generations.resize(w.alloc, len);
    if (len > previous) @memset(w.generations.items[previous..], 0);
    if (full) w.full_generation +%= 1;
    const rows = w.state.row_data.items(.dirty);
    var changed = full or !std.meta.eql(old_cursor, w.state.cursor) or
        !std.meta.eql(old_colors, w.state.colors) or old_images != w.state.imagePlacementsGeneration();
    for (rows, 0..) |*dirty, i| {
        if (full or dirty.*) { w.generations.items[i] +%= 1; changed = true; }
        if (i < old_len) dirty.* = dirty.* or w.saved.items[i];
    }
    if (changed) w.revision +%= 1;
    if (old_global == .full) w.state.dirty = .full else if (old_global == .partial and w.state.dirty == .false) w.state.dirty = .partial;
}