use super::RenderOptions;
use crate::{Error, ErrorKind, Frame, FrameCell, ImagePlacement, Result};
use std::fmt::Write as _;

pub(super) struct Scene {
    pub document: String,
    pub width: u32,
    pub height: u32,
    pub images: Vec<u32>,
}

pub(super) fn limit() -> Error {
    Error::new(
        ErrorKind::LimitExceeded,
        "headless screenshot exceeds configured limits",
    )
}

pub(super) fn check_bytes(current: usize, extra: usize, options: &RenderOptions) -> Result<()> {
    if current
        .checked_add(extra)
        .is_none_or(|size| size > options.max_svg_bytes)
    {
        return Err(limit());
    }
    Ok(())
}

pub(super) fn check_pixels(width: u32, height: u32, options: &RenderOptions) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(Error::invalid("empty headless image"));
    }
    let count = u64::from(width) * u64::from(height);
    if count > options.max_pixels || count > (isize::MAX as u64) / 4 {
        return Err(limit());
    }
    Ok(())
}

pub(super) fn scene(frame: &Frame, options: &RenderOptions) -> Result<Scene> {
    if frame.columns == 0 || frame.rows == 0 {
        return Err(Error::invalid("empty headless frame"));
    }
    let grid_width = frame
        .columns
        .checked_mul(options.cell_width)
        .ok_or_else(limit)?;
    let grid_height = frame
        .rows
        .checked_mul(options.cell_height)
        .ok_or_else(limit)?;
    let padding = options.padding.checked_mul(2).ok_or_else(limit)?;
    let width = grid_width.checked_add(padding).ok_or_else(limit)?;
    let height = grid_height.checked_add(padding).ok_or_else(limit)?;
    check_pixels(width, height, options)?;
    let mut out = String::new();
    write!(out, "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\"><rect width=\"100%\" height=\"100%\" fill=\"#{:06x}\"/><svg x=\"{}\" y=\"{}\" width=\"{grid_width}\" height=\"{grid_height}\" viewBox=\"0 0 {grid_width} {grid_height}\" overflow=\"hidden\">", frame.background & 0xffffff, options.padding, options.padding).unwrap();
    let mut images = Vec::new();
    let mut placements: Vec<_> = frame.placements.iter().collect();
    placements.sort_by_key(|placement| placement.z);
    image_layer(
        &mut out,
        &placements,
        "below_background",
        options,
        &mut images,
    )?;
    for row in frame.lines.iter().take(frame.rows as usize) {
        let y = row.viewport_y;
        if y < 0 || y as u32 >= frame.rows {
            continue;
        }
        for (column, cell) in row.cells.iter().take(frame.columns as usize).enumerate() {
            let bg = if cell.selected {
                options.selection_background
            } else {
                cell.bg
            };
            if bg != frame.background || cell.selected {
                rect(
                    &mut out,
                    column as f32 * options.cell_width as f32,
                    y as f32 * options.cell_height as f32,
                    options.cell_width as f32,
                    options.cell_height as f32,
                    bg,
                );
            }
            check_bytes(out.len(), 0, options)?;
        }
    }
    image_layer(&mut out, &placements, "below_text", options, &mut images)?;
    for row in frame.lines.iter().take(frame.rows as usize) {
        let y = row.viewport_y;
        if y < 0 || y as u32 >= frame.rows {
            continue;
        }
        for (column, cell) in row.cells.iter().take(frame.columns as usize).enumerate() {
            let fg = if cell.selected {
                options.selection_foreground
            } else {
                cell.fg
            };
            cell_text(
                &mut out,
                cell,
                column as f32 * options.cell_width as f32,
                y as f32 * options.cell_height as f32,
                u32::from(cell.width).min(frame.columns - column as u32),
                fg,
                options,
            )?;
        }
    }
    image_layer(&mut out, &placements, "above_text", options, &mut images)?;
    let cursor = &frame.cursor;
    if options.show_cursor
        && cursor.visible
        && cursor.column < frame.columns
        && cursor.row < frame.rows
    {
        let column = if cursor.wide_tail {
            cursor.column.saturating_sub(1)
        } else {
            cursor.column
        };
        let cell = frame
            .lines
            .iter()
            .find(|row| row.viewport_y == cursor.row as i32)
            .and_then(|row| row.cells.get(column as usize));
        let span = cell
            .map_or(1, |cell| u32::from(cell.width).clamp(1, 2))
            .min(frame.columns - column);
        let x = (column * options.cell_width) as f32;
        let y = (cursor.row * options.cell_height) as f32;
        let w = (span * options.cell_width) as f32;
        let h = options.cell_height as f32;
        let color = cursor.color.unwrap_or(0xe0e6f0);
        match cursor.style {
            "bar" => rect(&mut out, x, y, 2.0_f32.min(w), h, color),
            "underline" => rect(
                &mut out,
                x,
                y + h - 2.0_f32.min(h),
                w,
                2.0_f32.min(h),
                color,
            ),
            "hollow" => {
                write!(out, "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"none\" stroke=\"#{:06x}\"/>", x + 0.5, y + 0.5, (w - 1.0).max(0.0), (h - 1.0).max(0.0), color & 0xffffff).unwrap();
            }
            _ => {
                rect(&mut out, x, y, w, h, color);
                if let Some(cell) = cell {
                    cell_text(&mut out, cell, x, y, span, cell.bg, options)?;
                }
            }
        }
    }
    out.push_str("</svg>");
    check_bytes(out.len(), 0, options)?;
    Ok(Scene {
        document: out,
        width,
        height,
        images,
    })
}

fn rect(out: &mut String, x: f32, y: f32, width: f32, height: f32, color: u32) {
    write!(
        out,
        "<rect x=\"{x}\" y=\"{y}\" width=\"{width}\" height=\"{height}\" fill=\"#{:06x}\"/>",
        color & 0xffffff
    )
    .unwrap();
}

fn cell_text(
    out: &mut String,
    cell: &FrameCell,
    x: f32,
    y: f32,
    span: u32,
    fg: u32,
    options: &RenderOptions,
) -> Result<()> {
    if span == 0 || cell.image_placeholder || cell.invisible {
        return Ok(());
    }
    if cell.text.trim().is_empty()
        && matches!(cell.underline, "" | "none")
        && !cell.strikethrough
        && !cell.overline
    {
        return Ok(());
    }
    // A byte expands to at most six XML bytes. Check before allocating the escaped text.
    let extra = cell
        .text
        .len()
        .checked_add(options.font_family.len())
        .and_then(|n| n.checked_mul(6))
        .and_then(|n| n.checked_add(2048))
        .ok_or_else(limit)?;
    check_bytes(out.len(), extra, options)?;
    let w = span * options.cell_width;
    let h = options.cell_height;
    write!(out, "<svg x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\" overflow=\"hidden\">").unwrap();
    if !cell.text.trim().is_empty() {
        write!(
            out,
            "<text x=\"0\" y=\"{}\" fill=\"#{:06x}\" font-family=\"",
            options.baseline,
            fg & 0xffffff
        )
        .unwrap();
        escape(out, &options.font_family);
        write!(
            out,
            "\" font-size=\"{}\" font-weight=\"{}\" font-style=\"{}\" xml:space=\"preserve\">",
            options.font_size,
            if cell.bold { "bold" } else { "normal" },
            if cell.italic { "italic" } else { "normal" }
        )
        .unwrap();
        escape(out, &cell.text);
        out.push_str("</text>");
    }
    let thickness = (options.font_size / 14.0).max(1.0).min(h as f32);
    let underline_y = (options.baseline + 2.0).min(h as f32 - thickness);
    let underline = cell.underline_color.unwrap_or(fg) & 0xffffff;
    match cell.underline {
        "single" => rect(out, 0.0, underline_y, w as f32, thickness, underline),
        "double" => {
            rect(out, 0.0, underline_y, w as f32, thickness, underline);
            rect(
                out,
                0.0,
                (underline_y + thickness * 2.0).min(h as f32 - thickness),
                w as f32,
                thickness,
                underline,
            );
        }
        "dotted" | "dashed" => {
            let dash = if cell.underline == "dotted" {
                thickness
            } else {
                thickness * 3.0
            };
            write!(out, "<path d=\"M0 {underline_y} H{w}\" fill=\"none\" stroke=\"#{underline:06x}\" stroke-width=\"{thickness}\" stroke-dasharray=\"{dash} {}\"/>", thickness * 2.0).unwrap();
        }
        "curly" => {
            let amplitude = thickness.min(2.0);
            let mut x = 0.0;
            write!(out, "<path d=\"M0 {underline_y}").unwrap();
            while x < w as f32 {
                let next = (x + 4.0 * thickness).min(w as f32);
                write!(
                    out,
                    " Q{} {} {next} {underline_y}",
                    (x + next) / 2.0,
                    underline_y - amplitude
                )
                .unwrap();
                x = next;
                if x < w as f32 {
                    let next = (x + 4.0 * thickness).min(w as f32);
                    write!(
                        out,
                        " Q{} {} {next} {underline_y}",
                        (x + next) / 2.0,
                        underline_y + amplitude
                    )
                    .unwrap();
                    x = next;
                }
            }
            write!(
                out,
                "\" fill=\"none\" stroke=\"#{underline:06x}\" stroke-width=\"{thickness}\"/>"
            )
            .unwrap();
        }
        _ => {}
    }
    if cell.strikethrough {
        rect(out, 0.0, options.baseline * 0.65, w as f32, thickness, fg);
    }
    if cell.overline {
        rect(out, 0.0, 0.0, w as f32, thickness, fg);
    }
    out.push_str("</svg>");
    Ok(())
}

fn image_layer(
    out: &mut String,
    placements: &[&ImagePlacement],
    layer: &str,
    options: &RenderOptions,
    images: &mut Vec<u32>,
) -> Result<()> {
    for image in placements.iter().filter(|image| image.layer == layer) {
        if image.width == 0
            || image.height == 0
            || image.source_width == 0
            || image.source_height == 0
        {
            continue;
        }
        let x = f64::from(image.column) * f64::from(options.cell_width) + f64::from(image.offset_x);
        let y = f64::from(image.row) * f64::from(options.cell_height) + f64::from(image.offset_y);
        write!(out, "<svg x=\"{x}\" y=\"{y}\" width=\"{}\" height=\"{}\" viewBox=\"{} {} {} {}\" preserveAspectRatio=\"none\" overflow=\"hidden\"><use href=\"#image{}\"/></svg>", image.width, image.height, image.source_x, image.source_y, image.source_width, image.source_height, image.image_id).unwrap();
        images.push(image.image_id);
        check_bytes(out.len(), 0, options)?;
    }
    Ok(())
}

fn escape(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(' '),
            c if !c.is_control() && c != '\u{fffe}' && c != '\u{ffff}' => out.push(c),
            _ => {}
        }
    }
}
