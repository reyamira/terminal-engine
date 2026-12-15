use serde::{Deserialize, Serialize};

/// Host defaults only. Application OSC overrides remain a separate native layer.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Theme {
    #[serde(deserialize_with = "Option::<u32>::deserialize")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub foreground: Option<u32>,
    #[serde(deserialize_with = "Option::<u32>::deserialize")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub background: Option<u32>,
    #[serde(deserialize_with = "Option::<u32>::deserialize")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub cursor: Option<u32>,
    pub palette: Vec<u32>,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            foreground: Some(0xffffff),
            background: Some(0x282c34),
            cursor: None,
            palette: libghostty_vt::color::Palette::default()
                .0
                .into_iter()
                .map(crate::vt::rgb)
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ThemeReport {
    pub defaults: Theme,
    pub effective: Theme,
    pub color_scheme: Option<&'static str>,
}

/// Defaults restored by application DECSCUSR 0, not a forced cursor override.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CursorDefaults {
    pub style: Option<CursorDefaultStyle>,
    pub blink: Option<bool>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CursorDefaultStyle {
    Block,
    Bar,
    Underline,
    Hollow,
}
