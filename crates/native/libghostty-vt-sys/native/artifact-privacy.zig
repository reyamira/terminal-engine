//! Publication-only policy for every compiled input of the pinned native build.
const std = @import("std");

pub fn apply(b: *std.Build) void {
    const encoded = b.option([]const u8, "terminal-engine-cflags", "Native artifact source-path mapping flags") orelse
        @panic("private native builds require -Dterminal-engine-cflags");
    var flags: std.ArrayList([]const u8) = .empty;
    var parts = std.mem.splitScalar(u8, encoded, 0x1f);
    while (parts.next()) |flag| {
        if (flag.len != 0) flags.append(b.allocator, flag) catch @panic("OOM");
    }
    var steps: std.array_hash_map.Auto(*std.Build.Step, void) = .empty;
    var modules: std.array_hash_map.Auto(*std.Build.Module, void) = .empty;
    steps.put(b.allocator, b.getInstallStep(), {}) catch @panic("OOM");
    var index: usize = 0;
    while (index < steps.count()) : (index += 1) {
        const step = steps.keys()[index];
        for (step.dependencies.items) |dependency| {
            steps.put(b.allocator, dependency, {}) catch @panic("OOM");
        }
        const compile = step.cast(std.Build.Step.Compile) orelse continue;
        for (compile.root_module.getGraph().modules) |module| {
            const entry = modules.getOrPut(b.allocator, module) catch @panic("OOM");
            if (entry.found_existing) continue;
            // Zig has no source-prefix mapping option. Omit its debug paths,
            // but preserve optimization, target, CPU and unwind settings.
            module.strip = true;
            for (module.link_objects.items) |object| {
                switch (object) {
                    .other_step => |other| steps.put(b.allocator, &other.step, {}) catch @panic("OOM"),
                    .c_source_file => |source| source.flags = std.mem.concat(b.allocator, []const u8, &.{ source.flags, flags.items }) catch @panic("OOM"),
                    .c_source_files => |sources| sources.flags = std.mem.concat(b.allocator, []const u8, &.{ sources.flags, flags.items }) catch @panic("OOM"),
                    else => {},
                }
            }
        }
    }
}
