//! Expose already-parsed OSC 133 options without changing Ghostty's frozen callback ABI.
use super::staging::replace;
use std::path::Path;

pub(super) fn adapt(stage: &Path) {
    replace(
        stage,
        "src/terminal/stream_terminal.zig",
        "    terminfo_name: ?[]const u8 = null,",
        "    terminfo_name: ?[]const u8 = null,\n    semantic_command: ?osc.Command.SemanticPrompt = null,",
    );
    replace(
        stage,
        "src/terminal/stream_terminal.zig",
        "    fn semanticPrompt(self: *Handler, cmd: osc.Command.SemanticPrompt) !void {\n        try self.terminal.semanticPrompt(cmd);",
        "    fn semanticPrompt(self: *Handler, cmd: osc.Command.SemanticPrompt) !void {\n        self.semantic_command = cmd;\n        defer self.semantic_command = null;\n        try self.terminal.semanticPrompt(cmd);",
    );
    replace(
        stage,
        "src/terminal/c/terminal.zig",
        "pub const Terminal = ?*TerminalWrapper;",
        r#"pub const Terminal = ?*TerminalWrapper;

const EngineSemanticMetadata = extern struct {
    aid: lib.String,
    redraw: i32,
    click_mode: i32,
    special_key: i32,
    click_events: i32,
};

pub fn engineSemanticMetadata(terminal_: Terminal, out: *EngineSemanticMetadata) callconv(lib.calling_conv) bool {
    const wrapper = terminal_ orelse return false;
    const cmd = wrapper.stream.handler.semantic_command orelse return false;
    out.* = .{
        .aid = .init(cmd.readOption(.aid) orelse ""),
        .redraw = if (cmd.readOption(.redraw)) |v| switch (v) { .true => 0, .false => 1, .last => 2 } else -1,
        .click_mode = if (cmd.readOption(.cl)) |v| switch (v) { .line => 0, .multiple => 1, .conservative_vertical => 2, .smart_vertical => 3 } else -1,
        .special_key = if (cmd.readOption(.special_key)) |v| @intFromBool(v) else -1,
        .click_events = if (cmd.readOption(.click_events)) |v| switch (v) { .absolute => 0, .relative => 1 } else -1,
    };
    return true;
}
"#,
    );
    replace(
        stage,
        "src/lib_vt.zig",
        "        const c = terminal.c_api;",
        "        const c = terminal.c_api;\n        @export(&@import(\"terminal/c/terminal.zig\").engineSemanticMetadata, .{ .name = \"ghostty_terminal_engine_semantic_metadata\" });",
    );
}
