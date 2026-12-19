        fn addPreedit(
            self: *Self,
            preedit: renderer.State.Preedit,
            range: PreeditRange,
            screen_fg: terminal.color.RGB,
        ) !void {
            // Feed the normal run iterator the same cell/grapheme representation
            // as terminal text. It owns fallback, HarfBuzz shaping, glyph offsets,
            // emoji presentation, and atlas selection; preedit owns only layout.
            var cells: std.MultiArrayList(terminal.RenderState.Cell) = .empty;
            defer cells.deinit(self.alloc);
            // addGlyph's terminal symbol constraints inspect following cells.
            try cells.resize(self.alloc, self.terminal_state.cols);
            for (0..cells.len) |i| cells.set(i, .{ .raw = .{}, .grapheme = &.{}, .style = .{} });
            var x: usize = range.x[0];
            for (preedit.codepoints[range.cp_offset..]) |cp| {
                cells.set(x, .{
                    .raw = .{
                        .content_tag = if (cp.len == 0) .codepoint else .codepoint_grapheme,
                        .content = .{ .codepoint = .{ .data = cp.codepoint } },
                        .wide = if (cp.wide) .wide else .narrow,
                    },
                    .grapheme = preedit.text[cp.offset..][0..cp.len],
                    .style = .{},
                });
                x += 1;
                if (cp.wide) {
                    cells.set(x, .{ .raw = .{ .wide = .spacer_tail }, .grapheme = &.{}, .style = .{} });
                    x += 1;
                }
            }
            const slice = cells.slice();
            var runs = self.font_shaper.runIterator(.{ .grid = self.font_grid, .cells = slice });
            runs.i = range.x[0];
            while (try runs.next(self.alloc)) |run| {
                const shaped = self.font_shaper_cache.get(run) orelse cached: {
                    const shaped = try self.font_shaper.shape(run);
                    self.font_shaper_cache.put(self.alloc, run, shaped) catch |err| {
                        log.warn("error caching preedit shaping results err={}", .{err});
                    };
                    break :cached shaped;
                };
                // Match ordinary terminal paint order, including wide tails.
                var i: usize = 0;
                for (run.offset..@as(usize, run.offset) + run.cells) |column| {
                    try self.addUnderline(@intCast(column), range.y, .single, screen_fg, 255);
                    while (i < shaped.len and run.offset + shaped[i].x == column) : (i += 1) {
                        try self.addGlyph(
                            @intCast(column),
                            range.y,
                            self.terminal_state.cols,
                            slice.items(.raw),
                            shaped[i],
                            run,
                            screen_fg,
                            255,
                        );
                    }
                }
            }
        }
