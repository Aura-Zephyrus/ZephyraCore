//! WP1 typography value parser (G01–G13 plus the CSS aliases named in §WP1).
//!
//! Implements the extension contract documented in `value.rs`: claim only the
//! keys listed in [`is_typography_key`], return `None` for everything else,
//! and record every error through `value_core::unexpected` so diagnostics stay
//! identical to the built-in parsers.
//!
//! # Dispatch order (integrator)
//!
//! The integrator adds this call **before** `value_text::parse_text`:
//!
//! ```text
//! if let Some(result) = value_ext_typography::parse_typography_ext(input, p, line, key) {
//!     return result;
//! }
//! ```
//!
//! Several keys are shared with `value_text` (`Text.Variations`,
//! `Font.Features`, `Text.Decoration`). Going first lets this module accept the
//! CSS spellings (`line-through`, `on`/`off`, quoted OpenType tags) while
//! keeping the original zstyle spellings working. See the integration manifest.

#[path = "text_extra.rs"]
mod text_extra;

#[allow(unused_imports)] // GenericFamily is part of the re-exported test/API surface.
pub(crate) use text_extra::{
    ColorOrToken, EmphasisMark, EmphasisStyle, FontFamily, FontStretch, FontStyle, GenericFamily,
    TextEmphasis, TextStroke, TextTransform, WhiteSpace,
};

use cssparser::{Parser, Token};
use zephyra_core::property::{PropertyKey, PropertyValue};
use zephyra_core::text::{TextAlign, TextDecoration};

use super::value_core::{parse_hex_color, unexpected};
use crate::parse::ZstyleParser;

/// Extension-contract entry point. `None` means "not a typography key".
pub(crate) fn parse_typography_ext(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &'static PropertyKey,
) -> Option<Result<PropertyValue, ()>> {
    if !is_typography_key(key) {
        return None;
    }
    let result = parse_value(input, p, line, key);
    // Fail loudly: a half-consumed value is a typo, not a valid declaration.
    if result.is_ok() && !input.is_exhausted() {
        return Some(fail(
            p,
            line,
            "unexpected trailing tokens in typography value.",
            &[],
        ));
    }
    Some(result)
}

/// Keys owned by this module. Names, not `&props::X` addresses: the integrator
/// adds most of these keys to core in a later step, and a name match keeps this
/// file compiling both before and after that step (same convention as
/// `value_text::is_advanced_text_key`).
fn is_typography_key(key: &PropertyKey) -> bool {
    matches!(
        key.name(),
        // G01 / G02 — existing keys that were unreachable from stylesheets.
        "Font.Family"
            | "Font.Weight"
            // G03 / font-stretch / G13 — new font keys.
            | "Font.Style"
            | "Font.Stretch"
            | "Font.OpticalSizing"
            | "Font.SizeAdjust"
            // G04 / G05 — aliases to existing keys (map rows in props_map.rs).
            | "Text.Variations"
            | "Font.Features"
            // CSS aliases for existing numeric keys.
            | "Text.LineHeight"
            | "Text.LetterSpacing"
            | "Text.WordSpacing"
            // G06–G11.
            | "Text.Transform"
            | "White.Space"
            | "Text.Indent"
            | "Text.Stroke"
            | "Text.Emphasis"
            | "Tab.Size"
            // G12 + text-align-last.
            | "Text.Decoration"
            | "Text.DecorationColor"
            | "Text.AlignLast"
    )
}

/// Record one diagnostic and produce the contract's error value.
fn record(p: &mut ZstyleParser<'_>, line: u32, msg: &str, want: &[&str]) {
    p.errors.push(unexpected(p, line, msg, want));
}

fn fail<T>(p: &mut ZstyleParser<'_>, line: u32, msg: &str, want: &[&str]) -> Result<T, ()> {
    record(p, line, msg, want);
    Err(())
}

/// Read a lowercased identifier, recording a uniform diagnostic on failure.
fn expect_word(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
    css: &str,
    want: &[&str],
) -> Result<String, ()> {
    text_extra::next_word(input).ok_or_else(|| {
        record(p, line, &format!("invalid {css}."), want);
    })
}

/// Read a number (or a `<number><unit>` DIP length), recording on failure.
fn expect_number(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
    css: &str,
    want: &[&str],
) -> Result<f32, ()> {
    text_extra::next_number(input).ok_or_else(|| {
        record(p, line, &format!("invalid {css}, expected a number."), want);
    })
}

fn parse_value(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &PropertyKey,
) -> Result<PropertyValue, ()> {
    match key.name() {
        "Font.Family" => parse_font_family(input, p, line),
        "Font.Weight" => parse_font_weight(input, p, line),
        "Font.Style" => parse_font_style(input, p, line),
        "Font.Stretch" => parse_font_stretch(input, p, line),
        "Font.OpticalSizing" => parse_optical_sizing(input, p, line),
        "Font.SizeAdjust" => parse_size_adjust(input, p, line),
        "Text.Variations" | "Font.Features" => parse_variations(input, p, line, key),
        "Text.LineHeight" => parse_line_height(input, p, line),
        "Text.LetterSpacing" | "Text.WordSpacing" => {
            parse_numeric_with_normal(input, p, line, key.name())
        }
        "Text.Transform" => parse_text_transform(input, p, line),
        "White.Space" => parse_white_space(input, p, line),
        "Text.Indent" => parse_indent(input, p, line),
        "Text.Stroke" => parse_text_stroke(input, p, line),
        "Text.Emphasis" => parse_text_emphasis(input, p, line),
        "Tab.Size" => parse_tab_size(input, p, line),
        "Text.Decoration" => parse_decoration_line(input, p, line),
        "Text.DecorationColor" => parse_color_value(input, p, line, "text-decoration-color"),
        "Text.AlignLast" => parse_align_last(input, p, line),
        _ => Err(()),
    }
}

// ---------------------------------------------------------------------------
//  G01 — font-family
// ---------------------------------------------------------------------------

/// Store the primary name as `Str` so the existing `Node::font_family()`
/// getter works unchanged (🟢 end-to-end for the first family). The full
/// `FontFamily` list is available to tests and to a future core value type.
fn parse_font_family(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let family = FontFamily::parse(input).ok_or_else(|| {
        record(
            p,
            line,
            "invalid font-family list.",
            &["\"Segoe UI\", sans-serif", "\"Arial\"", "monospace"],
        );
    })?;
    let primary = family.primary_name().unwrap_or("");
    Ok(zephyra_core::text::text_value(primary.to_string()))
}

// ---------------------------------------------------------------------------
//  G02 — font-weight
// ---------------------------------------------------------------------------

fn weight_keyword(word: &str) -> Option<f32> {
    if word.eq_ignore_ascii_case("normal") {
        Some(400.0)
    } else if word.eq_ignore_ascii_case("bold") {
        Some(700.0)
    } else if word.eq_ignore_ascii_case("bolder") {
        // No parent weight at parse time; use the common browser relative
        // fallback (one step up from Regular).
        Some(700.0)
    } else if word.eq_ignore_ascii_case("lighter") {
        Some(300.0)
    } else {
        None
    }
}

fn parse_font_weight(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = ["normal", "bold", "bolder", "lighter", "100", "900"];
    let weight = match input.next().map_err(|_| ())? {
        Token::Ident(w) => match weight_keyword(w.as_ref()) {
            Some(value) => value,
            None => {
                return fail(
                    p,
                    line,
                    &format!("invalid font-weight '{}'.", w.as_ref()),
                    &want,
                )
            }
        },
        Token::Number { value, .. } | Token::Dimension { value, .. } => *value,
        other => {
            return fail(
                p,
                line,
                &format!("unexpected token in font-weight: {other:?}."),
                &want,
            )
        }
    };
    if !weight.is_finite() || !(1.0..=1000.0).contains(&weight) {
        return fail(
            p,
            line,
            &format!("font-weight {weight} is outside 1..=1000."),
            &want,
        );
    }
    Ok(PropertyValue::float(weight))
}

// ---------------------------------------------------------------------------
//  G03 / font-stretch / G13 — new font keys
// ---------------------------------------------------------------------------

fn parse_font_style(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = ["normal", "italic", "oblique"];
    let word = expect_word(input, p, line, "font-style", &want)?;
    let style = match word.as_str() {
        "normal" => FontStyle::Normal,
        "italic" => FontStyle::Italic,
        "oblique" => FontStyle::Oblique,
        _ => return fail(p, line, &format!("invalid font-style '{word}'."), &want),
    };
    // 🔴 renderer-pending: no shaper field consumes this yet.
    Ok(PropertyValue::custom(style))
}

fn parse_font_stretch(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = ["normal", "condensed", "expanded", "85%"];
    let value = match input.next().map_err(|_| ())? {
        Token::Ident(w) => match FontStretch::parse(w.as_ref()) {
            Some(v) => v,
            None => {
                return fail(
                    p,
                    line,
                    &format!("invalid font-stretch '{}'.", w.as_ref()),
                    &want,
                )
            }
        },
        Token::Percentage { unit_value, .. } => {
            // cssparser reports percentages divided by 100: 85% → 0.85.
            let pct = (unit_value * 100.0).round();
            if !pct.is_finite() || !(50.0..=200.0).contains(&pct) {
                return fail(p, line, "font-stretch percentage is out of range.", &want);
            }
            FontStretch::Percentage(pct as u16)
        }
        other => {
            return fail(
                p,
                line,
                &format!("unexpected token in font-stretch: {other:?}."),
                &want,
            )
        }
    };
    // 🔴 renderer-pending: variable-font width axis is not consumed yet.
    Ok(PropertyValue::custom(value))
}

fn parse_optical_sizing(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = ["on", "off", "auto"];
    let word = expect_word(input, p, line, "font-optical-sizing", &want)?;
    let on = match word.as_str() {
        "on" | "auto" => true,
        "off" => false,
        _ => {
            return fail(
                p,
                line,
                &format!("invalid font-optical-sizing '{word}'."),
                &want,
            )
        }
    };
    // 🔴 renderer-pending: shaper must apply the optical-size axis.
    Ok(PropertyValue::bool(on))
}

fn parse_size_adjust(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = ["0.5", "50%"];
    let value = match input.next().map_err(|_| ())? {
        Token::Number { value, .. } => *value,
        Token::Percentage { unit_value, .. } => *unit_value,
        other => {
            return fail(
                p,
                line,
                &format!("unexpected token in font-size-adjust: {other:?}."),
                &want,
            )
        }
    };
    if !value.is_finite() || value < 0.0 {
        return fail(
            p,
            line,
            "font-size-adjust must be a non-negative number.",
            &want,
        );
    }
    // 🔴 renderer-pending: shaper must use the x-height ratio.
    Ok(PropertyValue::float(value))
}

// ---------------------------------------------------------------------------
//  G04 / G05 — aliases that reuse existing structured parsers
// ---------------------------------------------------------------------------

fn parse_axis_pairs(input: &mut Parser<'_, '_>, variations: bool) -> Option<Vec<(String, f32)>> {
    let mut out = Vec::new();
    loop {
        let tag = match input.next().ok()? {
            Token::Comma => continue,
            Token::Ident(w) => w.as_ref().to_string(),
            Token::QuotedString(s) => s.as_ref().to_string(),
            _ => break,
        };
        if tag.len() != 4 {
            return None;
        }
        match input.next().ok() {
            Some(Token::Delim('=')) => out.push((tag, text_extra::next_number(input)?)),
            Some(Token::Number { value, .. }) | Some(Token::Dimension { value, .. }) => {
                out.push((tag, *value))
            }
            // G05 convenience: `ss01 on` / `tnum off`.
            Some(Token::Ident(w)) if !variations && w.as_ref().eq_ignore_ascii_case("on") => {
                out.push((tag, 1.0))
            }
            Some(Token::Ident(w)) if !variations && w.as_ref().eq_ignore_ascii_case("off") => {
                out.push((tag, 0.0))
            }
            _ => return None,
        }
        if input.is_exhausted() {
            break;
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn parse_variations(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &PropertyKey,
) -> Result<PropertyValue, ()> {
    let variations = key.name() == "Text.Variations";
    let want: &[&str] = if variations {
        &["wght=700", "wdth=85"]
    } else {
        &["tnum=1", "ss01=on"]
    };
    // Exactly the shapes produced by `value_text` for the canonical names, so
    // the aliases and the canonical spellings are interchangeable.
    let pairs = parse_axis_pairs(input, variations).ok_or_else(|| {
        record(p, line, &format!("invalid {}.", key.name()), want);
    })?;
    if variations {
        let out: Vec<([u8; 4], f32)> = pairs
            .into_iter()
            .map(|(tag, value)| {
                let mut bytes = [0u8; 4];
                bytes.copy_from_slice(tag.as_bytes());
                (bytes, value)
            })
            .collect();
        Ok(PropertyValue::custom(out))
    } else {
        let out: Vec<(u32, u32)> = pairs
            .into_iter()
            .map(|(tag, value)| {
                let mut bytes = [0u8; 4];
                bytes.copy_from_slice(tag.as_bytes());
                (u32::from_be_bytes(bytes), value as u32)
            })
            .collect();
        Ok(PropertyValue::custom(out))
    }
}

// ---------------------------------------------------------------------------
//  CSS aliases for existing numeric keys
// ---------------------------------------------------------------------------

fn parse_line_height(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = ["normal", "1.5", "24px", "150%"];
    let value = match input.next().map_err(|_| ())? {
        Token::Ident(w) if w.as_ref().eq_ignore_ascii_case("normal") => f32::NAN,
        Token::Number { value, .. } | Token::Dimension { value, .. } => *value,
        Token::Percentage { unit_value, .. } => *unit_value,
        other => {
            return fail(
                p,
                line,
                &format!("unexpected token in line-height: {other:?}."),
                &want,
            )
        }
    };
    // NOTE: core currently interprets Text.LineHeight as a multiplier; a px
    // length is stored as DIP with the unit discarded per zstyle convention.
    // True absolute line boxes need a core getter change (see manifest).
    Ok(PropertyValue::float(value))
}

fn parse_numeric_with_normal(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key_name: &str,
) -> Result<PropertyValue, ()> {
    let css = if key_name == "Text.LetterSpacing" {
        "letter-spacing"
    } else {
        "word-spacing"
    };
    let want = ["normal", "2px", "-1px"];
    let value = match input.next().map_err(|_| ())? {
        Token::Ident(w) if w.as_ref().eq_ignore_ascii_case("normal") => f32::NAN,
        Token::Number { value, .. } | Token::Dimension { value, .. } => *value,
        Token::Percentage { unit_value, .. } => *unit_value,
        other => {
            return fail(
                p,
                line,
                &format!("unexpected token in {css}: {other:?}."),
                &want,
            )
        }
    };
    Ok(PropertyValue::float(value))
}

fn parse_indent(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = ["24px", "-8px", "5%"];
    let value = match input.next().map_err(|_| ())? {
        Token::Number { value, .. } | Token::Dimension { value, .. } => *value,
        Token::Percentage { unit_value, .. } => *unit_value,
        other => {
            return fail(
                p,
                line,
                &format!("unexpected token in text-indent: {other:?}."),
                &want,
            )
        }
    };
    // 🔴 renderer-pending: no first-line layout pass consumes this yet.
    Ok(PropertyValue::float(value))
}

fn parse_tab_size(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = ["4", "8px", "normal"];
    let value = match input.next().map_err(|_| ())? {
        Token::Ident(w) if w.as_ref().eq_ignore_ascii_case("normal") => f32::NAN,
        Token::Number { value, .. } | Token::Dimension { value, .. } if *value >= 0.0 => *value,
        other => return fail(p, line, &format!("invalid tab-size: {other:?}."), &want),
    };
    // 🔴 renderer-pending: shaper must expand tabs.
    Ok(PropertyValue::float(value))
}

// ---------------------------------------------------------------------------
//  G06–G10 — structured, renderer-pending values
// ---------------------------------------------------------------------------

fn parse_text_transform(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = ["none", "capitalize", "uppercase", "lowercase"];
    let word = expect_word(input, p, line, "text-transform", &want)?;
    let value = match word.as_str() {
        "none" => TextTransform::None,
        "capitalize" => TextTransform::Capitalize,
        "uppercase" => TextTransform::Uppercase,
        "lowercase" => TextTransform::Lowercase,
        _ => return fail(p, line, &format!("invalid text-transform '{word}'."), &want),
    };
    // 🔴 renderer-pending: case mapping belongs to the shaper.
    Ok(PropertyValue::custom(value))
}

fn parse_white_space(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = [
        "normal",
        "nowrap",
        "pre",
        "pre-wrap",
        "pre-line",
        "break-spaces",
    ];
    let word = expect_word(input, p, line, "white-space", &want)?;
    let value = match word.as_str() {
        "normal" => WhiteSpace::Normal,
        "nowrap" => WhiteSpace::Nowrap,
        "pre" => WhiteSpace::Pre,
        "pre-wrap" => WhiteSpace::PreWrap,
        "pre-line" => WhiteSpace::PreLine,
        "break-spaces" => WhiteSpace::BreakSpaces,
        _ => return fail(p, line, &format!("invalid white-space '{word}'."), &want),
    };
    // 🔴 renderer-pending: layout wrapping/collapse pass.
    Ok(PropertyValue::custom(value))
}

/// Read a colour token (hex / `@token` / `transparent`) into the structured
/// field form. Reuses the shared hex parser so diagnostics never diverge.
fn next_color_or_token(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
    css: &str,
) -> Result<ColorOrToken, ()> {
    let want = ["#rgb", "#rrggbb", "#rrggbbaa", "@token", "transparent"];
    match input.next().map_err(|_| ())? {
        Token::Hash(h) | Token::IDHash(h) => match parse_hex_color(h) {
            Some(color) => Ok(ColorOrToken::Color(color)),
            None => fail(p, line, &format!("invalid color in {css}."), &want),
        },
        Token::AtKeyword(t) => Ok(ColorOrToken::Token(t.to_string())),
        Token::Ident(w) if w.as_ref().eq_ignore_ascii_case("transparent") => {
            Ok(ColorOrToken::transparent())
        }
        other => fail(
            p,
            line,
            &format!("unexpected color token in {css}: {other:?}."),
            &want,
        ),
    }
}

fn parse_text_stroke(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = ["1px #ff000080", "2px @accent_fill", "none"];
    // Peek for `none` without consuming the width token on the normal path.
    let cleared = input
        .try_parse(|i| match i.next() {
            Ok(Token::Ident(w)) if w.as_ref().eq_ignore_ascii_case("none") => Ok(()),
            _ => Err(()),
        })
        .is_ok();
    if cleared {
        return Ok(PropertyValue::custom(TextStroke {
            width: 0.0,
            color: ColorOrToken::transparent(),
        }));
    }
    let width = expect_number(input, p, line, "text-stroke width", &want)?;
    if width < 0.0 {
        return fail(p, line, "text-stroke width must not be negative.", &want);
    }
    let color = next_color_or_token(input, p, line, "text-stroke")?;
    // 🔴 renderer-pending: glyph outline rasterization.
    Ok(PropertyValue::custom(TextStroke { width, color }))
}

fn parse_text_emphasis(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = ["filled circle @accent_fill", "open dot #ff0000", "none"];
    let mut emphasis = TextEmphasis {
        enabled: true,
        style: None,
        mark: None,
        color: ColorOrToken::transparent(),
    };
    let mut any = false;
    while !input.is_exhausted() {
        match input.next().map_err(|_| ())? {
            Token::Ident(w) => {
                let word = w.as_ref();
                if word.eq_ignore_ascii_case("none") {
                    return Ok(PropertyValue::custom(TextEmphasis::none()));
                }
                let style = if word.eq_ignore_ascii_case("filled") {
                    Some(EmphasisStyle::Filled)
                } else if word.eq_ignore_ascii_case("open") {
                    Some(EmphasisStyle::Open)
                } else {
                    None
                };
                let mark = if word.eq_ignore_ascii_case("dot") {
                    Some(EmphasisMark::Dot)
                } else if word.eq_ignore_ascii_case("circle") {
                    Some(EmphasisMark::Circle)
                } else if word.eq_ignore_ascii_case("double-circle") {
                    Some(EmphasisMark::DoubleCircle)
                } else if word.eq_ignore_ascii_case("triangle") {
                    Some(EmphasisMark::Triangle)
                } else if word.eq_ignore_ascii_case("sesame") {
                    Some(EmphasisMark::Sesame)
                } else {
                    None
                };
                if style.is_some() {
                    emphasis.style = style;
                    any = true;
                } else if mark.is_some() {
                    emphasis.mark = mark;
                    any = true;
                } else {
                    return fail(
                        p,
                        line,
                        &format!("invalid text-emphasis keyword '{word}'."),
                        &want,
                    );
                }
            }
            Token::Hash(h) | Token::IDHash(h) => {
                emphasis.color = match parse_hex_color(h) {
                    Some(color) => ColorOrToken::Color(color),
                    None => return fail(p, line, "invalid text-emphasis color.", &want),
                };
                any = true;
            }
            Token::AtKeyword(t) => {
                emphasis.color = ColorOrToken::Token(t.to_string());
                any = true;
            }
            other => {
                return fail(
                    p,
                    line,
                    &format!("unexpected token in text-emphasis: {other:?}."),
                    &want,
                )
            }
        }
    }
    if !any {
        return fail(p, line, "invalid text-emphasis.", &want);
    }
    // 🔴 renderer-pending: shaper + raster for emphasis marks.
    Ok(PropertyValue::custom(emphasis))
}

// ---------------------------------------------------------------------------
//  G12 / text-align-last — aliases around existing core text types
// ---------------------------------------------------------------------------

fn parse_color_value(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
    css: &str,
) -> Result<PropertyValue, ()> {
    // `ColorOrToken` 现在是 core/vector 的规范类型，不能在那里反向依赖
    // `PropertyValue`；转换放在编译器这一侧，行为与原来逐字一致。
    next_color_or_token(input, p, line, css).map(|c| match c {
        ColorOrToken::Color(color) => PropertyValue::color(color),
        ColorOrToken::Token(token) => PropertyValue::Resource(token.into()),
    })
}

fn parse_decoration_line(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = ["none", "underline", "overline", "line-through"];
    let mut d = TextDecoration::default();
    let mut any = false;
    while !input.is_exhausted() {
        let word = expect_word(input, p, line, "text-decoration-line", &want)?;
        match word.as_str() {
            "none" => {
                d = TextDecoration::default();
                any = true;
            }
            "underline" => {
                d.underline = true;
                any = true;
            }
            "overline" => {
                d.overline = true;
                any = true;
            }
            // CSS calls it `line-through`; zstyle calls it `strikethrough`.
            "strikethrough" | "line-through" => {
                d.strikethrough = true;
                any = true;
            }
            _ => {
                return fail(
                    p,
                    line,
                    &format!("invalid text-decoration-line '{word}'."),
                    &want,
                )
            }
        }
    }
    if !any {
        return fail(p, line, "invalid text-decoration-line.", &want);
    }
    Ok(PropertyValue::custom(d))
}

fn parse_align_last(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = ["auto", "left", "center", "right", "justify"];
    let word = expect_word(input, p, line, "text-align-last", &want)?;
    let align = match word.as_str() {
        "auto" => None,
        "left" => Some(TextAlign::Left),
        "center" => Some(TextAlign::Center),
        "right" => Some(TextAlign::Right),
        "justify" => Some(TextAlign::Justify),
        _ => {
            return fail(
                p,
                line,
                &format!("invalid text-align-last '{word}'."),
                &want,
            )
        }
    };
    // 🔴 renderer-pending: layout must apply this to the last line of a paragraph.
    Ok(PropertyValue::custom(align))
}
