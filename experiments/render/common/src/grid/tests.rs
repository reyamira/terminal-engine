use super::rectangles;

fn pixels(
    text: &str,
    underline: &str,
    width: u32,
    height: u32,
    baseline: u32,
) -> (bool, Vec<bool>, Vec<bool>) {
    let mut glyph = vec![false; (width * height) as usize];
    let mut decoration = glyph.clone();
    let supported = rectangles(
        text,
        underline,
        width,
        height,
        baseline,
        |x, y, w, h, under| {
            assert!(w > 0 && h > 0);
            assert!(x + w <= width && y + h <= height, "{text:?} {underline:?}");
            let target = if under { &mut decoration } else { &mut glyph };
            for yy in y..y + h {
                for xx in x..x + w {
                    let pixel = &mut target[(yy * width + xx) as usize];
                    assert!(!*pixel, "overlapping rectangles for {text:?} {underline:?}");
                    *pixel = true;
                }
            }
        },
    );
    (supported, glyph, decoration)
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
    for (glyph, expected) in [("░", 60), ("▒", 120), ("▓", 180)] {
        let (_, mask, _) = pixels(glyph, "", 12, 20, 16);
        assert_eq!(mask.iter().filter(|&&p| p).count(), expected);
    }
}

#[test]
fn powerline_separators_fill_their_base_and_keep_their_direction() {
    for (width, height) in [(7, 13), (10, 22), (11, 23)] {
        let (_, right, _) = pixels("\u{e0b0}", "", width, height, 10);
        let (_, left, _) = pixels("\u{e0b2}", "", width, height, 10);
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
        0,
        22,
        16,
        |_, _, _, _, _| panic!("zero width")
    ));
    assert!(!rectangles(
        "x",
        "single",
        10,
        0,
        16,
        |_, _, _, _, _| panic!("zero height")
    ));
}
