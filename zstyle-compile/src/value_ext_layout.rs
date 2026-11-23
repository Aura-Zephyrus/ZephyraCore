//! WP6 layout value parser (gaps G55-G66).
//!
//! Implements the extension contract from `value.rs`:
//!
//! ```text
//! pub(crate) fn parse_layout_ext(
//!     input: &mut cssparser::Parser,
//!     p: &mut ZstyleParser<'_>,
//!     line: u32,
//!     key: &'static PropertyKey,
//! ) -> Option<Result<PropertyValue, ()>>;
//! ```
//!
//! These keys do **not exist yet** — they are created by the integrator from
//! the manifest. Until then the dispatcher cannot use `ptr::eq(key, &props::X)`,
//! so the parser claims keys by `key.name()`. `HANDLED_KEY_NAMES` is the exact
//! list the integrator must use when defining the keys; a mismatch produces a
//! clear "unknown value" error instead of a silent no-op, by design.
//!
//! All branches claim their key **before** touching `input`. `repeat(...)`,
//! `url(...)` and gradient values are parsed from the un-advanced parser via
//! `parse_nested_block`, the same way `filter:` functions are handled.

use std::sync::Arc;

use cssparser::{Parser, Token};
use zephyra_core::core::Color;
use zephyra_core::layout::Overflow;
use zephyra_core::property::{PropertyKey, PropertyValue};

// Manifest-directed (P3): the value types were relocated to `zephyra-core` so
// core getters can consume them; this parser now imports them from there.
use super::value_core::{parse_hex_color, unexpected};
use crate::parse::ZstyleParser;
use zephyra_core::layout_extra::*;

/// Exact `PropertyKey::name()` strings this module claims. The integrator
/// defines the keys with these names (see the integration manifest).
///
/// Renderer-pending (syntax-only 🔴): the table is the parser/renderer handoff
/// manifest and is checked by `layout_ext_tests.rs::handled_key_names_are_unique`;
/// the layout renderer will consume it when it lands.
#[allow(dead_code)]
pub(crate) const HANDLED_KEY_NAMES: &[&str] = &[
    "ZIndex", // G58
    "Outline",
    "OutlineWidth",
    "OutlineColor",
    "OutlineStyle",
    "OutlineOffset", // G63
    "Margin",
    "MarginTop",
    "MarginRight",
    "MarginBottom",
    "MarginLeft", // G56
    "GridTemplateColumns",
    "GridTemplateRows",
    "GridAutoFlow",
    "GridArea", // G55
    "MaskImage",
    "MaskMode",
    "MaskComposite", // G65
    "PaddingTop",
    "PaddingRight",
    "PaddingBottom",
    "PaddingLeft", // G57
    "OverflowX",
    "OverflowY",
    "OverflowClipMargin", // G59
    "AspectRatio",
    "BoxSizing", // G60
    "StickyTop", // G61 (position: sticky itself needs a core Position variant)
    "ScrollBehavior",
    "ScrollSnapType",
    "ScrollbarWidth", // G62
    "ObjectFit",
    "ObjectPosition",
    "ImageRendering", // G64
    "StrokeWidth",
    "StrokeColor",
    "FillRule", // G66
];

/// Extension contract. `None` = not our key; `Some(..)` = handled.
pub(crate) fn parse_layout_ext(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &'static PropertyKey,
) -> Option<Result<PropertyValue, ()>> {
    // No `input.next()` before this match: function/list values must see the
    // first token in `parse_*` (see value.rs module docs).
    Some(match key.name() {
        "ZIndex" => parse_z_index(input, p, line),
        "Outline" => parse_outline(input, p, line),
        "OutlineWidth" => parse_side_length(input, p, line, "outline-width"),
        "OutlineColor" => parse_paint_color(input, p, line, "outline-color"),
        "OutlineStyle" => parse_outline_style(input, p, line),
        "OutlineOffset" => parse_side_length(input, p, line, "outline-offset"),
        "Margin" => parse_margin(input, p, line),
        "MarginTop" | "MarginRight" | "MarginBottom" | "MarginLeft" => {
            parse_side_length(input, p, line, "margin side")
        }
        "GridTemplateColumns" | "GridTemplateRows" => parse_grid_tracks(input, p, line),
        "GridAutoFlow" => parse_grid_auto_flow(input, p, line),
        "GridArea" => parse_grid_area(input, p, line),
        "MaskImage" => parse_mask_image(input, p, line),
        "MaskMode" => parse_mask_mode(input, p, line),
        "MaskComposite" => parse_mask_composite(input, p, line),
        "PaddingTop" | "PaddingRight" | "PaddingBottom" | "PaddingLeft" => {
            parse_side_length(input, p, line, "padding side")
        }
        "OverflowX" | "OverflowY" => parse_overflow_axis(input, p, line),
        "OverflowClipMargin" => parse_side_length(input, p, line, "overflow-clip-margin"),
        "AspectRatio" => parse_aspect_ratio(input, p, line),
        "BoxSizing" => parse_box_sizing(input, p, line),
        "StickyTop" => parse_side_length(input, p, line, "sticky-top"),
        "ScrollBehavior" => parse_scroll_behavior(input, p, line),
        "ScrollSnapType" => parse_scroll_snap_type(input, p, line),
        "ScrollbarWidth" => parse_scrollbar_width(input, p, line),
        "ObjectFit" => parse_object_fit(input, p, line),
        "ObjectPosition" => parse_object_position(input, p, line),
        "ImageRendering" => parse_image_rendering(input, p, line),
        "StrokeWidth" => parse_side_length(input, p, line, "stroke-width"),
        "StrokeColor" => parse_paint_color(input, p, line, "stroke-color"),
        "FillRule" => parse_fill_rule(input, p, line),
        _ => return None,
    })
}

// ------------------------------------------------------------------- helpers

fn fail(
    p: &mut ZstyleParser<'_>,
    line: u32,
    msg: &str,
    want: &[&str],
) -> Result<PropertyValue, ()> {
    p.errors.push(unexpected(p, line, msg, want));
    Err(())
}

/// Reject unconsumed tokens so a typo cannot silently truncate a list.
fn no_leftover(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    want: &[&str],
) -> Result<(), ()> {
    match input.next() {
        Ok(Token::WhiteSpace(_)) | Ok(Token::Comment(_)) | Err(_) => Ok(()),
        Ok(_) => {
            p.errors
                .push(unexpected(p, line, "has trailing tokens here.", want));
            Err(())
        }
    }
}

/// Number token: `5`, `5px` and `50%` all become a bare float, per zstyle
/// convention (units are parsed and discarded; percentages use `unit_value`).
fn num_token(token: &Token<'_>) -> Option<f32> {
    match token {
        Token::Number { value, .. } | Token::Dimension { value, .. } => Some(*value),
        Token::Percentage { unit_value, .. } => Some(*unit_value),
        _ => None,
    }
}

fn int_token(token: &Token<'_>) -> Option<i32> {
    match token {
        Token::Number {
            value, int_value, ..
        }
        | Token::Dimension {
            value, int_value, ..
        } => int_value
            .or_else(|| (value.fract() == 0.0 && value.is_finite()).then_some(*value as i32)),
        _ => None,
    }
}

fn next_num(input: &mut Parser) -> Option<f32> {
    let token = input.next().ok()?;
    num_token(token)
}

fn next_word(input: &mut Parser) -> Option<String> {
    match input.next().ok()? {
        Token::Ident(word) => Some(word.as_ref().to_ascii_lowercase()),
        _ => None,
    }
}

fn word_is(word: &str, expected: &str) -> bool {
    word.eq_ignore_ascii_case(expected)
}

/// A single numeric length (also used by all per-side keys).
fn parse_side_length(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    what: &str,
) -> Result<PropertyValue, ()> {
    let Some(value) = next_num(input) else {
        return fail(
            p,
            line,
            &format!("expected a length for {what}."),
            &["4px", "0"],
        );
    };
    no_leftover(input, p, line, &["4px", "0"])?;
    Ok(PropertyValue::float(value))
}

/// `#hex` / `transparent` / `@token` for outline-color and stroke-color.
fn parse_paint_color(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    what: &str,
) -> Result<PropertyValue, ()> {
    let want = &["#rrggbb", "transparent", "@theme-token"][..];
    let token = match input.next() {
        Ok(token) => token,
        Err(_) => return fail(p, line, &format!("expected a color for {what}."), want),
    };
    let value = match token {
        Token::Hash(h) | Token::IDHash(h) => match parse_hex_color(h) {
            Some(c) => PropertyValue::color(c),
            None => return fail(p, line, &format!("invalid color for {what}."), want),
        },
        Token::AtKeyword(tok) => PropertyValue::Resource(tok.to_string().into()),
        Token::Ident(word) if word_is(word, "transparent") => {
            PropertyValue::color(Color::rgba(0.0, 0.0, 0.0, 0.0))
        }
        _ => return fail(p, line, &format!("expected a color for {what}."), want),
    };
    no_leftover(input, p, line, want)?;
    Ok(value)
}

// ------------------------------------------------------------------- G58

fn parse_z_index(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["5", "-1", "auto"][..];
    let token = match input.next() {
        Ok(token) => token,
        Err(_) => return fail(p, line, "expected an integer or auto for z-index.", want),
    };
    let z = match token {
        Token::Ident(word) if word_is(word, "auto") => ZIndex::Auto,
        Token::Number { value, .. } | Token::Dimension { value, .. } => {
            if !value.is_finite() || value.fract() != 0.0 {
                return fail(p, line, "z-index must be an integer or auto.", want);
            }
            ZIndex::Value(*value as i32)
        }
        _ => return fail(p, line, "expected an integer or auto for z-index.", want),
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(z))
}

// ------------------------------------------------------------------- G63

fn outline_style_from(word: &str) -> Option<OutlineStyle> {
    if word_is(word, "none") {
        Some(OutlineStyle::None)
    } else if word_is(word, "solid") {
        Some(OutlineStyle::Solid)
    } else if word_is(word, "dashed") {
        Some(OutlineStyle::Dashed)
    } else if word_is(word, "dotted") {
        Some(OutlineStyle::Dotted)
    } else if word_is(word, "double") {
        Some(OutlineStyle::Double)
    } else {
        None
    }
}

fn parse_outline_style(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let Some(word) = next_word(input) else {
        return fail(
            p,
            line,
            "expected an outline style.",
            &["solid", "dashed", "none"],
        );
    };
    let Some(style) = outline_style_from(&word) else {
        return fail(
            p,
            line,
            &format!("unknown outline style '{word}'."),
            &["none", "solid", "dashed", "dotted", "double"],
        );
    };
    no_leftover(
        input,
        p,
        line,
        &["none", "solid", "dashed", "dotted", "double"],
    )?;
    Ok(PropertyValue::custom(style))
}

/// `outline: 2px solid @accent_fill` — width / style / color in any order.
///
/// If no style is written, `solid` is used: CSS's initial `none` would make a
/// shorthand with a width and color paint nothing, which reads like a silent
/// no-op in a stylesheet. `outline: none` is the explicit way to disable it.
fn parse_outline(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["2px solid @accent_fill", "1px solid #ff0000", "none"][..];
    let mut width: Option<f32> = None;
    let mut style: Option<OutlineStyle> = None;
    let mut color: Option<OutlineColor> = None;

    loop {
        let token = match input.next() {
            Ok(token) => token,
            Err(_) => break,
        };
        if let Some(v) = num_token(token) {
            if width.is_some() {
                return fail(p, line, "outline has two widths.", want);
            }
            width = Some(v);
            continue;
        }
        match token {
            Token::Ident(word) => {
                let w = word.as_ref();
                if let Some(s) = outline_style_from(w) {
                    if style.is_some() {
                        return fail(p, line, "outline has two styles.", want);
                    }
                    style = Some(s);
                } else if word_is(w, "transparent") {
                    color = Some(OutlineColor::color(Color::rgba(0.0, 0.0, 0.0, 0.0)));
                } else {
                    return fail(p, line, &format!("unknown outline keyword '{w}'."), want);
                }
            }
            Token::Hash(h) | Token::IDHash(h) => {
                let Some(c) = parse_hex_color(h) else {
                    return fail(p, line, "invalid outline color.", want);
                };
                color = Some(OutlineColor::color(c));
            }
            Token::AtKeyword(tok) => color = Some(OutlineColor::token(tok)),
            _ => return fail(p, line, "unexpected token in outline.", want),
        }
    }
    if width.is_none() && style.is_none() && color.is_none() {
        return fail(p, line, "expected an outline value.", want);
    }
    let style = style.unwrap_or(OutlineStyle::Solid);
    let width = width.unwrap_or(0.0);
    let color = color.unwrap_or_else(|| OutlineColor::color(Color::rgba(0.0, 0.0, 0.0, 1.0)));
    Ok(PropertyValue::custom(Outline::new(width, style, color)))
}

// ------------------------------------------------------------------- G56

/// `margin: 4px` / `8px 12px` / `8px 12px 16px` / `8px 12px 16px 20px`.
fn parse_margin(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["4px", "8px 12px", "8px 12px 16px 20px"][..];
    let mut nums = Vec::new();
    loop {
        match input.next() {
            Ok(Token::Comma) => continue,
            Ok(token) => match num_token(token) {
                Some(v) => nums.push(v),
                None => return fail(p, line, "margin accepts only lengths.", want),
            },
            Err(_) => break,
        }
    }
    if !(1..=4).contains(&nums.len()) {
        return fail(p, line, "margin accepts 1 to 4 lengths.", want);
    }
    let Some(margin) = Margin::from_values(&nums) else {
        return fail(p, line, "margin accepts 1 to 4 lengths.", want);
    };
    Ok(PropertyValue::custom(margin))
}

// ------------------------------------------------------------------- G55

fn track_from_token(token: &Token<'_>) -> Option<GridTrackSize> {
    match token {
        Token::Dimension { value, unit, .. } if unit.eq_ignore_ascii_case("fr") => {
            Some(GridTrackSize::Fr(*value))
        }
        Token::Dimension { value, .. } | Token::Number { value, .. } => {
            Some(GridTrackSize::Px(*value))
        }
        Token::Percentage { unit_value, .. } => Some(GridTrackSize::Percent(*unit_value)),
        Token::Ident(word) if word_is(word, "auto") => Some(GridTrackSize::Auto),
        _ => None,
    }
}

/// Body of `repeat(<count>, <track>+)`; returns the expanded track list.
fn parse_repeat_inner(args: &mut Parser) -> Result<Vec<GridTrackSize>, ()> {
    let mut count: Option<i32> = None;
    let mut pattern: Vec<GridTrackSize> = Vec::new();
    loop {
        match args.next() {
            Ok(Token::Comma) => continue,
            Ok(token) => {
                if count.is_none() {
                    if let Some(n) = int_token(token) {
                        if !(1..=1024).contains(&n) {
                            return Err(());
                        }
                        count = Some(n);
                        continue;
                    }
                }
                pattern.push(track_from_token(token).ok_or(())?);
            }
            Err(_) => break,
        }
    }
    let count = count.ok_or(())?;
    if pattern.is_empty() {
        return Err(());
    }
    Ok((0..count).flat_map(|_| pattern.clone()).collect())
}

fn parse_grid_tracks(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["1fr 2fr", "repeat(3, 1fr) 100px", "auto 120px"][..];
    let mut tracks: Vec<GridTrackSize> = Vec::new();
    loop {
        let token = match input.next() {
            Ok(token) => token,
            Err(_) => break,
        };
        match token {
            Token::Comma => continue,
            Token::Function(name) if name.as_ref().eq_ignore_ascii_case("repeat") => {
                let got = input.parse_nested_block(|args| {
                    Ok::<_, cssparser::ParseError<()>>(parse_repeat_inner(args))
                });
                match got {
                    Ok(Ok(expanded)) => tracks.extend(expanded),
                    _ => return fail(p, line, "repeat() expects a count and track sizes.", want),
                }
            }
            Token::Function(name) => {
                return fail(
                    p,
                    line,
                    &format!("unknown grid function '{}'.", name.as_ref()),
                    want,
                )
            }
            other => match track_from_token(other) {
                Some(track) => tracks.push(track),
                None => return fail(p, line, "unknown grid track size.", want),
            },
        }
    }
    if tracks.is_empty() {
        return fail(p, line, "expected at least one grid track.", want);
    }
    Ok(PropertyValue::custom(tracks))
}

fn parse_grid_auto_flow(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["row", "column", "row dense", "column dense"][..];
    let first = next_word(input).ok_or_else(|| {
        p.errors.push(unexpected(
            p,
            line,
            "expected a grid auto flow value.",
            want,
        ));
    })?;
    let dense = match input.next() {
        Ok(Token::Ident(word)) if word_is(word, "dense") => true,
        Err(_) => false,
        _ => {
            return fail(
                p,
                line,
                "grid-auto-flow accepts only 'dense' as a second word.",
                want,
            )
        }
    };
    let flow = match (first.as_str(), dense) {
        ("row", false) => GridAutoFlow::Row,
        ("row", true) => GridAutoFlow::RowDense,
        ("column", false) => GridAutoFlow::Column,
        ("column", true) => GridAutoFlow::ColumnDense,
        _ => return fail(p, line, &format!("unknown grid-auto-flow '{first}'."), want),
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(flow))
}

fn parse_grid_area(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["1 / 2 / 3 / 4", "auto", "1 / span 2"][..];
    let mut lines: Vec<GridLine> = Vec::new();
    let mut need_value = true;
    loop {
        let token = match input.next() {
            Ok(token) => token,
            Err(_) => break,
        };
        match token {
            Token::Delim('/') => {
                if need_value {
                    return fail(p, line, "grid-area has an empty line position.", want);
                }
                need_value = true;
            }
            Token::Comma => return fail(p, line, "grid-area uses '/', not ','.", want),
            token => {
                if !need_value {
                    return fail(p, line, "grid-area lines must be separated by '/'.", want);
                }
                let grid_line = match token {
                    Token::Number { .. } | Token::Dimension { .. } => {
                        let Some(n) = int_token(token) else {
                            return fail(p, line, "grid line numbers must be integers.", want);
                        };
                        GridLine::line(n)
                    }
                    Token::Ident(word) => {
                        let w = word.as_ref().to_ascii_lowercase();
                        if w == "auto" {
                            GridLine::Auto
                        } else if w == "span" {
                            let Some(n) = next_num(input).and_then(|v| {
                                (v.is_finite() && v.fract() == 0.0).then_some(v as i32)
                            }) else {
                                return fail(p, line, "span expects an integer.", want);
                            };
                            GridLine::span(n)
                        } else {
                            GridLine::named(&w)
                        }
                    }
                    _ => return fail(p, line, "expected a grid line.", want),
                };
                lines.push(grid_line);
                if lines.len() > 4 {
                    return fail(p, line, "grid-area accepts at most 4 lines.", want);
                }
                need_value = false;
            }
        }
    }
    if need_value {
        return fail(p, line, "grid-area ends with an empty line position.", want);
    }
    let Some(area) = GridArea::from_values(lines) else {
        return fail(p, line, "grid-area accepts 1 to 4 lines.", want);
    };
    Ok(PropertyValue::custom(area))
}

// ------------------------------------------------------------------- G65

fn mask_color_from_token(token: &Token<'_>) -> Option<MaskColor> {
    match token {
        Token::Hash(h) | Token::IDHash(h) => parse_hex_color(h).map(MaskColor::Color),
        Token::AtKeyword(tok) => Some(MaskColor::Token(Arc::from(tok.as_ref()))),
        Token::Ident(word) if word_is(word, "transparent") => {
            Some(MaskColor::Color(Color::rgba(0.0, 0.0, 0.0, 0.0)))
        }
        _ => None,
    }
}

/// Gradient grammar accepted in `mask-image`: an optional angle (`90deg` /
/// `0.25turn`), optional shape/anchor words (`circle`, `at center`, `to right`),
/// then at least two comma-separated color stops.
fn parse_mask_gradient(args: &mut Parser) -> Option<MaskGradient> {
    let mut angle = None;
    let mut stops: Vec<MaskStop> = Vec::new();
    loop {
        let token = match args.next() {
            Ok(token) => token,
            Err(_) => break,
        };
        match token {
            Token::Dimension { value, unit, .. } if unit.eq_ignore_ascii_case("deg") => {
                angle = Some(value.to_radians())
            }
            Token::Dimension { value, unit, .. } if unit.eq_ignore_ascii_case("turn") => {
                angle = Some(value * std::f32::consts::TAU)
            }
            Token::Comma => continue,
            Token::Ident(word) if word_is(word, "at") || word_is(word, "to") => {
                // Consume the following anchor/direction token: it describes
                // the gradient geometry, not a color stop.
                let _ = args.next();
            }
            Token::Ident(word)
                if word_is(word, "circle")
                    || word_is(word, "ellipse")
                    || word_is(word, "left")
                    || word_is(word, "right")
                    || word_is(word, "top")
                    || word_is(word, "bottom")
                    || word_is(word, "center") => {}
            token => {
                let color = mask_color_from_token(token)?;
                let mut position = None;
                if let Ok(next) = args.next() {
                    if matches!(
                        next,
                        Token::Number { .. } | Token::Dimension { .. } | Token::Percentage { .. }
                    ) {
                        position = num_token(next);
                    }
                }
                stops.push(MaskStop::new(color, position));
            }
        }
    }
    if stops.len() < 2 {
        return None;
    }
    Some(MaskGradient::new(
        MaskGradientKind::Linear,
        angle,
        false,
        stops,
    ))
}

fn gradient_kind(name: &str) -> Option<(MaskGradientKind, bool)> {
    match name {
        "linear-gradient" => Some((MaskGradientKind::Linear, false)),
        "radial-gradient" => Some((MaskGradientKind::Radial, false)),
        "conic-gradient" => Some((MaskGradientKind::Conic, false)),
        "repeating-linear-gradient" => Some((MaskGradientKind::Linear, true)),
        "repeating-radial-gradient" => Some((MaskGradientKind::Radial, true)),
        "repeating-conic-gradient" => Some((MaskGradientKind::Conic, true)),
        _ => None,
    }
}

fn parse_mask_image(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &[
        "@fade_mask",
        r#"url("fade.png")"#,
        "linear-gradient(90deg, #fff 0%, transparent 100%)",
        "none",
    ][..];
    let token = match input.next() {
        Ok(token) => token,
        Err(_) => return fail(p, line, "expected a mask image.", want),
    };
    let image = match token {
        Token::Ident(word) if word_is(word, "none") => MaskImage::None,
        Token::AtKeyword(tok) => MaskImage::Token(Arc::from(tok.as_ref())),
        Token::UnquotedUrl(url) if !url.is_empty() => MaskImage::Url(Arc::from(url.as_ref())),
        Token::Function(name) => {
            let name = name.as_ref().to_ascii_lowercase();
            if name == "url" {
                let got = input.parse_nested_block(|args| {
                    let mut url = None;
                    loop {
                        match args.next() {
                            Ok(Token::QuotedString(s)) | Ok(Token::UnquotedUrl(s)) => {
                                url = Some(s.to_string());
                                break;
                            }
                            Ok(_) => continue,
                            Err(_) => break,
                        }
                    }
                    Ok::<_, cssparser::ParseError<()>>(url)
                });
                let Some(Some(url)) = got.ok() else {
                    return fail(p, line, "url() expects one string.", want);
                };
                if url.is_empty() {
                    return fail(p, line, "url() expects a non-empty string.", want);
                }
                MaskImage::Url(Arc::from(url.as_str()))
            } else if let Some((kind, repeating)) = gradient_kind(&name) {
                let got = input.parse_nested_block(|args| {
                    Ok::<_, cssparser::ParseError<()>>(parse_mask_gradient(args))
                });
                let Some(Some(mut gradient)) = got.ok() else {
                    return fail(
                        p,
                        line,
                        "gradient expects an angle and at least two color stops.",
                        want,
                    );
                };
                gradient.kind = kind;
                gradient.repeating = repeating;
                MaskImage::Gradient(gradient)
            } else {
                return fail(
                    p,
                    line,
                    &format!("unsupported mask image function '{name}'."),
                    want,
                );
            }
        }
        _ => return fail(p, line, "expected a mask image.", want),
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(image))
}

fn parse_mask_mode(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["alpha", "luminance", "match-source"][..];
    let Some(word) = next_word(input) else {
        return fail(p, line, "expected a mask mode.", want);
    };
    let mode = if word_is(&word, "alpha") {
        MaskMode::Alpha
    } else if word_is(&word, "luminance") {
        MaskMode::Luminance
    } else if word_is(&word, "match-source") {
        MaskMode::MatchSource
    } else {
        return fail(p, line, &format!("unknown mask mode '{word}'."), want);
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(mode))
}

fn parse_mask_composite(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["add", "subtract", "intersect", "exclude"][..];
    let Some(word) = next_word(input) else {
        return fail(p, line, "expected a mask composite operator.", want);
    };
    let composite = if word_is(&word, "add") {
        MaskComposite::Add
    } else if word_is(&word, "subtract") {
        MaskComposite::Subtract
    } else if word_is(&word, "intersect") {
        MaskComposite::Intersect
    } else if word_is(&word, "exclude") {
        MaskComposite::Exclude
    } else {
        return fail(p, line, &format!("unknown mask composite '{word}'."), want);
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(composite))
}

// ------------------------------------------------------------ G57/G59/G60

fn parse_overflow_axis(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["visible", "hidden", "scroll", "auto"][..];
    let Some(word) = next_word(input) else {
        return fail(p, line, "expected an overflow value.", want);
    };
    let value = if word_is(&word, "visible") {
        Overflow::Visible
    } else if word_is(&word, "hidden") {
        Overflow::Hidden
    } else if word_is(&word, "scroll") {
        Overflow::Scroll
    } else if word_is(&word, "auto") {
        Overflow::Auto
    } else {
        return fail(p, line, &format!("unknown overflow value '{word}'."), want);
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::overflow(value))
}

fn parse_aspect_ratio(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["16/9", "4/3", "2"][..];
    let Some(width) = next_num(input) else {
        return fail(p, line, "expected an aspect ratio.", want);
    };
    let height = match input.next() {
        Ok(Token::Delim('/')) => next_num(input).ok_or_else(|| {
            p.errors.push(unexpected(
                p,
                line,
                "expected a denominator after '/'.",
                want,
            ));
        })?,
        Err(_) => 1.0,
        Ok(_) => return fail(p, line, "aspect-ratio uses 'w/h'.", want),
    };
    if width <= 0.0 || height <= 0.0 {
        return fail(p, line, "aspect-ratio values must be positive.", want);
    }
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(AspectRatio::new(width, height)))
}

fn parse_box_sizing(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["content-box", "border-box"][..];
    let Some(word) = next_word(input) else {
        return fail(p, line, "expected a box-sizing value.", want);
    };
    let value = if word_is(&word, "content-box") {
        BoxSizing::ContentBox
    } else if word_is(&word, "border-box") {
        BoxSizing::BorderBox
    } else {
        return fail(p, line, &format!("unknown box-sizing '{word}'."), want);
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(value))
}

// --------------------------------------------------------------- G61/G62

fn parse_scroll_behavior(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["auto", "smooth"][..];
    let Some(word) = next_word(input) else {
        return fail(p, line, "expected a scroll behavior.", want);
    };
    let value = if word_is(&word, "auto") {
        ScrollBehavior::Auto
    } else if word_is(&word, "smooth") {
        ScrollBehavior::Smooth
    } else {
        return fail(p, line, &format!("unknown scroll behavior '{word}'."), want);
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(value))
}

fn parse_scroll_snap_type(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["none", "y mandatory", "x proximity"][..];
    let Some(word) = next_word(input) else {
        return fail(p, line, "expected a scroll snap axis.", want);
    };
    let axis = if word_is(&word, "none") {
        ScrollSnapAxis::None
    } else if word_is(&word, "x") {
        ScrollSnapAxis::X
    } else if word_is(&word, "y") {
        ScrollSnapAxis::Y
    } else if word_is(&word, "block") {
        ScrollSnapAxis::Block
    } else if word_is(&word, "inline") {
        ScrollSnapAxis::Inline
    } else {
        return fail(
            p,
            line,
            &format!("unknown scroll snap axis '{word}'."),
            want,
        );
    };
    let strictness = match input.next() {
        Ok(Token::Ident(word)) if word_is(word, "proximity") => {
            Some(ScrollSnapStrictness::Proximity)
        }
        Ok(Token::Ident(word)) if word_is(word, "mandatory") => {
            Some(ScrollSnapStrictness::Mandatory)
        }
        Err(_) => None,
        Ok(_) => return fail(p, line, "unknown scroll snap strictness.", want),
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(ScrollSnapType::new(axis, strictness)))
}

fn parse_scrollbar_width(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["auto", "thin", "none"][..];
    let Some(word) = next_word(input) else {
        return fail(p, line, "expected a scrollbar width.", want);
    };
    let value = if word_is(&word, "auto") {
        ScrollbarWidth::Auto
    } else if word_is(&word, "thin") {
        ScrollbarWidth::Thin
    } else if word_is(&word, "none") {
        ScrollbarWidth::None
    } else {
        return fail(p, line, &format!("unknown scrollbar width '{word}'."), want);
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(value))
}

// ---------------------------------------------------------------- G64/G66

fn parse_object_fit(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["fill", "contain", "cover", "none", "scale-down"][..];
    let Some(word) = next_word(input) else {
        return fail(p, line, "expected an object-fit value.", want);
    };
    let value = if word_is(&word, "fill") {
        ObjectFit::Fill
    } else if word_is(&word, "contain") {
        ObjectFit::Contain
    } else if word_is(&word, "cover") {
        ObjectFit::Cover
    } else if word_is(&word, "none") {
        ObjectFit::None
    } else if word_is(&word, "scale-down") {
        ObjectFit::ScaleDown
    } else {
        return fail(p, line, &format!("unknown object-fit '{word}'."), want);
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(value))
}

fn object_position_from_keyword(word: &str) -> Option<ObjectPosition> {
    let half = 0.5;
    let one = 1.0;
    let zero = 0.0;
    match word {
        "center" => Some(ObjectPosition::new(half, half)),
        "top" => Some(ObjectPosition::new(half, zero)),
        "bottom" => Some(ObjectPosition::new(half, one)),
        "left" => Some(ObjectPosition::new(zero, half)),
        "right" => Some(ObjectPosition::new(one, half)),
        "top-left" => Some(ObjectPosition::new(zero, zero)),
        "top-right" => Some(ObjectPosition::new(one, zero)),
        "bottom-left" => Some(ObjectPosition::new(zero, one)),
        "bottom-right" => Some(ObjectPosition::new(one, one)),
        _ => None,
    }
}

fn parse_object_position(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["center", "top-left", "10px 20px"][..];
    let token = match input.next() {
        Ok(token) => token,
        Err(_) => return fail(p, line, "expected object-position coordinates.", want),
    };
    let first = match token {
        Token::Ident(word) => {
            let w = word.as_ref().to_ascii_lowercase();
            match object_position_from_keyword(&w) {
                Some(pos) => {
                    no_leftover(input, p, line, want)?;
                    return Ok(PropertyValue::custom(pos));
                }
                None => return fail(p, line, &format!("unknown object-position '{w}'."), want),
            }
        }
        token => match num_token(token) {
            Some(x) => x,
            None => return fail(p, line, "expected object-position coordinates.", want),
        },
    };
    let Some(y) = next_num(input) else {
        return fail(p, line, "object-position needs x and y.", want);
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(ObjectPosition::new(first, y)))
}

fn parse_image_rendering(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["auto", "pixelated", "crisp-edges"][..];
    let Some(word) = next_word(input) else {
        return fail(p, line, "expected an image-rendering value.", want);
    };
    let value = if word_is(&word, "auto") {
        ImageRendering::Auto
    } else if word_is(&word, "pixelated") {
        ImageRendering::Pixelated
    } else if word_is(&word, "crisp-edges") {
        ImageRendering::CrispEdges
    } else {
        return fail(p, line, &format!("unknown image-rendering '{word}'."), want);
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(value))
}

fn parse_fill_rule(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let want = &["nonzero", "evenodd"][..];
    let Some(word) = next_word(input) else {
        return fail(p, line, "expected a fill-rule.", want);
    };
    let value = if word_is(&word, "nonzero") {
        FillRule::Nonzero
    } else if word_is(&word, "evenodd") {
        FillRule::Evenodd
    } else {
        return fail(p, line, &format!("unknown fill-rule '{word}'."), want);
    };
    no_leftover(input, p, line, want)?;
    Ok(PropertyValue::custom(value))
}
