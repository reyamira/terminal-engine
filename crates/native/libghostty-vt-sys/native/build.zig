const std = @import("std");
const Config = @import("src/build/Config.zig");

pub fn build(b: *std.Build) !void {
    const app_version = @import("build.zig.zon").version;
    var cfg = try Config.init(b, .{ .app = app_version, .app_file = app_version, .lib = "1.1.0", .lib_file = "1.1.0" });
    cfg.simd = false;
    cfg.sentry = false;
    cfg.i18n = false;
    cfg.app_runtime = .none;
    cfg.font_backend = .fontconfig_freetype;
    const root = b.createModule(.{ .root_source_file = b.path("src/lib_vt.zig"), .target = cfg.target, .optimize = cfg.optimize, .link_libc = true, .pic = true });
    const general = b.addOptions();
    try cfg.addOptions(general);
    root.addOptions("build_options", general);
    var terminal = cfg.terminalOptions(.lib, cfg.optimize);
    terminal.oniguruma = false;
    terminal.c_abi = true;
    terminal.add(b, root);
    const hb = b.lazyDependency("harfbuzz", .{ .target = cfg.target, .optimize = cfg.optimize }) orelse return;
    const hb_module = hb.module("harfbuzz");
    root.addImport("harfbuzz", hb_module);
    root.addImport("freetype", hb_module.import_table.get("freetype").?);
    const fc = b.lazyDependency("fontconfig", .{ .target = cfg.target, .optimize = cfg.optimize }) orelse return;
    root.addImport("fontconfig", fc.module("fontconfig"));
    const unicode_source = b.dependency("uucode", .{ .build_config_path = b.path("src/build/uucode_config.zig") });
    const tables = unicode_source.namedLazyPath("tables.zig");
    const unicode_dep = b.dependency("uucode", .{ .tables_path = tables, .build_config_path = b.path("src/build/uucode_config.zig") });
    root.addImport("uucode", unicode_dep.module("uucode"));
    const unicode_tables = try @import("src/build/UnicodeTables.zig").init(b, tables);
    unicode_tables.addModuleImport(root);
    inline for (.{ "z2d", "wuffs", "libxev", "oniguruma", "glslang", "spirv_cross", "dcimgui" }) |name| {
        const dep = b.lazyDependency(name, .{ .target = cfg.target, .optimize = cfg.optimize }) orelse return;
        root.addImport(if (std.mem.eql(u8, name, "libxev")) "xev" else name, dep.module(if (std.mem.eql(u8, name, "libxev")) "xev" else name));
        if (comptime std.mem.eql(u8, name, "oniguruma") or std.mem.eql(u8, name, "glslang") or std.mem.eql(u8, name, "spirv_cross") or std.mem.eql(u8, name, "dcimgui")) {
            const library = dep.artifact(name);
            library.root_module.pic = true;
            root.linkLibrary(library);
        }
    }
    const gl = b.lazyDependency("opengl", .{}) orelse return;
    root.addImport("opengl", gl.module("opengl"));
    try @import("translate_c").addImportToModule(b, "stb_c", root, .{ .source = .{ .includes = .{ .files = &.{ .{ .path = "stb_image.h" }, .{ .path = "stb_image_resize.h" } } } }, .target = cfg.target, .optimize = cfg.optimize, .include_paths = &.{b.path("src/stb")} });
    try @import("translate_c").addImportToModule(b, "posix_c", root, .{ .source = .{ .includes = .{ .files = &.{ .{ .path = "errno.h" }, .{ .path = "pwd.h" }, .{ .path = "signal.h" }, .{ .path = "sys/types.h" }, .{ .path = "unistd.h" } } } }, .target = cfg.target, .optimize = cfg.optimize });
    root.addIncludePath(b.path("src/stb"));
    root.addCSourceFiles(.{ .files = &.{"src/gizmo_dmabuf.c"} });
    root.linkSystemLibrary("gbm", .{ .preferred_link_mode = .dynamic });
    root.addCSourceFiles(.{ .files = &.{"src/stb/stb.c"} });
    root.addIncludePath(b.path("vendor/glad/include"));
    root.addCSourceFiles(.{ .files = &.{ "vendor/glad/src/gl.c", "vendor/glad/src/glad_egl.c" } });
    root.link_libcpp = true;
    root.linkSystemLibrary("egl", .{ .preferred_link_mode = .dynamic });
    inline for (.{ "freetype2", "harfbuzz", "fontconfig" }) |name| root.linkSystemLibrary(name, .{ .preferred_link_mode = .dynamic });
    // Zig's shared-library linker resolves the renderer's C++ runtimes.
    // VT exports and the bridge still compile in one module and artifact.
    const lib = b.addLibrary(.{ .name = "ghostty-vt", .linkage = .dynamic, .root_module = root });
    lib.bundle_compiler_rt = true;
    lib.bundle_ubsan_rt = true;
    b.installArtifact(lib);
}
