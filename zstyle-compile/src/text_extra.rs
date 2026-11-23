//! WP1 typography value types and small token helpers.
//!
//! This file is a submodule of `value_ext_typography` (declared there with
//! `#[path]`), so it needs no `mod` line in `lib.rs`. It holds the types that
//! cannot be expressed with an existing `PropertyValue` variant plus the pure
//! token helpers shared by the parser branches.
//!
//! # Storage policy (important for the integrator)
//!
//! * `FontFamily` is a *parse-time* value type. The parser stores only its
//!   primary family name as `PropertyValue::Str`, because the core getter
//!   `Node::font_family()` already reads a `&str` and `TextStyle.family` is a
//!   single `Option<String>`. The full ordered list + generic fallback is kept
//!   here so core can adopt it when multi-family fallback lands (manifest
//!   item: promote this type to `zephyra-core/src/text_extra.rs`).
//! * `FontStyle`, `FontStretch`, `TextTransform`, `WhiteSpace`, `TextStroke`
//!   and `TextEmphasis` are stored with `PropertyValue::custom`. They are
//!   deliberately renderer-pending (🔴): syntax and data land now, the shaper
//!   fields that consume them do not exist yet.
//! * `FontWeight`, `line-height`, `text-indent`, `tab-size`, `font-size-adjust`
//!   reuse `Float`; `font-optical-sizing` and `text-decoration-color` reuse
//!   `Bool` / `Color` / `Resource`; `text-decoration-line` and
//!   `text-align-last` reuse core's own `TextDecoration` / `TextAlign` types
//!   through `PropertyValue::custom`.

use cssparser::{Parser, Token};
use zephyra_core::core::Color;
use zephyra_core::property::PropertyValue;

/// A colour literal or a theme-token reference.
///
/// `PropertyValue` already has one variant for each half; this type is used
/// only inside the structured 🔴 values below, which need to keep the colour
/// as a field.
#[derive(Debug, Clone, PartialEq)]
pub enum ColorOrToken {
    Color(Color),
    Token(String),
}

impl ColorOrToken {
    /// Turn the field back into a top-level property value.
    pub fn into_value(self) -> PropertyValue {
        match self {
            ColorOrToken::Color(c) => PropertyValue::color(c),
            ColorOrToken::Token(k) => PropertyValue::Resource(k.into()),
        }
    }

    /// A fully transparent colour, used by `none` spellings.
    pub fn transparent() -> Self {
        ColorOrToken::Color(Color::rgba(0.0, 0.0, 0.0, 0.0))
    }
}

/// The CSS generic-family keywords zstyle understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenericFamily {
    Serif,
    SansSerif,
    Monospace,
    Cursive,
    Fantasy,
    SystemUi,
}

impl GenericFamily {
    pub fn parse(word: &str) -> Option<Self> {
        if word.eq_ignore_ascii_case("serif") {
            Some(GenericFamily::Serif)
        } else if word.eq_ignore_ascii_case("sans-serif") {
            Some(GenericFamily::SansSerif)
        } else if word.eq_ignore_ascii_case("monospace") {
            Some(GenericFamily::Monospace)
        } else if word.eq_ignore_ascii_case("cursive") {
            Some(GenericFamily::Cursive)
        } else if word.eq_ignore_ascii_case("fantasy") {
            Some(GenericFamily::Fantasy)
        } else if word.eq_ignore_ascii_case("system-ui") {
            Some(GenericFamily::SystemUi)
        } else {
            None
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            GenericFamily::Serif => "serif",
            GenericFamily::SansSerif => "sans-serif",
            GenericFamily::Monospace => "monospace",
            GenericFamily::Cursive => "cursive",
            GenericFamily::Fantasy => "fantasy",
            GenericFamily::SystemUi => "system-ui",
        }
    }
}

/// `font-family` value: an ordered list of family names and an optional
/// generic fallback.
///
/// Quoted names may contain spaces and commas (`"Segoe UI, Regular"`); an
/// unquoted name is a single CSS identifier. A bare generic keyword
/// (`sans-serif`) goes into `generic`, not into `names`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFamily {
    pub names: Vec<String>,
    pub generic: Option<GenericFamily>,
}

impl FontFamily {
    pub fn new() -> Self {
        FontFamily {
            names: Vec::new(),
            generic: None,
        }
    }

    /// The single name the current core can consume (`TextStyle.family`).
    /// Falls back to the generic keyword when there is no concrete family.
    pub fn primary_name(&self) -> Option<&str> {
        self.names
            .first()
            .map(String::as_str)
            .or_else(|| self.generic.map(GenericFamily::as_str))
    }

    /// Debug/round-trip spelling, e.g. `"Segoe UI", sans-serif`.
    #[allow(dead_code)] // used by the parser tests, not by the storage path
    pub fn to_css_string(&self) -> String {
        let mut parts: Vec<String> = self.names.iter().map(|n| format!("\"{n}\"")).collect();
        if let Some(g) = self.generic {
            parts.push(g.as_str().to_string());
        }
        parts.join(", ")
    }

    /// Parse a `font-family` value from an already positioned parser.
    ///
    /// Returns `None` on the first token that is not a family name, a comma
    /// or `none`; the caller reports the error so diagnostics stay uniform.
    pub fn parse(input: &mut Parser<'_, '_>) -> Option<Self> {
        let mut out = FontFamily::new();
        let mut saw_comma = false;
        loop {
            match input.next().ok()? {
                Token::Comma => {
                    saw_comma = true;
                    continue;
                }
                Token::Ident(w) => {
                    let word = w.as_ref();
                    if word.eq_ignore_ascii_case("none") {
                        if out.names.is_empty() && out.generic.is_none() {
                            return Some(FontFamily::new());
                        }
                        return None;
                    }
                    if let Some(g) = GenericFamily::parse(word) {
                        if out.generic.is_some() {
                            return None;
                        }
                        out.generic = Some(g);
                    } else {
                        if out.names.len() == 1 && !saw_comma {
                            // `Segoe UI` (two bare idents) is not a family name;
                            // CSS requires quoting. Do not silently concatenate.
                            return None;
                        }
                        out.names.push(word.to_string());
                    }
                    saw_comma = false;
                }
                Token::QuotedString(s) => {
                    let name = s.as_ref();
                    if name.is_empty() {
                        return None;
                    }
                    out.names.push(name.to_string());
                    saw_comma = false;
                }
                _ => return None,
            }
            if input.is_exhausted() {
                return Some(out);
            }
        }
    }
}

/// `font-style`. 🔴 needs a shaper field before it changes glyphs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontStyle {
    Normal,
    Italic,
    Oblique,
}

/// `font-stretch`. Inventory family 12 (not a numbered gap). 🔴 variable-font
/// width axis is not consumed by the shaper yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontStretch {
    Normal,
    UltraCondensed,
    ExtraCondensed,
    Condensed,
    SemiCondensed,
    SemiExpanded,
    Expanded,
    ExtraExpanded,
    UltraExpanded,
    /// CSS `<percentage>`; stored as the integer percentage (85% → 85).
    Percentage(u16),
}

impl FontStretch {
    pub fn parse(word: &str) -> Option<Self> {
        let v = match word {
            w if w.eq_ignore_ascii_case("normal") => FontStretch::Normal,
            w if w.eq_ignore_ascii_case("ultra-condensed") => FontStretch::UltraCondensed,
            w if w.eq_ignore_ascii_case("extra-condensed") => FontStretch::ExtraCondensed,
            w if w.eq_ignore_ascii_case("condensed") => FontStretch::Condensed,
            w if w.eq_ignore_ascii_case("semi-condensed") => FontStretch::SemiCondensed,
            w if w.eq_ignore_ascii_case("semi-expanded") => FontStretch::SemiExpanded,
            w if w.eq_ignore_ascii_case("expanded") => FontStretch::Expanded,
            w if w.eq_ignore_ascii_case("extra-expanded") => FontStretch::ExtraExpanded,
            w if w.eq_ignore_ascii_case("ultra-expanded") => FontStretch::UltraExpanded,
            _ => return None,
        };
        Some(v)
    }
}

/// `text-transform`. 🔴 needs a shaping pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextTransform {
    None,
    Capitalize,
    Uppercase,
    Lowercase,
}

/// `white-space`. 🔴 needs a layout wrapping/collapse pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    Nowrap,
    Pre,
    PreWrap,
    PreLine,
    BreakSpaces,
}

/// `-webkit-text-stroke` / `text-stroke`. 🔴 needs glyph outline rasterization.
#[derive(Debug, Clone, PartialEq)]
pub struct TextStroke {
    pub width: f32,
    pub color: ColorOrToken,
}

/// `text-emphasis` style half. 🔴 needs a shaper pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmphasisStyle {
    Filled,
    Open,
}

/// `text-emphasis` mark half. 🔴 needs a shaper pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmphasisMark {
    Dot,
    Circle,
    DoubleCircle,
    Triangle,
    Sesame,
}

/// `text-emphasis`. The parser accepts the three fields in any order;
/// `none` yields a disabled value. 🔴 renderer-pending.
#[derive(Debug, Clone, PartialEq)]
pub struct TextEmphasis {
    pub enabled: bool,
    pub style: Option<EmphasisStyle>,
    pub mark: Option<EmphasisMark>,
    pub color: ColorOrToken,
}

impl TextEmphasis {
    pub fn none() -> Self {
        TextEmphasis {
            enabled: false,
            style: None,
            mark: None,
            color: ColorOrToken::transparent(),
        }
    }
}

/// Read a bare number or a `<number><unit>` token (the unit is discarded,
/// matching zstyle's DIP convention).
pub(crate) fn next_number(input: &mut Parser<'_, '_>) -> Option<f32> {
    match input.next().ok()? {
        Token::Number { value, .. } | Token::Dimension { value, .. } => Some(*value),
        _ => None,
    }
}

/// Read an identifier, lowercased so keyword matching is ASCII-insensitive.
pub(crate) fn next_word(input: &mut Parser<'_, '_>) -> Option<String> {
    match input.next().ok()? {
        Token::Ident(w) => Some(w.as_ref().to_ascii_lowercase()),
        _ => None,
    }
}
