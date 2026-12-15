use super::staging::replace;
use std::path::Path;

pub(super) fn enable_context(stage: &Path) {
    // VT 1.1.0 recognizes OSC 3008 but drops it at stream dispatch. Use
    // Ghostty's bounded extension callback for terminals opting into capture.
    // Leave the standalone OSC parser and terminals without capture unchanged.
    replace(
        stage,
        "src/terminal/osc.zig",
        "    unknown_max_bytes: usize,",
        "    unknown_max_bytes: usize,\n    forward_context: bool = false,",
    );
    replace(
        stage,
        "src/terminal/c/terminal.zig",
        "            wrapper.stream.parser.osc_parser.unknown_max_bytes = max_bytes;",
        "            wrapper.stream.parser.osc_parser.unknown_max_bytes = max_bytes;\n            wrapper.stream.parser.osc_parser.forward_context = max_bytes != 0;",
    );
    replace(
        stage,
        "src/terminal/osc.zig",
        "                '8' => self.state = .@\"3008\",",
        "                '8' => if (self.forward_context) self.unknownOrInvalid(c) else { self.state = .@\"3008\"; },",
    );
}

pub(super) fn adapt_snapshot(stage: &Path) {
    replace(
        stage,
        "src/terminal/c/terminal.zig",
        "    effects: Effects = .{},",
        "    effects: Effects = .{},\n    gpu_hold_epoch: u64 = 0,\n    gpu_hold_start: ?std.Io.Timestamp = null,\n    gpu_hold_clock_failed: bool = false,",
    );
    replace(
        stage,
        "src/terminal/c/terminal.zig",
        "        const func = wrapper.effects.render_hold orelse return;",
        "        wrapper.gpu_hold_clock_failed = false;\n        if (held) {\n            wrapper.gpu_hold_epoch +%= 1;\n            if (@import(\"../../gizmo_runtime.zig\").monotonic()) |stamp| {\n                wrapper.gpu_hold_start = stamp;\n            } else |_| {\n                wrapper.gpu_hold_start = null;\n                wrapper.gpu_hold_clock_failed = true;\n            }\n        } else wrapper.gpu_hold_start = null;\n        const func = wrapper.effects.render_hold orelse return;",
    );
    replace(
        stage,
        "src/terminal/c/render.zig",
        "const RenderStateWrapper = struct {",
        "pub const RenderStateWrapper = struct {",
    );
    replace(
        stage,
        "src/terminal/c/render.zig",
        "    state: renderpkg.RenderState = .empty,",
        "    state: renderpkg.RenderState = .empty,\n    generations: std.ArrayList(u64) = .empty,\n    saved: std.ArrayList(bool) = .empty,\n    revision: u64 = 0,\n    full_generation: u64 = 0,",
    );
    replace(
        stage,
        "src/terminal/c/render.zig",
        "    state.state.deinit(alloc);",
        "    state.generations.deinit(alloc);\n    state.saved.deinit(alloc);\n    state.state.deinit(alloc);",
    );
    replace(
        stage,
        "src/terminal/c/render.zig",
        "    state.state.update(state.alloc, t) catch return .out_of_memory;",
        "    @import(\"../../gizmo_snapshot.zig\").update(state, t) catch return .out_of_memory;",
    );
    replace(
        stage,
        "src/terminal/c/render.zig",
        "    state.state.beginUpdate(state.alloc, t) catch return .out_of_memory;",
        "    @import(\"../../gizmo_snapshot.zig\").update(state, t) catch return .out_of_memory;",
    );
    // GPU highlight arrays are swapped into the canonical capture only for
    // the update. Allocate their storage directly from the renderer allocator,
    // never from canonical row arenas (which can reset between GPU frames).
    replace(
        stage,
        "src/terminal/render.zig",
        "                    var arena = row_arena.promote(alloc);\n                    defer row_arena.* = arena.state;\n                    const arena_alloc = arena.allocator();",
        "                    const shared = @import(\"../gizmo_runtime.zig\").shared_snapshot;\n                    var arena = if (shared) std.heap.ArenaAllocator.init(alloc) else row_arena.promote(alloc);\n                    defer { if (!shared) row_arena.* = arena.state; }\n                    const arena_alloc = if (shared) alloc else arena.allocator();",
    );
}
