use super::staging::replace;
use std::{fs, path::Path};

pub(super) fn adapt(stage: &Path) {
    // The adapter borrows the canonical native capture. Upstream still owns
    // all shaping, colors, selection, images, and cell rebuilding.
    replace(
        stage,
        "src/renderer/generic.zig",
        "                try self.terminal_state.beginUpdate(",
        "                if (!@import(\"../gizmo_runtime.zig\").shared_snapshot) try self.terminal_state.beginUpdate(",
    );
    replace(
        stage,
        "src/renderer/generic.zig",
        "            self.terminal_state.endUpdate();",
        "            if (!@import(\"../gizmo_runtime.zig\").shared_snapshot) self.terminal_state.endUpdate();",
    );
    replace(
        stage,
        "src/renderer/generic.zig",
        "            if (self.terminal_state_frame_count >= max_terminal_state_frame_count) {",
        "            if (!@import(\"../gizmo_runtime.zig\").shared_snapshot and self.terminal_state_frame_count >= max_terminal_state_frame_count) {",
    );
    for name in ["raw", "cells", "dirty", "selection", "highlights"] {
        replace(
            stage,
            "src/renderer/generic.zig",
            &format!(
                "const row_{} = row_data.items(.{});",
                match name {
                    "raw" => "raws",
                    "dirty" => "dirty",
                    other => other,
                },
                name
            ),
            &format!(
                "const row_{} = row_data.items(.{})[state.viewportStart()..];",
                match name {
                    "raw" => "raws",
                    "dirty" => "dirty",
                    other => other,
                },
                name
            ),
        );
    }
    replace(
        stage,
        "src/renderer/generic.zig",
        "                if (state.terminal.modes.get(.synchronized_output)) {",
        "                if (!@import(\"../gizmo_runtime.zig\").shared_snapshot and state.terminal.modes.get(.synchronized_output)) {",
    );
    adapt_preedit(stage);
    // Replace app-global I/O with a scoped context, not Ghostty app initialization.
    fs::write(stage.join("src/global.zig"), "const rt = @import(\"gizmo_runtime.zig\");\npub const io = rt.io;\npub const xev = rt.xev;\n").unwrap();
    replace(
        stage,
        "src/apprt.zig",
        "pub const surface = @import(\"apprt/surface.zig\");",
        "pub const surface = @import(\"gizmo_runtime.zig\").surface;",
    );
    replace(
        stage,
        "src/apprt.zig",
        ".lib => embedded,",
        ".lib => @import(\"gizmo_runtime.zig\"),",
    );
    replace(
        stage,
        "src/renderer.zig",
        "pub const Thread = @import(\"renderer/Thread.zig\");",
        "pub const Thread = @import(\"gizmo_runtime.zig\").Thread;",
    );
    // The caller is the sole animation clock. Rendering must not advance its VT.
    let path = stage.join("src/renderer/generic.zig");
    let source = fs::read_to_string(&path).unwrap();
    let start = source
        .find("                self.kitty_animation_next_ms = next: {")
        .expect("pinned animation block");
    let end = start
        + source[start..]
            .find("\n                };")
            .expect("animation block end")
        + "\n                };".len();
    fs::write(path, format!("{}                self.kitty_animation_next_ms = null; // Caller owns animation ticks.{}", &source[..start], &source[end..])).unwrap();
}

fn adapt_preedit(stage: &Path) {
    let path = stage.join("src/renderer/State.zig");
    let source = fs::read_to_string(&path).unwrap();
    let start = source
        .find("pub const Preedit = struct {")
        .expect("pinned preedit state");
    let end = source[start..].find("\n};").expect("preedit state end") + start + "\n};".len();
    fs::write(
        path,
        format!(
            "{}pub const Preedit = @import(\"../gizmo_gpu/preedit.zig\");{}",
            &source[..start],
            &source[end..]
        ),
    )
    .unwrap();

    replace(
        stage,
        "src/renderer/generic.zig",
        "                    state.cols - 1,\n                );",
        "                    state.cols - 1,\n                ) orelse break :preedit null;",
    );
    let path = stage.join("src/renderer/generic.zig");
    let source = fs::read_to_string(&path).unwrap();
    let start = source
        .find("                var x = range.x[0];")
        .expect("pinned preedit loop");
    let end = source[start..]
        .find("\n            }\n\n            // Update that our cells rebuilt")
        .expect("preedit loop end")
        + start;
    let source = format!(
        "{}                self.addPreedit(preedit_v, range, state.colors.foreground) catch |err| {{\n                    log.warn(\"error building preedit err={{}}\", .{{err}});\n                }};{}",
        &source[..start],
        &source[end..]
    );
    let start = source
        .find("        fn addPreeditCell(")
        .expect("pinned preedit painter");
    let end = source[start..]
        .find("\n        /// Sync the atlas")
        .expect("preedit painter end")
        + start;
    fs::write(
        path,
        format!(
            "{}{}\n{}",
            &source[..start],
            include_str!("preedit-render.zig"),
            &source[end..]
        ),
    )
    .unwrap();
}
