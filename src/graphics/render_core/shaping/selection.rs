use super::{EmojiPresentation, RenderOptions};
use crate::{Error, Result};
use cosmic_text::{
    Attrs, AttrsList, Family, FeatureTag, FontFeatures, FontSystem, Style, Weight, fontdb,
};
use std::sync::Arc;
use swash::text::Codepoint;

pub(super) struct FontSelection {
    faces: [Vec<FontChoice>; 4],
    presentation_families: Option<Vec<(String, bool)>>,
}

struct FontChoice {
    family: String,
    font: Arc<cosmic_text::Font>,
    weight: Weight,
    shape_weight: Weight,
    color: bool,
}

impl FontChoice {
    fn supports(&self, text: &str) -> bool {
        let charmap = self.font.as_swash().charmap();
        // Join controls and variation selectors affect shaping, not nominal
        // character coverage. In particular, CJK supplementary selectors must
        // not discard an otherwise valid configured fallback face.
        text.chars().all(|ch| {
            matches!(ch,
                '\u{200c}' | '\u{200d}' | '\u{180b}'..='\u{180d}' | '\u{180f}'
                | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')
                || charmap.map(ch) != 0
        })
    }
}

impl FontSelection {
    pub(super) fn new(
        options: &RenderOptions,
        font_data: Vec<Arc<Vec<u8>>>,
    ) -> Result<(FontSystem, Self, qwertty_term_sprite::Metrics)> {
        // Construct the database explicitly: FontSystem::new always loads system fonts.
        let mut database = fontdb::Database::new();
        if options.load_system_fonts {
            database.load_system_fonts();
        }
        for bytes in font_data {
            database.load_font_source(fontdb::Source::Binary(bytes));
        }
        if database.faces().next().is_none() {
            return Err(Error::invalid(
                "rendering needs a system font or a supplied font file",
            ));
        }
        let fallback = database
            .faces()
            .find(|face| face.monospaced)
            .or_else(|| database.faces().next())
            .and_then(|face| face.families.first())
            .map(|family| family.0.clone())
            .ok_or_else(|| Error::invalid("rendering font has no family"))?;
        // Supplied files do not set generic families. Keep generics usable when
        // no platform font directories exist, and when a requested family is absent.
        for family in [
            fontdb::Family::Monospace,
            fontdb::Family::Serif,
            fontdb::Family::SansSerif,
        ] {
            if database
                .query(&fontdb::Query {
                    families: &[family],
                    ..Default::default()
                })
                .is_none()
            {
                match family {
                    fontdb::Family::Monospace => database.set_monospace_family(&fallback),
                    fontdb::Family::Serif => database.set_serif_family(&fallback),
                    fontdb::Family::SansSerif => database.set_sans_serif_family(&fallback),
                    _ => unreachable!(),
                }
            }
        }
        let requested = family(&options.font_family);
        let family = if database
            .query(&fontdb::Query {
                families: &[requested],
                ..Default::default()
            })
            .is_some()
        {
            options.font_family.clone()
        } else {
            "monospace".into()
        };
        if !options.typography.system_fallback {
            let allowed: Vec<_> = std::iter::once(&family)
                .chain(options.typography.fallback_families.iter())
                .chain(options.typography.bold_family.iter())
                .chain(options.typography.italic_family.iter())
                .chain(options.typography.bold_italic_family.iter())
                .map(|name| database.family_name(&self::family(name)).to_owned())
                .collect();
            let removed: Vec<_> = database
                .faces()
                .filter(|face| !face.families.iter().any(|(name, _)| allowed.contains(name)))
                .map(|face| face.id)
                .collect();
            for id in removed {
                database.remove_face(id);
            }
        }
        let mut fonts = FontSystem::new_with_locale_and_db("en-US".into(), database);
        let primary = fonts
            .db()
            .query(&fontdb::Query {
                families: &[self::family(&family)],
                weight: Weight(options.typography.normal_weight),
                ..Default::default()
            })
            .and_then(|id| fonts.get_font(id, Weight(options.typography.normal_weight)))
            .ok_or_else(|| Error::invalid("rendering font could not be loaded"))?;
        let grid_metrics = grid_metrics(primary.metrics(), options);
        let faces = std::array::from_fn(|index| {
            let bold = index & 1 != 0;
            let italic = index & 2 != 0;
            let typography = &options.typography;
            let primary = match (bold, italic) {
                (true, true) => typography
                    .bold_italic_family
                    .as_ref()
                    .or(typography.italic_family.as_ref())
                    .or(typography.bold_family.as_ref()),
                (true, false) => typography.bold_family.as_ref(),
                (false, true) => typography.italic_family.as_ref(),
                _ => None,
            }
            .unwrap_or(&family);
            let weight = Weight(if bold {
                typography.bold_weight
            } else {
                typography.normal_weight
            });
            let style = if italic { Style::Italic } else { Style::Normal };
            let choices: Vec<_> = font_choice(&mut fonts, primary, weight, style)
                .or_else(|| font_choice(&mut fonts, &family, weight, style))
                .into_iter()
                .chain(
                    typography
                        .fallback_families
                        .iter()
                        .filter_map(|name| font_choice(&mut fonts, name, weight, style)),
                )
                .collect();
            choices
        });
        if faces.iter().any(Vec::is_empty) {
            return Err(Error::invalid("renderer font faces could not be loaded"));
        }
        Ok((
            fonts,
            Self {
                faces,
                presentation_families: None,
            },
            grid_metrics,
        ))
    }

    pub(super) fn attributes(
        &mut self,
        fonts: &mut FontSystem,
        options: &RenderOptions,
        text: &str,
        anchors: &[(usize, usize)],
        bold: bool,
        italic: bool,
    ) -> (AttrsList, Weight) {
        let has_presentation_selector = text.contains(['\u{fe0e}', '\u{fe0f}']);
        // Selectors also apply under Auto. Discover system presentation faces
        // only when a run actually requests a text or emoji presentation.
        if options.typography.system_fallback
            && self.presentation_families.is_none()
            && (options.typography.emoji_presentation != EmojiPresentation::Auto
                || has_presentation_selector)
        {
            let mut families = Vec::new();
            for face in fonts.db().faces() {
                if let Some((name, _)) = face.families.first() {
                    let color = fonts
                        .db()
                        .with_face_data(face.id, |data, index| {
                            swash::FontRef::from_index(data, index as usize).is_some_and(|font| {
                                font.color_palettes().next().is_some()
                                    || font.color_strikes().next().is_some()
                            })
                        })
                        .unwrap_or(false);
                    families.push((name.clone(), color));
                }
            }
            families.sort_unstable();
            families.dedup();
            self.presentation_families = Some(families);
        }
        let typography = &options.typography;
        let mut features = FontFeatures::new();
        for (tag, value) in &typography.features {
            features.set(FeatureTag::new(tag), *value);
        }
        if !typography.ligatures {
            for tag in [b"liga", b"clig", b"dlig", b"calt"] {
                features.disable(FeatureTag::new(tag));
            }
        }
        let choices = &self.faces[usize::from(bold) | (usize::from(italic) << 1)];
        let primary = &choices[0];
        let base_attrs = Attrs::new()
            .family(family(&primary.family))
            .weight(primary.weight)
            .style(if italic { Style::Italic } else { Style::Normal })
            .font_features(features);
        let mut attrs = AttrsList::new(&base_attrs);
        for pair in anchors.windows(2).filter(|_| {
            primary.shape_weight != primary.weight
                || !typography.fallback_families.is_empty()
                || typography.emoji_presentation != EmojiPresentation::Auto
                || has_presentation_selector
        }) {
            let range = pair[0].0..pair[1].0;
            let cell = &text[range.clone()];
            let presentation = if cell.contains('\u{fe0e}') {
                EmojiPresentation::Text
            } else if cell.contains('\u{fe0f}') {
                EmojiPresentation::Emoji
            } else {
                typography.emoji_presentation
            };
            let emoji = cell
                .chars()
                .any(|ch| ch.is_emoji() && !matches!(ch, '0'..='9' | '#' | '*'))
                || cell.contains('\u{20e3}');
            let preferred = if emoji && presentation != EmojiPresentation::Auto {
                choices.iter().find(|choice| {
                    choice.color == (presentation == EmojiPresentation::Emoji)
                        && choice.supports(cell)
                })
            } else {
                None
            };
            let discovered =
                if emoji && presentation != EmojiPresentation::Auto && preferred.is_none() {
                    self.presentation_families
                        .iter()
                        .flatten()
                        .filter(|(_, color)| *color == (presentation == EmojiPresentation::Emoji))
                        .filter_map(|(name, _)| {
                            font_choice(
                                fonts,
                                name,
                                Weight(if bold {
                                    typography.bold_weight
                                } else {
                                    typography.normal_weight
                                }),
                                if italic { Style::Italic } else { Style::Normal },
                            )
                        })
                        .find(|choice| choice.supports(cell))
                } else {
                    None
                };
            if let Some(choice) = preferred
                .or(discovered.as_ref())
                .or_else(|| choices.iter().find(|choice| choice.supports(cell)))
                .filter(|choice| {
                    !std::ptr::eq(*choice, primary) || choice.shape_weight != primary.weight
                })
            {
                attrs.add_span(
                    range,
                    &base_attrs
                        .clone()
                        .family(family(&choice.family))
                        .weight(choice.shape_weight),
                );
            }
        }
        (attrs, primary.weight)
    }
}

fn font_choice(
    fonts: &mut FontSystem,
    name: &str,
    weight: Weight,
    style: Style,
) -> Option<FontChoice> {
    let id = fonts.db().query(&fontdb::Query {
        families: &[family(name)],
        weight,
        style,
        ..Default::default()
    })?;
    let face_weight = fonts.db().face(id)?.weight;
    let font = fonts.get_font(id, weight)?;
    let swash = font.as_swash();
    let color = swash.color_palettes().next().is_some() || swash.color_strikes().next().is_some();
    // Cosmic's default-family iterator skips static faces at nearby weights.
    // Match that face at its real weight, but retain the requested raster weight.
    let shape_weight = swash
        .variations()
        .find_by_tag(u32::from_be_bytes(*b"wght"))
        .map_or(face_weight, |axis| {
            Weight(f32::from(weight.0).clamp(axis.min_value(), axis.max_value()) as u16)
        });
    Some(FontChoice {
        family: fonts.db().family_name(&family(name)).to_owned(),
        font,
        weight,
        shape_weight,
        color,
    })
}

fn grid_metrics(
    font: &cosmic_text::skrifa::metrics::Metrics,
    options: &RenderOptions,
) -> qwertty_term_sprite::Metrics {
    let scale = options.font_size / f32::from(font.units_per_em);
    let cap_height = font
        .cap_height
        .filter(|&height| height > 0.0)
        .unwrap_or(font.ascent * 0.75)
        * scale;
    let ex_height = font
        .x_height
        .filter(|&height| height > 0.0)
        .map_or(cap_height * 0.75, |height| height * scale);
    let underline_thickness = font
        .underline
        .filter(|line| line.thickness > 0.0)
        .map_or(ex_height * 0.15, |line| line.thickness * scale);
    let strike_thickness = font
        .strikeout
        .filter(|line| line.thickness > 0.0)
        .map_or(underline_thickness, |line| line.thickness * scale);
    let underline_position = font
        .underline
        .filter(|line| line.thickness != 0.0 || line.offset != 0.0)
        .map_or(-underline_thickness, |line| line.offset * scale);
    let strike_position = font
        .strikeout
        .filter(|line| line.thickness != 0.0 || line.offset != 0.0)
        .map_or((ex_height + strike_thickness) * 0.5, |line| {
            line.offset * scale
        });
    let mut metrics = qwertty_term_sprite::Metrics::simple(options.cell_width, options.cell_height);
    metrics.cell_baseline = options.baseline.round() as u32;
    // Ghostty rounds positions, but ceilings thickness to retain thin strokes.
    metrics.underline_position = (options.baseline - underline_position).round() as u32;
    metrics.underline_thickness = underline_thickness.ceil().max(1.0) as u32;
    metrics.strikethrough_position = (options.baseline - strike_position).round() as u32;
    metrics.strikethrough_thickness = strike_thickness.ceil().max(1.0) as u32;
    metrics.overline_position = 0;
    metrics.overline_thickness = metrics.underline_thickness;
    metrics.box_thickness = metrics.underline_thickness;
    metrics
}

fn family(name: &str) -> Family<'_> {
    match name {
        "monospace" => Family::Monospace,
        "serif" => Family::Serif,
        "sans-serif" => Family::SansSerif,
        "cursive" => Family::Cursive,
        "fantasy" => Family::Fantasy,
        name => Family::Name(name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_faces_keep_join_controls_and_supplementary_variation_selectors() {
        let options = RenderOptions::default();
        let (_, selection, _) = FontSelection::new(&options, Vec::new()).unwrap();
        for faces in &selection.faces {
            let face = &faces[0];
            assert!(face.supports("M"));
            for suffix in ["\u{200c}", "\u{200d}", "\u{fe0e}", "\u{e0100}", "\u{e01ef}"] {
                assert!(face.supports(&format!("M{suffix}")), "{suffix:?}");
            }
            assert!(!face.supports("M\u{10ffff}"));
        }
    }
}
