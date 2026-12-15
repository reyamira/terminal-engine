mod callbacks;
mod effects;
mod render;

pub use callbacks::callbacks;
#[cfg(feature = "pty")]
pub(crate) use effects::ResumeReports;
pub use effects::{Effects, paste, write};
pub use render::Renderer;

use crate::{
    Result,
    model::{SessionOptions, Theme, ThemeReport},
};
use libghostty_vt::{
    Terminal,
    color::{Palette, Rgb},
};
use std::sync::LazyLock;

static CONTINUATION_BASELINE: LazyLock<Result<usize>> = LazyLock::new(|| {
    libghostty_vt::snapshot::Decoder::new_buf(&[])
        .map_err(|error| error.to_string())?
        .max_continuation_bytes()
        .map_err(|error| error.to_string())
});

#[cfg(feature = "png")]
pub fn png_setup() -> Result<()> {
    libghostty_vt::sys::ensure_png_decoder().map_err(|e| format!("initializing PNG decoder: {e}"))
}

pub fn configure(
    terminal: &mut Terminal<'static, 'static>,
    options: &SessionOptions,
) -> Result<()> {
    // None in our policy means unlimited, not the native byte-budget default.
    terminal
        .set_scrollback_max_bytes(Some(options.scrollback_max_bytes.unwrap_or(usize::MAX)))
        .map_err(|e| e.to_string())?;
    terminal
        .set_scrollback_max_lines(options.scrollback_max_lines)
        .map_err(|e| e.to_string())?;
    terminal
        .set_continuation_max_bytes(CONTINUATION_BASELINE.clone()?)
        .map_err(|e| e.to_string())?;
    // Some(u64::MAX) selects native address-space capacity; None resets to 10 MB.
    terminal
        .set_kitty_image_storage_limit(Some(options.image_storage_limit))
        .map_err(|e| e.to_string())?;
    terminal
        .set_kitty_image_from_file_allowed(options.image_file_access)
        .map_err(|e| e.to_string())?;
    let temp_dir = std::env::temp_dir();
    terminal
        .set_kitty_image_temp_file_dir(options.image_temp_file_access.then_some(temp_dir.as_path()))
        .map_err(|e| e.to_string())?;
    terminal
        .set_kitty_image_from_shared_mem_allowed(options.image_shared_memory_access)
        .map_err(|e| e.to_string())?;
    terminal
        .set_title_report_enabled(true)
        .map_err(|e| e.to_string())?;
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
    terminal
        .set_default_fg_color(theme.foreground.map(unpack_rgb))
        .map_err(|e| e.to_string())?;
    terminal
        .set_default_bg_color(theme.background.map(unpack_rgb))
        .map_err(|e| e.to_string())?;
    terminal
        .set_default_cursor_color(theme.cursor.map(unpack_rgb))
        .map_err(|e| e.to_string())?;
    terminal
        .set_default_color_palette(Some(palette))
        .map_err(|e| e.to_string())?;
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

pub fn theme_report(terminal: &Terminal<'_, '_>) -> Result<ThemeReport> {
    let defaults = Theme {
        foreground: terminal
            .default_fg_color()
            .map_err(|e| e.to_string())?
            .map(rgb),
        background: terminal
            .default_bg_color()
            .map_err(|e| e.to_string())?
            .map(rgb),
        cursor: terminal
            .default_cursor_color()
            .map_err(|e| e.to_string())?
            .map(rgb),
        palette: terminal
            .default_color_palette()
            .map_err(|e| e.to_string())?
            .0
            .into_iter()
            .map(rgb)
            .collect(),
    };
    let effective = Theme {
        foreground: terminal.fg_color().map_err(|e| e.to_string())?.map(rgb),
        background: terminal.bg_color().map_err(|e| e.to_string())?.map(rgb),
        cursor: terminal.cursor_color().map_err(|e| e.to_string())?.map(rgb),
        palette: terminal
            .color_palette()
            .map_err(|e| e.to_string())?
            .0
            .into_iter()
            .map(rgb)
            .collect(),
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
