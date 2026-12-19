//! CPU viewport composition. GPU textures and render passes belong to wgpu_renderer.
use super::{Layer, Rect, placement_origin, sampling, validate_image};
use crate::render_core::{
    RenderOptions, appearance::blend_pixel, ime::ImeState, search::SearchHighlights,
};
use crate::{Error, ErrorKind, Frame, ImagePlacement, ImageResource, Result};
use tiny_skia::Pixmap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Background {
    column: u32,
    row: u32,
    columns: u32,
    color: u32,
    opacity: u8,
}

pub(super) fn pixmap(
    target: &mut Option<Pixmap>,
    (width, height): (u32, u32),
) -> Result<&mut Pixmap> {
    if target
        .as_ref()
        .is_none_or(|p| p.width() != width || p.height() != height)
    {
        *target = Some(Pixmap::new(width, height).ok_or_else(|| {
            Error::new(
                ErrorKind::LimitExceeded,
                "cannot allocate terminal image layer",
            )
        })?);
    }
    Ok(target.as_mut().unwrap())
}

pub(super) fn backgrounds(
    frame: &Frame,
    options: &RenderOptions,
    search: &SearchHighlights,
    ime: &ImeState,
    output: &mut Vec<Background>,
) {
    output.clear();
    for y in 0..frame.rows {
        let cells = frame
            .lines
            .get(y as usize)
            .filter(|row| row.viewport_y == y as i32)
            .or_else(|| frame.lines.iter().find(|row| row.viewport_y == y as i32))
            .map_or(&[][..], |row| row.cells.as_slice());
        for (column, cell) in ime.cells(cells, frame.columns, y) {
            let highlight = if ime.covers(column as u32, y) {
                None
            } else {
                search.at(column as u32, y)
            };
            let (_, color, _, opacity) = options.cell_colors(cell, highlight, frame.background);
            if opacity == 0 {
                continue;
            }
            if let Some(last) = output.last_mut()
                && last.row == y
                && last.column + last.columns == column as u32
                && last.color == color
                && last.opacity == opacity
            {
                last.columns += 1;
            } else {
                output.push(Background {
                    column: column as u32,
                    row: y,
                    columns: 1,
                    color,
                    opacity,
                });
            }
        }
    }
}

pub(super) fn fill_background(target: &mut Pixmap, bg: &Background, cw: u32, ch: u32) {
    let color = [
        (bg.color >> 16) as u8,
        (bg.color >> 8) as u8,
        bg.color as u8,
    ];
    let linear = color.map(fast_srgb8::srgb8_to_f32);
    let alpha = f32::from(bg.opacity) / 255.0;
    let stride = target.width() as usize * 4;
    for y in bg.row * ch..(bg.row + 1) * ch {
        let start = y as usize * stride + (bg.column * cw) as usize * 4;
        let end = start + (bg.columns * cw) as usize * 4;
        for pixel in target.data_mut()[start..end].chunks_exact_mut(4) {
            if bg.opacity == 255 {
                pixel[..3].copy_from_slice(&color);
                pixel[3] = 255;
            } else {
                blend_pixel(pixel, linear, alpha);
            }
        }
    }
}

pub(super) fn composite(
    target: &mut Pixmap,
    p: &ImagePlacement,
    image: &ImageResource<'_>,
    cw: u32,
    ch: u32,
    options: &RenderOptions,
) -> Result<()> {
    let channels = validate_image(image, options)?;
    let Some(rect) = Rect::placement(p, (cw, ch), (target.width(), target.height()), 0) else {
        return Ok(());
    };
    let (left, top) = placement_origin(p, (cw, ch), 0);
    let stride = target.width() as usize * 4;
    let sampler = sampling::Sampler::new(image.pixels, image.width, image.height, channels)
        .with_code_target(p.layer != Layer::AboveText.name());
    let unscaled = p.source_width == p.width && p.source_height == p.height;
    let data = target.data_mut();
    let mut rows = (!unscaled).then(|| {
        sampling::Rows::new(
            &sampler,
            i64::from(rect.x0) - left,
            (rect.x1 - rect.x0) as usize,
            p.source_x,
            p.source_width,
            p.width,
        )
    });
    for y in i64::from(rect.y0)..i64::from(rect.y1) {
        let start = y as usize * stride + rect.x0 as usize * 4;
        let row = &mut data[start..start + (rect.x1 - rect.x0) as usize * 4];
        if unscaled {
            let sy = (i64::from(p.source_y) + y - top).clamp(0, i64::from(image.height) - 1);
            sampler.texel_row(
                i64::from(p.source_x) + i64::from(rect.x0) - left,
                sy as usize,
                row,
            );
        } else {
            let sy = sampler.y(y - top, p.source_y, p.source_height, p.height);
            rows.as_mut().unwrap().over(&sampler, sy, row);
        }
    }
    Ok(())
}
