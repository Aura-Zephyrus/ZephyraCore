//! Value parser for the transform domain (design spec WP2, gaps G14–G22).
//!
//! Implements the `value_ext_<domain>` contract from `value.rs`:
//!
//! ```text
//! pub(crate) fn parse_transform_ext(
//!     input: &mut cssparser::Parser,
//!     p: &mut ZstyleParser<'_>,
//!     line: u32,
//!     key: &'static PropertyKey,
//! ) -> Option<Result<PropertyValue, ()>>;
//! ```
//!
//! `None` means "this key isn't mine". All branches claim the key **before** touching
//! `input`, so function lists (`transform:`) and positional lists (`translate:`,
//! `scale:`, `transform-origin:`) see the un-advanced parser.
//!
//! # Key identity
//!
//! The transform keys are added by the integrator (see the manifest in the agent
//! report). Until then this module cannot use `std::ptr::eq` on `props::*`, because
//! the statics do not exist; it claims keys by the exact `key.name()` strings listed
//! below. `value_text::is_advanced_text_key` uses the same technique, and the names
//! are part of the integration contract. Existing keys (`translate-x`, `translate-y`,
//! `scale-x`, `scale-y`, used by hover states) are intentionally **not** claimed —
//! they keep working through the generic scalar path.
//!
//! # 🔴 renderer-dependent
//!
//! `rotate`, `skew-x`, `skew-y`, `transform-origin` and the composed `transform:`
//! list are parsed into exact data but no `Quad` transform/pivot field exists yet.
//! Syntax lands now; pixels are a separate renderer track (G16–G19).

use cssparser::{Parser, Token};
use zephyra_core::layout::Anchor;
use zephyra_core::property::{PropertyKey, PropertyValue};

use super::value_core::unexpected;
use crate::parse::ZstyleParser;

// Re-exported so the test module can use one import path for every value type.
pub(crate) use super::transform_values::{
    Angle, Rotate, Scale2D, Skew, Transform, TransformFunction, TransformLength, TransformOrigin,
    Translate2D,
};

/// Extension-contract entry point. See module docs for the key-name contract.
pub(crate) fn parse_transform_ext(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &'static PropertyKey,
) -> Option<Result<PropertyValue, ()>> {
    match key.name() {
        "Translate" => Some(parse_translate(input, p, line)),
        "Scale" => Some(parse_scale(input, p, line)),
        "Rotate" => Some(parse_rotate(input, p, line)),
        "SkewX" => Some(parse_skew(input, p, line, "skew-x", true)),
        "SkewY" => Some(parse_skew(input, p, line, "skew-y", false)),
        "TransformOrigin" => Some(parse_origin(input, p, line)),
        "Transform" => Some(parse_transform(input, p, line)),
        _ => None,
    }
}

/// Uniform diagnostic helper: one precise error, recorded once, with candidates.
fn bad(
    p: &mut ZstyleParser<'_>,
    line: u32,
    what: &str,
    expected: &[&str],
) -> Result<PropertyValue, ()> {
    p.errors
        .push(unexpected(p, line, &format!("invalid {what}."), expected));
    Err(())
}

// ---- token helpers ---------------------------------------------------------

fn length_from_token(token: &Token) -> Option<TransformLength> {
    match token {
        // A bare number is DIP in zstyle (spec §1.3.5), so `translate: 8 -4` works.
        Token::Number { value, .. } => Some(TransformLength::px(*value as f64 as f32)),
        Token::Dimension { value, unit, .. } if unit.as_ref().eq_ignore_ascii_case("px") => {
            Some(TransformLength::px(*value as f64 as f32))
        }
        // cssparser's `unit_value` is a fraction: `50%` → 0.5.
        Token::Percentage { unit_value, .. } => {
            Some(TransformLength::percent(*unit_value as f64 as f32))
        }
        _ => None,
    }
}

fn angle_from_token(token: &Token) -> Option<Angle> {
    match token {
        Token::Dimension { value, unit, .. } => {
            let unit = unit.as_ref();
            if unit.eq_ignore_ascii_case("deg") {
                Some(Angle::from_degrees(*value as f64 as f32))
            } else if unit.eq_ignore_ascii_case("rad") {
                Some(Angle::from_radians(*value as f64 as f32))
            } else if unit.eq_ignore_ascii_case("turn") {
                Some(Angle::from_turns(*value as f64 as f32))
            } else {
                None
            }
        }
        // No unit and no `grad`: angles are explicit, and a bare number would be
        // silently interpreted as either rad (core's `text-rotation`) or deg (CSS).
        _ => None,
    }
}

/// A dimensionless scale factor. Percentages are allowed (`110%` = `1.1`), but a
/// `px` dimension is not — scale has no unit.
fn scale_number_from_token(token: &Token) -> Option<f32> {
    match token {
        Token::Number { value, .. } => Some(*value as f64 as f32),
        Token::Percentage { unit_value, .. } => Some(*unit_value as f64 as f32),
        _ => None,
    }
}

/// Read the next length, skipping an optional comma separator.
fn next_length(input: &mut Parser) -> Option<TransformLength> {
    loop {
        match input.next().ok()? {
            Token::Comma => continue,
            token => return length_from_token(token),
        }
    }
}

/// Read the next angle, skipping an optional comma separator.
fn next_angle(input: &mut Parser) -> Option<Angle> {
    loop {
        match input.next().ok()? {
            Token::Comma => continue,
            token => return angle_from_token(token),
        }
    }
}

fn next_scale_number(input: &mut Parser) -> Option<f32> {
    loop {
        match input.next().ok()? {
            Token::Comma => continue,
            token => return scale_number_from_token(token),
        }
    }
}

/// Peek a second length without consuming a bad token.
///
/// `try_parse` rolls back the parser on `Err`, so an absent or invalid second value
/// leaves `input` untouched and the caller's end-of-value check reports the problem.
fn try_next_length(input: &mut Parser) -> Option<TransformLength> {
    input
        .try_parse(|args| loop {
            return match args.next() {
                Ok(Token::Comma) => continue,
                Ok(token) => length_from_token(token).ok_or(()),
                Err(_) => Err(()),
            };
        })
        .ok()
}

fn try_next_scale_number(input: &mut Parser) -> Option<f32> {
    input
        .try_parse(|args| loop {
            return match args.next() {
                Ok(Token::Comma) => continue,
                Ok(token) => scale_number_from_token(token).ok_or(()),
                Err(_) => Err(()),
            };
        })
        .ok()
}

/// Peek a second keyword (for `transform-origin: left top`).
fn try_next_word(input: &mut Parser) -> Option<String> {
    input
        .try_parse(|args| loop {
            return match args.next() {
                Ok(Token::Comma) => continue,
                Ok(Token::Ident(word)) => Ok(word.as_ref().to_ascii_lowercase()),
                _ => Err(()),
            };
        })
        .ok()
}

/// True when the current value has no more tokens (`Err` = end of input/nested block).
fn at_end(input: &mut Parser) -> bool {
    input.next().is_err()
}

// ---- 🟢 compiler-only sugar: G14, G15 --------------------------------------

/// `translate: 8px -4px` / `8px` / `50% 20%`.
fn parse_translate(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    const WANT: &[&str] = &["8px -4px", "8px", "50% 20%", "8px 50%"];
    let dx = match next_length(input) {
        Some(value) => value,
        None => return bad(p, line, "translate", WANT),
    };
    let dy = try_next_length(input).unwrap_or(TransformLength::zero());
    if !at_end(input) {
        return bad(p, line, "translate (extra tokens)", WANT);
    }
    Ok(PropertyValue::custom(Translate2D::new(dx, dy)))
}

/// `scale: 1.05` / `scale: 1.1 0.9` / `scale: 110%`.
fn parse_scale(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    const WANT: &[&str] = &["1.05", "1.1 0.9", "110%"];
    let x = match next_scale_number(input) {
        Some(value) => value,
        None => return bad(p, line, "scale", WANT),
    };
    let y = try_next_scale_number(input).unwrap_or(x);
    if !at_end(input) {
        return bad(p, line, "scale (extra tokens)", WANT);
    }
    Ok(PropertyValue::custom(Scale2D::new(x, y)))
}

// ---- 🔴 renderer-dependent: G16, G17 ---------------------------------------

/// `rotate: 30deg` (also `0.5turn`, `1rad`). Stored as radians.
fn parse_rotate(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    const WANT: &[&str] = &["30deg", "0.5turn", "1rad"];
    let angle = match next_angle(input) {
        Some(angle) => angle,
        None => return bad(p, line, "rotate", WANT),
    };
    if !at_end(input) {
        return bad(p, line, "rotate (extra tokens)", WANT);
    }
    Ok(PropertyValue::custom(Rotate::new(angle)))
}

/// `skew-x: 10deg` / `skew-y: 10deg`. Stored as radians on the named axis.
fn parse_skew(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    what: &str,
    x_axis: bool,
) -> Result<PropertyValue, ()> {
    const WANT: &[&str] = &["10deg", "0.25turn", "0.2rad"];
    let angle = match next_angle(input) {
        Some(angle) => angle,
        None => return bad(p, line, what, WANT),
    };
    if !at_end(input) {
        return bad(p, line, &format!("{what} (extra tokens)"), WANT);
    }
    let skew = if x_axis {
        Skew::x(angle)
    } else {
        Skew::y(angle)
    };
    Ok(PropertyValue::custom(skew))
}

// ---- 🔴 renderer-dependent: G18 --------------------------------------------

fn axis_keyword(word: &str, horizontal: bool) -> Option<f32> {
    match (word, horizontal) {
        ("left", true) | ("top", false) => Some(0.0),
        ("center", _) => Some(0.5),
        ("right", true) | ("bottom", false) => Some(1.0),
        _ => None,
    }
}

fn anchor_from_factors(x: f32, y: f32) -> Anchor {
    match (x, y) {
        (0.0, 0.0) => Anchor::TopLeft,
        (0.5, 0.0) => Anchor::TopCenter,
        (1.0, 0.0) => Anchor::TopRight,
        (0.0, 0.5) => Anchor::CenterLeft,
        (0.5, 0.5) => Anchor::Center,
        (1.0, 0.5) => Anchor::CenterRight,
        (0.0, 1.0) => Anchor::BottomLeft,
        (0.5, 1.0) => Anchor::BottomCenter,
        (1.0, 1.0) => Anchor::BottomRight,
        _ => Anchor::Center, // unreachable: inputs are only 0.0 / 0.5 / 1.0
    }
}

/// Map two axis words onto the shared 9-point `Anchor` vocabulary.
///
/// Both orders are accepted: `left top` (horizontal first) and `top left`
/// (vertical first). The x/y factors are unpacked explicitly so an asymmetric
/// pair such as `top right` becomes `(1.0, 0.0)`, not `(0.0, 1.0)`.
fn anchor_for_pair(first: &str, second: &str) -> Option<Anchor> {
    if let (Some(x), Some(y)) = (axis_keyword(first, true), axis_keyword(second, false)) {
        return Some(anchor_from_factors(x, y));
    }
    if let (Some(y), Some(x)) = (axis_keyword(first, false), axis_keyword(second, true)) {
        return Some(anchor_from_factors(x, y));
    }
    None
}

/// Map one or two keyword tokens onto the shared 9-point `Anchor` vocabulary.
/// A single hyphenated name (`top-left`, `bottom-right`) uses the same table as
/// the `anchor:` property; a single axis word leaves the other axis at center.
fn origin_from_words(first: &str, second: Option<&str>) -> Option<TransformOrigin> {
    match second {
        Some(second) => anchor_for_pair(first, second).map(TransformOrigin::Anchor),
        None => {
            if let Some((a, b)) = first.split_once('-') {
                if let Some(anchor) = anchor_for_pair(a, b) {
                    return Some(TransformOrigin::Anchor(anchor));
                }
            }
            if let Some(x) = axis_keyword(first, true) {
                return Some(TransformOrigin::Anchor(anchor_from_factors(x, 0.5)));
            }
            if let Some(y) = axis_keyword(first, false) {
                return Some(TransformOrigin::Anchor(anchor_from_factors(0.5, y)));
            }
            None
        }
    }
}

/// Mixed spelling: `transform-origin: left 20px`.
fn origin_keyword_with_length(word: &str, length: TransformLength) -> Option<TransformOrigin> {
    if let Some(x) = axis_keyword(word, true) {
        Some(TransformOrigin::Point {
            x: TransformLength::percent(x),
            y: length,
        })
    } else {
        axis_keyword(word, false).map(|y| TransformOrigin::Point {
            x: length,
            y: TransformLength::percent(y),
        })
    }
}

/// `transform-origin: center | left top | 50% 50% | 8px 12px | left 20px`.
fn parse_origin(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    const WANT: &[&str] = &[
        "center",
        "left top",
        "bottom-right",
        "50% 20%",
        "8px 12px",
        "left 20px",
    ];
    // Clone the token: `input` must be free for the lookahead helpers below.
    let first = input.next().map_err(|_| ())?.clone();
    if let Token::Ident(word) = &first {
        let word = word.as_ref().to_ascii_lowercase();
        let second = try_next_word(input);
        if let Some(second) = second.as_deref() {
            if let Some(origin) = origin_from_words(&word, Some(second)) {
                if !at_end(input) {
                    return bad(p, line, "transform-origin (extra tokens)", WANT);
                }
                return Ok(PropertyValue::custom(origin));
            }
            return bad(p, line, "transform-origin", WANT);
        }
        // No second word: try the mixed form (`left 20px`) before interpreting the
        // first word on its own, otherwise `left` would win and `20px` look stray.
        if let Some(length) = try_next_length(input) {
            if let Some(origin) = origin_keyword_with_length(&word, length) {
                if !at_end(input) {
                    return bad(p, line, "transform-origin (extra tokens)", WANT);
                }
                return Ok(PropertyValue::custom(origin));
            }
        }
        if let Some(origin) = origin_from_words(&word, None) {
            if !at_end(input) {
                return bad(p, line, "transform-origin (extra tokens)", WANT);
            }
            return Ok(PropertyValue::custom(origin));
        }
        return bad(p, line, "transform-origin", WANT);
    }

    let x = match length_from_token(&first) {
        Some(value) => value,
        None => return bad(p, line, "transform-origin", WANT),
    };
    // Omitted second component is 50%, matching CSS.
    let y = try_next_length(input).unwrap_or(TransformLength::center());
    if !at_end(input) {
        return bad(p, line, "transform-origin (extra tokens)", WANT);
    }
    Ok(PropertyValue::custom(TransformOrigin::Point { x, y }))
}

// ---- 🔴 renderer-dependent: G19 --------------------------------------------

/// Parse one function's arguments. `args` is already positioned inside `(…)`.
fn transform_function_by_name(name: &str, args: &mut Parser) -> Option<TransformFunction> {
    match name {
        "translate" => {
            let dx = next_length(args)?;
            let dy = try_next_length(args).unwrap_or(TransformLength::zero());
            if !at_end(args) {
                return None;
            }
            Some(TransformFunction::Translate(Translate2D::new(dx, dy)))
        }
        "translatex" | "translate-x" => {
            let dx = next_length(args)?;
            if !at_end(args) {
                return None;
            }
            Some(TransformFunction::Translate(Translate2D::x_only(dx)))
        }
        "translatey" | "translate-y" => {
            let dy = next_length(args)?;
            if !at_end(args) {
                return None;
            }
            Some(TransformFunction::Translate(Translate2D::new(
                TransformLength::zero(),
                dy,
            )))
        }
        "scale" => {
            let x = next_scale_number(args)?;
            let y = try_next_scale_number(args).unwrap_or(x);
            if !at_end(args) {
                return None;
            }
            Some(TransformFunction::Scale(Scale2D::new(x, y)))
        }
        "scalex" | "scale-x" => {
            let x = next_scale_number(args)?;
            if !at_end(args) {
                return None;
            }
            Some(TransformFunction::Scale(Scale2D::new(x, 1.0)))
        }
        "scaley" | "scale-y" => {
            let y = next_scale_number(args)?;
            if !at_end(args) {
                return None;
            }
            Some(TransformFunction::Scale(Scale2D::new(1.0, y)))
        }
        "rotate" => {
            let angle = next_angle(args)?;
            if !at_end(args) {
                return None;
            }
            Some(TransformFunction::Rotate(angle))
        }
        "skewx" | "skew-x" => {
            let angle = next_angle(args)?;
            if !at_end(args) {
                return None;
            }
            Some(TransformFunction::SkewX(angle))
        }
        "skewy" | "skew-y" => {
            let angle = next_angle(args)?;
            if !at_end(args) {
                return None;
            }
            Some(TransformFunction::SkewY(angle))
        }
        _ => None,
    }
}

/// `transform: translate(8px) rotate(30deg) scale(1.1)` — the second allowed
/// function-list context alongside `filter:` (spec §4.2 G19).
///
/// `none` clears the collected list, matching `filter:`'s lenient handling.
fn parse_transform(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    const WANT: &[&str] = &[
        "translate(8px, -4px)",
        "rotate(30deg)",
        "scale(1.1)",
        "skewX(10deg)",
        "none",
    ];
    let mut functions = Vec::new();
    loop {
        let token = input.next();
        let lower = match token {
            Ok(Token::Ident(word)) if word.eq_ignore_ascii_case("none") => {
                functions.clear();
                continue;
            }
            Ok(Token::Comma) => continue,
            Ok(Token::Function(name)) => name.as_ref().to_ascii_lowercase(),
            // End of value: the list is complete.
            Err(_) => break,
            // A stray scalar/keyword is never a silent no-op (spec rule #10).
            Ok(other) => {
                return bad(
                    p,
                    line,
                    &format!("unexpected token in transform list: {other:?}"),
                    WANT,
                )
            }
        };
        let parsed = input.parse_nested_block(|args| {
            Ok::<_, cssparser::ParseError<()>>(transform_function_by_name(&lower, args))
        });
        match parsed {
            Ok(Some(function)) => functions.push(function),
            _ => {
                return bad(
                    p,
                    line,
                    &format!("unknown or malformed transform function '{lower}(...)'"),
                    WANT,
                )
            }
        }
    }
    Ok(PropertyValue::custom(Transform::new(functions)))
}
