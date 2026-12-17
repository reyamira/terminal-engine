use super::super::RenderOptions;
use crate::{Error, Result};
use std::{mem::size_of, ops::Range};
use unicode_segmentation::UnicodeSegmentation;

/// Underline geometry shared by CPU and WGPU composition rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImeUnderline {
    None,
    #[default]
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

impl ImeUnderline {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Single => "single",
            Self::Double => "double",
            Self::Curly => "curly",
            Self::Dotted => "dotted",
            Self::Dashed => "dashed",
        }
    }
}

/// Composition appearance. Absent colors use the terminal's current defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImeStyle {
    pub foreground: Option<u32>,
    pub background: Option<u32>,
    pub underline_color: Option<u32>,
    pub underline: ImeUnderline,
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub overline: bool,
}

/// A styled UTF-8 byte range in [`ImeComposition::text`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImeAttribute {
    pub range: Range<usize>,
    pub style: ImeStyle,
}

/// Renderer-local, single-line IME composition; this never writes terminal input.
///
/// Ranges and caret positions use UTF-8 byte offsets at extended grapheme
/// boundaries. Attributes must be sorted, nonempty, and nonoverlapping. Unstyled
/// text uses [`ImeStyle::default`]. Selection uses the renderer's selection colors.
/// `caret: None` hides the composition caret and anchors candidates at the final
/// visible cell. A present caret keeps its surrounding text visible when clipped.
/// Grapheme widths follow the shared terminal's grapheme-cluster rules, including
/// variation selectors. Combining marks and joiners do not add cell advances.
/// CPU and WGPU share layout, font selection, decorations, and candidate geometry.
/// Native Ghostty composition remains plain text; hosts translate platform IME
/// offsets and attributes into this value themselves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImeComposition {
    pub text: String,
    pub attributes: Vec<ImeAttribute>,
    pub selection: Option<Range<usize>>,
    pub caret: Option<usize>,
}

impl ImeComposition {
    pub(super) fn validate(&self, options: &RenderOptions) -> Result<()> {
        self.check_bytes(options, &mut 0)?;
        if self.text.chars().any(char::is_control) {
            return Err(Error::invalid(
                "IME composition must be single-line text without controls",
            ));
        }
        let mut previous = 0;
        // One ordered boundary walk bounds validation by text plus range count.
        let mut boundaries = self
            .text
            .grapheme_indices(true)
            .map(|(byte, _)| byte)
            .chain(std::iter::once(self.text.len()))
            .peekable();
        for attribute in &self.attributes {
            if attribute.range.start < previous || attribute.range.start >= attribute.range.end {
                return Err(Error::invalid(
                    "IME attributes must be sorted, nonempty and nonoverlapping",
                ));
            }
            for offset in [attribute.range.start, attribute.range.end] {
                while boundaries.peek().is_some_and(|&byte| byte < offset) {
                    boundaries.next();
                }
                if boundaries.peek() != Some(&offset) {
                    return Err(Error::invalid(
                        "IME attribute splits a grapheme or exceeds the text",
                    ));
                }
            }
            if [
                attribute.style.foreground,
                attribute.style.background,
                attribute.style.underline_color,
            ]
            .into_iter()
            .flatten()
            .any(|color| color > 0xffffff)
            {
                return Err(Error::invalid("IME colors must be 24-bit RGB"));
            }
            previous = attribute.range.end;
        }
        let boundary = |offset| {
            offset == self.text.len()
                || self
                    .text
                    .grapheme_indices(true)
                    .any(|(byte, _)| byte == offset)
        };
        if self.caret.is_some_and(|offset| !boundary(offset))
            || self.selection.as_ref().is_some_and(|range| {
                range.start > range.end || !boundary(range.start) || !boundary(range.end)
            })
        {
            return Err(Error::invalid(
                "IME caret or selection splits a grapheme or exceeds the text",
            ));
        }
        Ok(())
    }

    pub(super) fn check_bytes(&self, options: &RenderOptions, bytes: &mut usize) -> Result<()> {
        super::check_preedit(&self.text, options, bytes)?;
        let extra = self
            .attributes
            .len()
            .checked_mul(size_of::<ImeAttribute>())
            .ok_or_else(super::super::options::limit)?;
        options.check_bytes(*bytes, extra)?;
        *bytes += extra;
        Ok(())
    }
}

pub(super) fn cluster_width(text: &str) -> u8 {
    // Normal IME clusters fit on the stack. Arbitrarily long combining sequences
    // still need their complete scalar input for the native Unicode width rules.
    let mut stack = ['\0'; 16];
    let mut chars = text.chars();
    for (index, slot) in stack.iter_mut().enumerate() {
        let Some(character) = chars.next() else {
            return crate::unicode::grapheme_width(&stack[..index]).1;
        };
        *slot = character;
    }
    if let Some(next) = chars.next() {
        let long: Vec<_> = stack
            .into_iter()
            .chain(std::iter::once(next))
            .chain(chars)
            .collect();
        crate::unicode::grapheme_width(&long).1
    } else {
        crate::unicode::grapheme_width(&stack).1
    }
}
