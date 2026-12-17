use super::*;
use crate::terminal::Terminal;

/// Guards the `set_dirty` → `update` → `dirty()` round-trip. If
/// `Snapshot::set(value: &T)` calls `from_ref(&value)`, the result has
/// type `*const &T` (a pointer to the local reference), not `*const T`.
/// C reads stack-address bytes into the dirty field, the next `update`
/// propagates them, and `dirty()` fails enum decoding.
#[test]
fn dirty_decodes_after_set_dirty_then_update() {
    let terminal = Terminal::new(8, 3).unwrap();
    let mut state = RenderState::new().unwrap();

    state
        .update(&terminal)
        .unwrap()
        .set_dirty(Dirty::Clean)
        .unwrap();

    assert!(state.update(&terminal).unwrap().dirty().is_ok());
}

/// Build the expected bulk cursor from the individual getters.
fn cursor_from_getters(snapshot: &Snapshot<'_, '_>) -> Cursor {
    Cursor {
        viewport: snapshot.cursor_viewport().unwrap(),
        visible: snapshot.cursor_visible().unwrap(),
        blinking: snapshot.cursor_blinking().unwrap(),
        password_input: snapshot.cursor_password_input().unwrap(),
        visual_style: snapshot.cursor_visual_style().unwrap(),
    }
}

#[test]
fn bulk_cursor_matches_individual_getters() {
    let mut terminal = Terminal::new(8, 2).unwrap();
    let mut state = RenderState::new().unwrap();

    // Default cursor after writing a narrow character.
    terminal.vt_write(b"hi");
    let snapshot = state.update(&terminal).unwrap();
    let cursor = snapshot.cursor().unwrap();
    assert_eq!(cursor, cursor_from_getters(&snapshot));
    assert_eq!(
        cursor.viewport,
        Some(CursorViewport {
            x: 2,
            y: 0,
            at_wide_tail: false
        })
    );

    // Hidden blinking bar cursor on the tail of a wide character.
    terminal.vt_write("\x1b[?25l\x1b[5 q\r\n中\x1b[2G".as_bytes());
    let snapshot = state.update(&terminal).unwrap();
    let cursor = snapshot.cursor().unwrap();
    assert_eq!(cursor, cursor_from_getters(&snapshot));
    assert!(!cursor.visible);
    assert_eq!(cursor.visual_style, CursorStyle::Bar);
    assert_eq!(
        cursor.viewport,
        Some(CursorViewport {
            x: 1,
            y: 1,
            at_wide_tail: true
        })
    );

    // Scrolling the cursor out of the viewport leaves no position.
    terminal.vt_write(b"\r\n\r\n\r\n");
    terminal
        .scroll_viewport(crate::terminal::ScrollViewport::Top)
        .unwrap();
    let snapshot = state.update(&terminal).unwrap();
    let cursor = snapshot.cursor().unwrap();
    assert_eq!(cursor, cursor_from_getters(&snapshot));
    assert_eq!(cursor.viewport, None);
}

/// Collect the viewport rows returned by `next_dirty`.
fn dirty_rows<'alloc>(rows: &mut RowIterator<'alloc>, snapshot: &Snapshot<'alloc, '_>) -> Vec<u16> {
    let mut iteration = rows.update(snapshot).unwrap();
    let mut ys = Vec::new();
    while let Some((y, _)) = iteration.next_dirty() {
        ys.push(y);
    }
    ys
}

#[test]
fn next_dirty_follows_global_and_row_dirty_state() {
    let mut terminal = Terminal::new(8, 3).unwrap();
    // Park the cursor on the row we write to below: moving the cursor
    // also dirties the row it leaves.
    terminal.vt_write(b"\x1b[2;1H");
    let mut state = RenderState::new().unwrap();
    let mut rows = RowIterator::new().unwrap();

    // The first update is fully dirty, so every row is returned.
    let snapshot = state.update(&terminal).unwrap();
    assert_eq!(snapshot.dirty().unwrap(), Dirty::Full);
    assert_eq!(dirty_rows(&mut rows, &snapshot), [0, 1, 2]);

    // Once clean, nothing is returned.
    snapshot.clean().unwrap();
    assert_eq!(snapshot.dirty().unwrap(), Dirty::Clean);
    assert_eq!(dirty_rows(&mut rows, &snapshot), [] as [u16; 0]);
    // Cleaning is idempotent.
    snapshot.clean().unwrap();

    // Changing one row only makes that row dirty.
    terminal.vt_write(b"x");
    let snapshot = state.update(&terminal).unwrap();
    assert_eq!(snapshot.dirty().unwrap(), Dirty::Partial);
    assert_eq!(dirty_rows(&mut rows, &snapshot), [1]);
}

/// Collect the viewport y of every row an iteration visits, along with
/// the positions `next_dirty` reports for them.
fn row_positions<'alloc>(
    rows: &mut RowIterator<'alloc>,
    snapshot: &Snapshot<'alloc, '_>,
) -> (Vec<i32>, Vec<u16>) {
    let mut viewport_ys = Vec::new();
    let mut iteration = rows.update(snapshot).unwrap();
    while let Some(row) = iteration.next() {
        viewport_ys.push(row.viewport_y().unwrap());
    }
    (viewport_ys, dirty_rows(rows, snapshot))
}

/// An overscan as `(above, below)`, since the FFI struct can't be compared.
fn sides(overscan: Overscan) -> (u16, u16) {
    (overscan.above, overscan.below)
}

#[test]
fn overscan_request_defaults_to_none_and_round_trips() {
    let mut state = RenderState::new().unwrap();
    assert_eq!(sides(state.overscan_request().unwrap()), (0, 0));

    let request = Overscan { above: 2, below: 1 };
    state.set_overscan(request).unwrap();
    assert_eq!(sides(state.overscan_request().unwrap()), (2, 1));
}

#[test]
fn overscan_captures_only_rows_that_exist() {
    let mut terminal = Terminal::new(8, 3).unwrap();
    for _ in 0..10 {
        terminal.vt_write(b"x\r\n");
    }
    let mut state = RenderState::new().unwrap();
    let mut rows = RowIterator::new().unwrap();

    // Without overscan, only the viewport is visited, and the position
    // from `next_dirty` is the viewport y.
    let snapshot = state.update(&terminal).unwrap();
    assert_eq!(sides(snapshot.overscan().unwrap()), (0, 0));
    assert_eq!(
        row_positions(&mut rows, &snapshot),
        (vec![0, 1, 2], vec![0, 1, 2])
    );

    // At the bottom, there is nothing below the viewport to capture.
    state.set_overscan(Overscan { above: 1, below: 1 }).unwrap();
    let snapshot = state.update(&terminal).unwrap();
    assert_eq!(snapshot.rows().unwrap(), 3);
    assert_eq!(sides(snapshot.overscan().unwrap()), (1, 0));
    // `next_dirty` counts from the highest captured row instead.
    assert_eq!(
        row_positions(&mut rows, &snapshot),
        (vec![-1, 0, 1, 2], vec![0, 1, 2, 3])
    );

    // At the top, there is nothing above it.
    terminal
        .scroll_viewport(crate::terminal::ScrollViewport::Top)
        .unwrap();
    let snapshot = state.update(&terminal).unwrap();
    assert_eq!(sides(snapshot.overscan().unwrap()), (0, 1));
    assert_eq!(
        row_positions(&mut rows, &snapshot),
        (vec![0, 1, 2, 3], vec![0, 1, 2, 3])
    );
}

/// Collect the id of every row an iteration visits.
fn row_ids<'alloc>(rows: &mut RowIterator<'alloc>, snapshot: &Snapshot<'alloc, '_>) -> Vec<RowId> {
    let mut ids = Vec::new();
    let mut iteration = rows.update(snapshot).unwrap();
    while let Some(row) = iteration.next() {
        ids.push(row.id().unwrap());
    }
    ids
}

#[test]
fn row_ids_follow_rows_as_the_viewport_scrolls() {
    let mut terminal = Terminal::new(8, 3).unwrap();
    for _ in 0..10 {
        terminal.vt_write(b"x\r\n");
    }
    let mut state = RenderState::new().unwrap();
    let mut rows = RowIterator::new().unwrap();

    let before = row_ids(&mut rows, &state.update(&terminal).unwrap());
    // Every row has its own id, and it doesn't change without a reason.
    assert!(before[0] != before[1] && before[1] != before[2] && before[0] != before[2]);
    assert_eq!(
        row_ids(&mut rows, &state.update(&terminal).unwrap()),
        before
    );

    // Scrolling up by one moves each row one position down, keeping its id.
    terminal
        .scroll_viewport(crate::terminal::ScrollViewport::Delta(-1))
        .unwrap();
    let after = row_ids(&mut rows, &state.update(&terminal).unwrap());
    assert_eq!(after[1..], before[..2]);
    assert!(!before.contains(&after[0]));

    // With overscan, the row scrolled out below is still captured under
    // the same id.
    state.set_overscan(Overscan { above: 0, below: 1 }).unwrap();
    let overscanned = row_ids(&mut rows, &state.update(&terminal).unwrap());
    assert_eq!(overscanned[..3], after);
    assert_eq!(overscanned[3], before[2]);
}

#[test]
fn cells_raw_matches_cell_iteration_and_outlives_the_row() {
    let mut terminal = Terminal::new(4, 2).unwrap();
    terminal.vt_write(b"ab\r\ncd");
    let mut state = RenderState::new().unwrap();
    let snapshot = state.update(&terminal).unwrap();
    let mut rows = RowIterator::new().unwrap();
    let mut cells = CellIterator::new().unwrap();
    let mut iteration = rows.update(&snapshot).unwrap();

    let row = iteration.next().unwrap();
    let first_row = row.cells_raw().unwrap();
    assert_eq!(first_row.len(), 4);
    let mut expected = Vec::new();
    let mut cell_iteration = cells.update(row).unwrap();
    while let Some(cell) = cell_iteration.next() {
        expected.push(cell.raw_cell().unwrap());
    }

    // The raw cells stay usable after advancing to the next row.
    let second_row = iteration.next().unwrap().cells_raw().unwrap();
    let first_row: Vec<_> = first_row.collect();
    assert_eq!(first_row, expected);
    let codepoints =
        |cells: &[Cell]| -> Vec<char> { cells.iter().map(|c| c.codepoint().unwrap()).collect() };
    assert_eq!(codepoints(&first_row), ['a', 'b', '\0', '\0']);
    assert_eq!(
        codepoints(&second_row.collect::<Vec<_>>()),
        ['c', 'd', '\0', '\0']
    );
}

#[test]
fn cell_get_multi_matches_scalar_getters() {
    use crate::screen::{CellContentTag, CellSemanticContent, CellWide, cell};

    let mut terminal = Terminal::new(8, 1).unwrap();
    // Keep styling and hyperlink flags independent to catch swapped outputs.
    terminal.vt_write(
        "a\x1b[1mB\x1b[0m\x1b]8;;https://example.com\x1b\\c\x1b]8;;\x1b\\界e\u{301}\x1b[1\"q\x1b]133;P;k=i\x07P".as_bytes(),
    );
    let mut state = RenderState::new().unwrap();
    let snapshot = state.update(&terminal).unwrap();
    let mut rows = RowIterator::new().unwrap();
    let mut iteration = rows.update(&snapshot).unwrap();
    let cells: Vec<_> = iteration.next().unwrap().cells_raw().unwrap().collect();
    for cell in &cells {
        // Deliberately reorder the queries, including a duplicate key.
        let (hyperlink, codepoint, tag, styling, wide, style, text, protected, semantic, duplicate) =
            cell.get_multi((
                cell::HasHyperlink,
                cell::Codepoint,
                cell::ContentTag,
                cell::HasStyling,
                cell::Wide,
                cell::StyleId,
                cell::HasText,
                cell::Protected,
                cell::SemanticContent,
                cell::Codepoint,
            ))
            .unwrap();
        assert_eq!(
            (
                codepoint, tag, wide, text, styling, style, hyperlink, protected, semantic
            ),
            (
                cell.codepoint().unwrap(),
                cell.content_tag().unwrap(),
                cell.wide().unwrap(),
                cell.has_text().unwrap(),
                cell.has_styling().unwrap(),
                cell.style_id().unwrap(),
                cell.has_hyperlink().unwrap(),
                cell.is_protected().unwrap(),
                cell.semantic_content().unwrap()
            )
        );
        assert_eq!(duplicate, codepoint);
        assert_eq!(cell.get_multi((cell::Codepoint,)).unwrap(), (codepoint,));
    }
    // Independent expectations catch a shared error in a typed key used
    // by both the named getter and the batch path.
    assert_eq!(
        cells
            .iter()
            .map(|c| c.codepoint().unwrap())
            .collect::<Vec<_>>(),
        ['a', 'B', 'c', '界', '\0', 'e', 'P', '\0']
    );
    assert!(cells[1].has_styling().unwrap());
    assert!(!cells[1].has_hyperlink().unwrap());
    assert!(cells[2].has_hyperlink().unwrap());
    assert!(!cells[2].has_styling().unwrap());
    assert_eq!(cells[3].wide().unwrap(), CellWide::Wide);
    assert_eq!(cells[4].wide().unwrap(), CellWide::SpacerTail);
    assert_eq!(
        cells[5].content_tag().unwrap(),
        CellContentTag::CodepointGrapheme
    );
    assert!(cells[6].is_protected().unwrap());
    assert!(!cells[0].is_protected().unwrap());
    assert_eq!(
        cells[6].semantic_content().unwrap(),
        CellSemanticContent::Prompt
    );
    assert_eq!(
        cells[0].semantic_content().unwrap(),
        CellSemanticContent::Output
    );
}

#[test]
fn cell_get_multi_reads_background_colors() {
    use crate::{
        color::{PaletteIndex, Rgb},
        point::{Coordinate, Point},
        screen::{CellContentTag, cell},
    };

    let mut terminal = Terminal::new(2, 1).unwrap();
    let point = Point::Viewport(Coordinate { x: 0, y: 0 });
    terminal.vt_write(b"\x1b[48;5;173m\x1b[2K");
    let cell = terminal.grid_ref(point).unwrap().cell().unwrap();
    let (palette, tag) = cell
        .get_multi((cell::ColorPalette, cell::ContentTag))
        .unwrap();
    assert_eq!(tag, CellContentTag::BgColorPalette);
    assert_eq!(palette, PaletteIndex(173));

    terminal.vt_write(b"\x1b[48;2;18;52;86m\x1b[2K");
    let cell = terminal.grid_ref(point).unwrap().cell().unwrap();
    let (tag, rgb) = cell.get_multi((cell::ContentTag, cell::ColorRgb)).unwrap();
    assert_eq!(tag, CellContentTag::BgColorRgb);
    assert_eq!(
        rgb,
        Rgb {
            r: 18,
            g: 52,
            b: 86
        }
    );
}

#[test]
fn graphemes_utf8_replaces_the_buffer() {
    let mut terminal = Terminal::new(4, 1).unwrap();
    // An "e" with a combining acute accent, then an empty cell.
    terminal.vt_write("e\u{301}".as_bytes());
    let mut state = RenderState::new().unwrap();
    let snapshot = state.update(&terminal).unwrap();
    let mut rows = RowIterator::new().unwrap();
    let mut cells = CellIterator::new().unwrap();
    let mut iteration = rows.update(&snapshot).unwrap();
    let mut cell_iteration = cells.update(iteration.next().unwrap()).unwrap();

    // Too small for the cluster, and holding leftovers from earlier.
    let mut text = String::from("x");
    cell_iteration.next().unwrap();
    cell_iteration.graphemes_utf8(&mut text).unwrap();
    assert_eq!(text, "e\u{301}");
    cell_iteration.next().unwrap();
    cell_iteration.graphemes_utf8(&mut text).unwrap();
    assert_eq!(text, "");
}

/// Short buffers receive a prefix and the required capacity.
#[test]
fn graphemes_buf_rejects_short_buffer() {
    let mut terminal = Terminal::new(4, 1).unwrap();
    // An "e" with a combining acute accent: two codepoints in one cell.
    terminal.vt_write("e\u{301}".as_bytes());
    let mut state = RenderState::new().unwrap();
    let snapshot = state.update(&terminal).unwrap();
    let mut rows = RowIterator::new().unwrap();
    let mut cells = CellIterator::new().unwrap();
    let mut iteration = rows.update(&snapshot).unwrap();
    let mut cell_iteration = cells.update(iteration.next().unwrap()).unwrap();
    cell_iteration.next().unwrap();

    // One slot short: the prefix is written and the needed size reported.
    let mut short = ['x'];
    assert!(matches!(
        cell_iteration.graphemes_buf(&mut short),
        Err(Error::OutOfSpace { required: 2 })
    ));
    assert_eq!(short, ['e']);

    // Exactly the needed size: filled with base then combining mark.
    let mut exact = ['x'; 2];
    cell_iteration.graphemes_buf(&mut exact).unwrap();
    assert_eq!(exact, ['e', '\u{301}']);
}

/// Every value of one image placement, read through the public getters.
#[derive(Debug, PartialEq, Eq)]
struct Placement {
    protocol: ImageProtocol,
    image_id: u32,
    layer: ImageLayer,
    z: i32,
    viewport: (i32, i32),
    grid: (u32, u32),
    cell_offset: (u32, u32),
    pixel_size: (u32, u32),
    source: (u32, u32, u32, u32),
    kitty_placement_id: Option<u32>,
    kitty_kind: Option<KittyPlacementKind>,
}

/// Collect every placement of the snapshot along with its image
/// generation, which is compared separately.
fn placements<'alloc>(
    images: &mut ImageIterator<'alloc>,
    snapshot: &Snapshot<'alloc, '_>,
) -> Vec<(Placement, u64)> {
    let mut out = Vec::new();
    let mut iteration = images.update(snapshot).unwrap();
    while let Some(p) = iteration.next() {
        out.push((
            Placement {
                protocol: p.protocol().unwrap(),
                image_id: p.image_id().unwrap(),
                layer: p.layer().unwrap(),
                z: p.z().unwrap(),
                viewport: (p.viewport_col().unwrap(), p.viewport_row().unwrap()),
                grid: (p.grid_cols().unwrap(), p.grid_rows().unwrap()),
                cell_offset: (p.cell_offset_x().unwrap(), p.cell_offset_y().unwrap()),
                pixel_size: (p.pixel_width().unwrap(), p.pixel_height().unwrap()),
                source: (
                    p.source_x().unwrap(),
                    p.source_y().unwrap(),
                    p.source_width().unwrap(),
                    p.source_height().unwrap(),
                ),
                kitty_placement_id: p.kitty_placement_id().unwrap(),
                kitty_kind: p.kitty_kind().unwrap(),
            },
            p.image_generation().unwrap(),
        ));
    }
    out
}

#[test]
fn image_iteration_is_empty_without_a_cell_size() {
    let mut terminal = Terminal::new(10, 5).unwrap();
    let mut state = RenderState::new().unwrap();
    let mut images = ImageIterator::new().unwrap();

    // A 1x1 RGB image displayed at the cursor, but no cell size yet.
    terminal.vt_write(b"\x1b_Ga=T,f=24,s=1,v=1,i=1,q=2;////\x1b\\");

    // The image was stored, so an empty list is due to the cell size.
    // Only the check needs the `kitty` wrappers; libghostty stores the
    // image either way.
    #[cfg(feature = "kitty-graphics")]
    assert!(terminal.kitty_graphics().unwrap().image(1).is_some());

    let snapshot = state.update(&terminal).unwrap();
    let generation = snapshot.image_placements_generation().unwrap();
    {
        let mut iteration = images.update(&snapshot).unwrap();
        // Reading before moving to a placement is an error, not garbage.
        assert!(matches!(iteration.image_id(), Err(Error::InvalidValue)));
        assert!(iteration.next().is_none());
        assert!(matches!(iteration.image_id(), Err(Error::InvalidValue)));
    }

    // Once the terminal has a cell size, the same image has something
    // to draw.
    terminal.resize(10, 5, 10, 20).unwrap();
    let snapshot = state.update(&terminal).unwrap();
    assert_ne!(snapshot.image_placements_generation().unwrap(), generation);
    let found = placements(&mut images, &snapshot);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0.image_id, 1);
}

#[test]
fn image_iteration_reports_the_source_rectangle() {
    let mut terminal = Terminal::new(10, 5).unwrap();
    terminal.resize(10, 5, 10, 20).unwrap();
    // Two placements of 2x2 RGB images, each showing part of its image:
    // the right column (x=1, w=1, full height) and the bottom row (y=1,
    // h=1, full width).
    terminal.vt_write(b"\x1b_Ga=T,f=24,s=2,v=2,i=7,x=1,y=0,w=1,h=2,q=2;////////////////\x1b\\");
    terminal.vt_write(b"\x1b_Ga=T,f=24,s=2,v=2,i=8,x=0,y=1,w=2,h=1,q=2;////////////////\x1b\\");

    let mut state = RenderState::new().unwrap();
    let mut images = ImageIterator::new().unwrap();
    let snapshot = state.update(&terminal).unwrap();
    let mut found = placements(&mut images, &snapshot)
        .into_iter()
        .map(|(p, _)| (p.image_id, p.source))
        .collect::<Vec<_>>();
    found.sort_unstable();
    assert_eq!(found, [(7, (1, 0, 1, 2)), (8, (0, 1, 2, 1))]);
}

#[test]
fn image_iteration_reports_a_fixed_placement() {
    let mut terminal = Terminal::new(10, 5).unwrap();
    terminal.resize(10, 5, 10, 20).unwrap();
    // Display a 2x2 RGB image at row 1, column 2, stretched over 4x2
    // cells, with a pixel offset within the first cell and a z-index.
    terminal.vt_write(
        b"\x1b[2;3H\
          \x1b_Ga=T,f=24,s=2,v=2,i=7,p=3,c=4,r=2,X=3,Y=4,z=5,q=2;////////////////\x1b\\",
    );

    let mut state = RenderState::new().unwrap();
    let mut images = ImageIterator::new().unwrap();
    let snapshot = state.update(&terminal).unwrap();
    let found = placements(&mut images, &snapshot);
    assert_eq!(
        found.iter().map(|(p, _)| p).collect::<Vec<_>>(),
        [&Placement {
            protocol: ImageProtocol::Kitty,
            image_id: 7,
            layer: ImageLayer::AboveText,
            z: 5,
            viewport: (2, 1),
            grid: (4, 2),
            cell_offset: (3, 4),
            // The 4x2 cells of 10x20 pixels, less the offset into them.
            pixel_size: (37, 36),
            source: (0, 0, 2, 2),
            kitty_placement_id: Some(3),
            kitty_kind: Some(KittyPlacementKind::Fixed),
        }],
    );

    // The image generation is the one in the terminal's storage, which
    // only the `kitty` wrappers can read.
    #[cfg(feature = "kitty-graphics")]
    {
        let graphics = terminal.kitty_graphics().unwrap();
        let image = graphics.image(7).unwrap();
        assert_eq!(found[0].1, image.generation().unwrap());
    }

    // Place a second image 1 column right of and 2 rows below the first
    // placement (its parent), without a placement ID of its own.
    terminal.vt_write(b"\x1b_Ga=T,f=24,s=1,v=1,i=8,P=7,Q=3,H=1,V=2,q=2;////\x1b\\");
    let snapshot = state.update(&terminal).unwrap();
    let relative = placements(&mut images, &snapshot)
        .into_iter()
        .map(|(p, _)| p)
        .find(|p| p.image_id == 8)
        .unwrap();
    assert_eq!(relative.viewport, (3, 3));
    assert_eq!(relative.kitty_placement_id, Some(0));
    assert_eq!(relative.kitty_kind, Some(KittyPlacementKind::Relative));
}

#[test]
fn image_iteration_reports_a_virtual_placement() {
    let mut terminal = Terminal::new(10, 5).unwrap();
    terminal.resize(10, 5, 10, 10).unwrap();
    // A 1x2 RGB image with a 2x1 virtual placement (U=1), then two
    // placeholder cells (U+10EEEE) for it at row 1, column 3. The
    // foreground color carries the image ID and the underline color
    // the placement ID.
    terminal.vt_write(b"\x1b_Ga=T,t=d,f=24,i=1,p=1,s=1,v=2,U=1,c=2,r=1,q=2;////////\x1b\\");
    terminal.vt_write("\x1b[2;4H\x1b[38;5;1;58;5;1m\u{10EEEE}\u{10EEEE}".as_bytes());

    let mut state = RenderState::new().unwrap();
    let mut images = ImageIterator::new().unwrap();
    let snapshot = state.update(&terminal).unwrap();
    let found = placements(&mut images, &snapshot);
    assert_eq!(
        found.iter().map(|(p, _)| p).collect::<Vec<_>>(),
        [&Placement {
            protocol: ImageProtocol::Kitty,
            image_id: 1,
            // Virtual placements are always z = -1, below the text.
            layer: ImageLayer::BelowText,
            z: -1,
            viewport: (3, 1),
            grid: (2, 1),
            // The 1x2 image is scaled to fit 2x1 cells of 10x10 pixels:
            // 5 pixels wide, centered in the 20 pixel width.
            cell_offset: (8, 0),
            pixel_size: (5, 10),
            source: (0, 0, 1, 2),
            kitty_placement_id: Some(1),
            kitty_kind: Some(KittyPlacementKind::Virtual),
        }],
    );
}

#[test]
fn image_placements_follow_scrolling_and_track_changes() {
    let mut terminal = Terminal::new(10, 5).unwrap();
    terminal.resize(10, 5, 10, 10).unwrap();
    // A 1x1 image stretched over 2x4 cells at the top-left corner.
    terminal.vt_write(b"\x1b_Ga=T,f=24,s=1,v=1,i=1,c=2,r=4,q=2;////\x1b\\");

    let mut state = RenderState::new().unwrap();
    let mut images = ImageIterator::new().unwrap();
    let snapshot = state.update(&terminal).unwrap();
    let generation = snapshot.image_placements_generation().unwrap();
    let found = placements(&mut images, &snapshot);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].0.viewport, found[0].0.grid), ((0, 0), (2, 4)));

    // Text alone leaves the list, and so its generation, unchanged. This
    // also moves the cursor to the bottom row, so each newline below
    // scrolls the screen up by one row.
    terminal.vt_write(b"\x1b[5;5Hhi");
    let snapshot = state.update(&terminal).unwrap();
    assert_eq!(snapshot.image_placements_generation().unwrap(), generation);

    // Scrolling the top two rows away keeps the placement at its full
    // size, starting above the viewport.
    terminal.vt_write(b"\n\n");
    let snapshot = state.update(&terminal).unwrap();
    assert_ne!(snapshot.image_placements_generation().unwrap(), generation);
    let found = placements(&mut images, &snapshot);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].0.viewport, found[0].0.grid), ((0, -2), (2, 4)));
}

#[test]
fn image_layer_follows_the_z_index() {
    let mut terminal = Terminal::new(10, 5).unwrap();
    terminal.resize(10, 5, 10, 10).unwrap();
    // Upstream picks the layer from the Kitty z-index: below
    // `i32::MIN / 2` (-1073741824) is below the backgrounds, from there
    // up to -1 is below the text, and 0 and above is above the text.
    // One 1x1 image per side of each threshold.
    for (id, z) in [(1, -1_073_741_825), (2, -1_073_741_824), (3, -1), (4, 0)] {
        terminal.vt_write(format!("\x1b_Ga=T,f=24,s=1,v=1,i={id},z={z},q=2;////\x1b\\").as_bytes());
    }

    let mut state = RenderState::new().unwrap();
    let mut images = ImageIterator::new().unwrap();
    let snapshot = state.update(&terminal).unwrap();
    let mut found = placements(&mut images, &snapshot)
        .into_iter()
        .map(|(p, _)| (p.image_id, p.z, p.layer))
        .collect::<Vec<_>>();
    found.sort_unstable_by_key(|&(id, ..)| id);
    assert_eq!(
        found,
        [
            (1, -1_073_741_825, ImageLayer::BelowBackground),
            (2, -1_073_741_824, ImageLayer::BelowText),
            (3, -1, ImageLayer::BelowText),
            (4, 0, ImageLayer::AboveText),
        ],
    );
}

#[test]
fn image_iteration_stays_exhausted() {
    let mut terminal = Terminal::new(10, 5).unwrap();
    terminal.resize(10, 5, 10, 10).unwrap();
    terminal.vt_write(b"\x1b_Ga=T,f=24,s=1,v=1,i=1,q=2;////\x1b\\");

    let mut state = RenderState::new().unwrap();
    let mut images = ImageIterator::new().unwrap();
    let snapshot = state.update(&terminal).unwrap();
    let mut iteration = images.update(&snapshot).unwrap();
    assert!(iteration.next().is_some());
    assert!(iteration.next().is_none());
    // Calling `next` again doesn't start over or read past the end.
    assert!(iteration.next().is_none());
    assert!(matches!(iteration.image_id(), Err(Error::InvalidValue)));
}

#[test]
#[cfg(not(miri))]
fn image_iterator_allocation_failure_is_reported() {
    // The iterator is allocated with the given allocator, so one that
    // refuses everything makes creating it fail.
    let capped = crate::alloc::testing::Capped::new(0);
    assert!(matches!(
        ImageIterator::new_in(&capped.allocator()),
        Err(Error::OutOfMemory)
    ));
}

#[test]
#[cfg(all(not(miri), any(target_os = "linux", target_os = "macos")))]
fn image_iterator_uses_its_allocator() {
    // With guard pages, any use of the iterator's memory after libghostty
    // freed it, or freeing it with another allocator, crashes.
    let alloc = crate::alloc::testing::Guard::allocator();
    let mut terminal = Terminal::new(10, 5).unwrap();
    terminal.resize(10, 5, 10, 10).unwrap();
    terminal.vt_write(b"\x1b_Ga=T,f=24,s=1,v=1,i=1,q=2;////\x1b\\");

    let mut state = RenderState::new().unwrap();
    let mut images = ImageIterator::new_in(&alloc).unwrap();
    let snapshot = state.update(&terminal).unwrap();
    let found = placements(&mut images, &snapshot);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0.image_id, 1);

    // Refill the same iterator after another update.
    terminal.vt_write(b"\x1b_Ga=T,f=24,s=1,v=1,i=2,q=2;////\x1b\\");
    let snapshot = state.update(&terminal).unwrap();
    let mut ids = placements(&mut images, &snapshot)
        .into_iter()
        .map(|(p, _)| p.image_id)
        .collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, [1, 2]);
    drop(images);
}
