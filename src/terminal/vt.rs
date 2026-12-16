mod callbacks;
mod effects;
mod render;
mod shell;

pub use callbacks::callbacks;
#[cfg(feature = "pty")]
pub(crate) use effects::ResumeReports;
pub use effects::{Effects, paste, write};
pub(crate) use render::{RenderUpdate, Renderer, SharedRows};
pub(crate) use shell::osc633_continuation;

use crate::{
    Result,
    model::{SessionOptions, Theme, ThemeReport},
};
use libghostty_vt::{
    Terminal,
    color::{Palette, Rgb},
    snapshot::Decoder,
};
use std::sync::LazyLock;

static CONTINUATION_BASELINE: LazyLock<Result<usize>> = LazyLock::new(|| {
    Decoder::new_buf(&[])?
        .max_continuation_bytes()
        .map_err(crate::Error::from)
});

#[cfg(feature = "png")]
pub fn png_setup() -> Result<()> {
    libghostty_vt::sys::ensure_png_decoder().map_err(|e| {
        crate::Error::new(
            crate::ErrorKind::Native,
            format!("initializing PNG decoder: {e}"),
        )
    })
}

/// Replays and views both need a live parser, including incomplete VT sequences.
/// Apply the image budget before decoding, not after allocating the images.
pub(crate) fn decode_snapshot(
    bytes: &[u8],
    image_limit: u64,
    continuation_limit: Option<usize>,
    scrollback_bytes: Option<usize>,
    scrollback_lines: Option<usize>,
) -> Result<Terminal<'static, 'static>> {
    let mut decoder = Decoder::new_buf(bytes)?;
    decoder.set_retain_continuation(true)?;
    if let Some(limit) = continuation_limit {
        decoder.set_max_continuation_bytes(limit)?;
    }
    decoder.set_compress_history_enabled(true)?;
    decoder.set_kitty_image_storage_limit(image_limit)?;
    // The wire format uses MAX for an unspecified limit. One-shot decoding
    // can prune history to Ghostty's default before host policy takes effect.
    let mut restore = decoder.ready()?;
    restore
        .terminal_mut()
        .set_scrollback_max_bytes(Some(scrollback_bytes.unwrap_or(usize::MAX)))?;
    restore
        .terminal_mut()
        .set_scrollback_max_lines(scrollback_lines)?;
    while restore.next()?.is_some() {}
    Ok(restore.into_terminal())
}

pub(crate) fn apply_limits(
    terminal: &mut Terminal<'_, '_>,
    scrollback_bytes: Option<usize>,
    scrollback_lines: Option<usize>,
    image_bytes_per_screen: u64,
) -> Result<()> {
    // Engine None means unlimited. Native None restores a finite byte budget.
    terminal.set_scrollback_max_bytes(Some(scrollback_bytes.unwrap_or(usize::MAX)))?;
    terminal.set_scrollback_max_lines(scrollback_lines)?;
    terminal.set_kitty_image_storage_limit(Some(image_bytes_per_screen))?;
    Ok(())
}

pub fn configure(
    terminal: &mut Terminal<'static, 'static>,
    options: &SessionOptions,
) -> Result<()> {
    apply_limits(
        terminal,
        options.scrollback_max_bytes,
        options.scrollback_max_lines,
        options.image_storage_limit,
    )?;
    terminal.set_continuation_max_bytes(CONTINUATION_BASELINE.clone()?)?;
    terminal.set_kitty_image_from_file_allowed(options.image_file_access)?;
    let temp_dir = std::env::temp_dir();
    terminal.set_kitty_image_temp_file_dir(
        options.image_temp_file_access.then_some(temp_dir.as_path()),
    )?;
    terminal.set_kitty_image_from_shared_mem_allowed(options.image_shared_memory_access)?;
    terminal.set_title_report_enabled(true)?;
    Ok(())
}

fn unpack_rgb(color: u32) -> Rgb {
    Rgb {
        r: (color >> 16) as u8,
        g: (color >> 8) as u8,
        b: color as u8,
    }
}

pub fn apply_theme(terminal: &mut Terminal<'_, '_>, theme: &Theme) -> Result<()> {
    if theme.palette.len() != 256
        || theme
            .palette
            .iter()
            .copied()
            .chain(theme.foreground)
            .chain(theme.background)
            .chain(theme.cursor)
            .any(|color| color > 0xffffff)
    {
        return Err(
            "theme requires exactly 256 palette entries and RGB colors from 0 through 16777215"
                .into(),
        );
    }
    let palette = Palette(std::array::from_fn(|index| {
        unpack_rgb(theme.palette[index])
    }));
    terminal.set_default_fg_color(theme.foreground.map(unpack_rgb))?;
    terminal.set_default_bg_color(theme.background.map(unpack_rgb))?;
    terminal.set_default_cursor_color(theme.cursor.map(unpack_rgb))?;
    terminal.set_default_color_palette(Some(palette))?;
    Ok(())
}

pub fn color_scheme(terminal: &Terminal<'_, '_>) -> Option<libghostty_vt::report::ColorScheme> {
    use libghostty_vt::report::ColorScheme;
    terminal
        .default_bg_color()
        .ok()
        .flatten()
        .map(|background| {
            if background.perceived_luminance() > 0.5 {
                ColorScheme::Light
            } else {
                ColorScheme::Dark
            }
        })
}

pub(crate) fn default_theme(terminal: &Terminal<'_, '_>) -> Result<Theme> {
    Ok(Theme {
        foreground: terminal.default_fg_color()?.map(rgb),
        background: terminal.default_bg_color()?.map(rgb),
        cursor: terminal.default_cursor_color()?.map(rgb),
        palette: terminal
            .default_color_palette()?
            .0
            .into_iter()
            .map(rgb)
            .collect(),
    })
}

pub fn theme_report(terminal: &Terminal<'_, '_>) -> Result<ThemeReport> {
    let defaults = default_theme(terminal)?;
    let effective = Theme {
        foreground: terminal.fg_color()?.map(rgb),
        background: terminal.bg_color()?.map(rgb),
        cursor: terminal.cursor_color()?.map(rgb),
        palette: terminal.color_palette()?.0.into_iter().map(rgb).collect(),
    };
    let color_scheme = color_scheme(terminal).map(|scheme| match scheme {
        libghostty_vt::report::ColorScheme::Light => "light",
        libghostty_vt::report::ColorScheme::Dark => "dark",
    });
    Ok(ThemeReport {
        defaults,
        effective,
        color_scheme,
    })
}

pub fn optional_text(bytes: &[u8]) -> Option<String> {
    (!bytes.is_empty()).then(|| String::from_utf8_lossy(bytes).into_owned())
}

pub fn rgb(color: Rgb) -> u32 {
    ((color.r as u32) << 16) | ((color.g as u32) << 8) | color.b as u32
}
