use super::rectangles;
use qwertty_term_sprite::Metrics;

fn metrics(width: u32, height: u32, baseline: u32) -> Metrics {
    let mut metrics = Metrics::simple(width, height);
    metrics.cell_baseline = baseline;
    metrics.underline_position = baseline;
    metrics
}

fn coverage(
    text: &str,
    underline: &str,
    width: u32,
    height: u32,
    baseline: u32,
) -> (bool, Vec<u8>, Vec<u8>) {
    let mut glyph = vec![0; (width * height) as usize];
    let mut decoration = glyph.clone();
    let supported = rectangles(
        text,
        underline,
        &metrics(width, height, baseline),
        |x, y, w, h, under, alpha| {
            assert!(w > 0 && h > 0);
            assert!(x + w <= width && y + h <= height, "{text:?} {underline:?}");
            let target = if under { &mut decoration } else { &mut glyph };
            for yy in y..y + h {
                for xx in x..x + w {
                    let pixel = &mut target[(yy * width + xx) as usize];
                    assert_eq!(
                        *pixel, 0,
                        "overlapping rectangles for {text:?} {underline:?}"
                    );
                    *pixel = alpha;
                }
            }
        },
    );
    (supported, glyph, decoration)
}

fn pixels(
    text: &str,
    underline: &str,
    width: u32,
    height: u32,
    baseline: u32,
) -> (bool, Vec<bool>, Vec<bool>) {
    let (supported, glyph, decoration) = coverage(text, underline, width, height, baseline);
    (
        supported,
        glyph.into_iter().map(|alpha| alpha >= 128).collect(),
        decoration.into_iter().map(|alpha| alpha >= 128).collect(),
    )
}

fn edges(mask: &[bool], width: u32, height: u32) -> [Vec<bool>; 4] {
    [
        mask[..width as usize].to_vec(),
        (0..height)
            .map(|y| mask[(y * width + width - 1) as usize])
            .collect(),
        mask[((height - 1) * width) as usize..].to_vec(),
        (0..height).map(|y| mask[(y * width) as usize]).collect(),
    ]
}

#[test]
fn box_connections_meet_straight_neighbors_without_seams() {
    for (width, height) in [(7, 13), (10, 22), (11, 23), (20, 44)] {
        for (horizontal, vertical, connectors) in [
            ("─", "│", ["┌", "┐", "└", "┘", "├", "┤", "┬", "┴", "┼"]),
            ("━", "┃", ["┏", "┓", "┗", "┛", "┣", "┫", "┳", "┻", "╋"]),
            ("═", "║", ["╔", "╗", "╚", "╝", "╠", "╣", "╦", "╩", "╬"]),
            ("─", "│", ["╭", "╮", "╰", "╯", "├", "┤", "┬", "┴", "┼"]),
        ] {
            let (_, h, _) = pixels(horizontal, "", width, height, height * 3 / 4);
            let (_, v, _) = pixels(vertical, "", width, height, height * 3 / 4);
            let h = edges(&h, width, height);
            let v = edges(&v, width, height);
            assert_eq!(h[1], h[3]);
            assert_eq!(v[0], v[2]);
            for (connector, directions) in connectors.into_iter().zip([
                [false, true, true, false],
                [false, false, true, true],
                [true, true, false, false],
                [true, false, false, true],
                [true, true, true, false],
                [true, false, true, true],
                [false, true, true, true],
                [true, true, false, true],
                [true, true, true, true],
            ]) {
                let (_, mask, _) = pixels(connector, "", width, height, height * 3 / 4);
                for (side, (actual, connected)) in edges(&mask, width, height)
                    .into_iter()
                    .zip(directions)
                    .enumerate()
                {
                    let expected = if side % 2 == 0 { &v[side] } else { &h[side] };
                    if connected {
                        assert_eq!(
                            &actual, expected,
                            "{connector} side {side} at {width}x{height}"
                        );
                    } else {
                        assert!(!actual.iter().any(|&p| p));
                    }
                }
            }
        }
    }
}

#[test]
fn mixed_weight_junctions_keep_each_connection_weight() {
    for (width, height) in [(7, 13), (10, 22), (11, 23)] {
        for (junction, horizontal, vertical) in [
            ("╪", "═", "│"),
            ("╫", "─", "║"),
            ("┿", "━", "│"),
            ("╂", "─", "┃"),
        ] {
            let (_, mask, _) = pixels(junction, "", width, height, 10);
            let actual = edges(&mask, width, height);
            let (_, h, _) = pixels(horizontal, "", width, height, 10);
            let (_, v, _) = pixels(vertical, "", width, height, 10);
            let h = edges(&h, width, height);
            let v = edges(&v, width, height);
            assert_eq!(actual[0], v[2], "{junction}");
            assert_eq!(actual[1], h[3], "{junction}");
            assert_eq!(actual[2], v[0], "{junction}");
            assert_eq!(actual[3], h[1], "{junction}");
        }
    }
}

#[test]
fn blocks_cover_the_cell_and_shades_preserve_density() {
    for (width, height) in [(7, 13), (10, 22), (11, 23)] {
        let (_, full, _) = pixels("█", "", width, height, 0);
        assert!(full.iter().all(|&p| p));
        for (a, b) in [("▀", "▄"), ("▌", "▐"), ("▚", "▞")] {
            let (_, a, _) = pixels(a, "", width, height, 0);
            let (_, b, _) = pixels(b, "", width, height, 0);
            assert!(a.into_iter().zip(b).all(|(a, b)| a || b));
        }
    }
    for (glyph, expected) in [("░", 64), ("▒", 128), ("▓", 192)] {
        let mut area = 0;
        assert!(rectangles(
            glyph,
            "",
            &metrics(12, 20, 16),
            |_, _, w, h, under, coverage| {
                assert!(!under);
                assert_eq!(coverage, expected);
                area += w * h;
            }
        ));
        assert_eq!(area, 12 * 20);
    }
}

#[test]
fn powerline_separators_fill_their_base_and_keep_their_direction() {
    for (width, height) in [(7, 13), (10, 22), (11, 23)] {
        let (_, right, _) = coverage("\u{e0b0}", "", width, height, 10);
        let (_, left, _) = coverage("\u{e0b2}", "", width, height, 10);
        let right: Vec<_> = right.into_iter().map(|alpha| alpha != 0).collect();
        let left: Vec<_> = left.into_iter().map(|alpha| alpha != 0).collect();
        for y in 0..height {
            assert!(right[(y * width) as usize]);
            assert!(left[(y * width + width - 1) as usize]);
        }
        assert!(
            right[width as usize / 2..width as usize]
                .iter()
                .all(|&p| !p)
        );
        assert!(left[..width as usize / 2].iter().all(|&p| !p));
        assert!(right.iter().filter(|&&p| p).count() > (width * height / 3) as usize);
        assert!(left.iter().filter(|&&p| p).count() > (width * height / 3) as usize);
    }
}

#[test]
fn braille_dots_keep_cell_positions_and_combine_without_overlap() {
    let (width, height) = (10, 20);
    let mut combined = vec![0u8; (width * height) as usize];
    for bit in 0..8 {
        let text = char::from_u32(0x2800 + (1 << bit)).unwrap().to_string();
        let (supported, dot, _) = coverage(&text, "", width, height, 15);
        assert!(supported);
        assert!(dot.iter().any(|&alpha| alpha != 0));
        for (target, alpha) in combined.iter_mut().zip(dot) {
            assert!(*target == 0 || alpha == 0);
            *target = (*target).max(alpha);
        }
    }
    let (supported, full, _) = coverage("⣿", "", width, height, 15);
    assert!(supported);
    assert_eq!(combined, full);
    let (_, top_left, _) = coverage("⠁", "", width, height, 15);
    let (_, bottom_right, _) = coverage("⢀", "", width, height, 15);
    for (index, (&left, &right)) in top_left.iter().zip(&bottom_right).enumerate() {
        if left != 0 {
            assert!(index % (width as usize) < width as usize / 2);
            assert!(index / (width as usize) < height as usize / 4);
        }
        if right != 0 {
            assert!(index % width as usize >= width as usize / 2);
            assert!(index / (width as usize) >= 3 * height as usize / 4);
        }
    }
}

#[test]
fn underline_styles_stay_visible_distinct_and_follow_the_baseline() {
    let (width, height) = (10, 22);
    let mut styles = Vec::new();
    for style in ["single", "double", "curly", "dotted", "dashed"] {
        let (supported, glyph, decoration) = pixels("a", style, width, height, 16);
        assert!(!supported);
        assert!(!glyph.iter().any(|&p| p));
        assert!(decoration.iter().any(|&p| p), "{style}");
        assert!(!styles.contains(&decoration), "{style}");
        styles.push(decoration);
    }
    let (_, _, single) = pixels("", "single", width, height, 16);
    let (_, _, moved) = pixels("", "single", width, height, 13);
    assert_eq!(
        single.iter().position(|&p| p).unwrap() - moved.iter().position(|&p| p).unwrap(),
        3 * width as usize
    );
    let (_, _, double) = pixels("", "double", width, height, 16);
    let rows: Vec<_> = double
        .chunks(width as usize)
        .enumerate()
        .filter(|(_, row)| row.iter().any(|&p| p))
        .map(|(y, _)| y)
        .collect();
    assert_eq!(rows.len(), 2);
    assert!(rows[1] > rows[0] + 1);
}

#[test]
fn tiny_cells_and_unsupported_text_keep_the_callback_contract() {
    for width in 1..=3 {
        for height in 1..=3 {
            for cp in 0x2500..=0x259f {
                let text = char::from_u32(cp).unwrap().to_string();
                assert!(pixels(&text, "", width, height, height).0);
            }
            for style in ["single", "double", "curly", "dotted", "dashed"] {
                pixels("", style, width, height, height);
            }
        }
    }
    for text in ["", "a", "─x", "─\u{301}", "\u{e0c0}"] {
        let (supported, glyph, underline) = pixels(text, "none", 10, 22, 16);
        assert!(!supported, "{text:?}");
        assert!(!glyph.iter().chain(&underline).any(|&p| p));
    }
    assert!(rectangles(
        "─",
        "single",
        &metrics(0, 22, 16),
        |_, _, _, _, _, _| panic!("zero width")
    ));
    assert!(!rectangles(
        "x",
        "single",
        &metrics(10, 0, 16),
        |_, _, _, _, _, _| panic!("zero height")
    ));
}

#[test]
fn cursor_cache_respects_thickness_and_height() {
    use super::sprite_rectangles;
    use qwertty_term_sprite::Sprite;

    let raster = |metrics: &Metrics| {
        let mut pixels = vec![0u8; (metrics.cell_width * metrics.cell_height) as usize];
        sprite_rectangles(Sprite::CursorBar, metrics, |x, y, w, h, alpha| {
            for row in y..y + h {
                for column in x..x + w {
                    pixels[(row * metrics.cell_width + column) as usize] = alpha;
                }
            }
        });
        pixels
    };
    let mut metrics = Metrics::simple(10, 24);
    metrics.cursor_thickness = 1;
    let thin = raster(&metrics);
    assert!(
        thin.chunks_exact(10)
            .all(|row| row[0] == 255 && row[1..].iter().all(|&a| a == 0))
    );
    metrics.cursor_thickness = 3;
    let thick = raster(&metrics);
    assert_ne!(thin, thick);
    metrics.cursor_height = 12;
    let short = raster(&metrics);
    assert_ne!(thick, short);
    assert_eq!(short, raster(&metrics));
}
