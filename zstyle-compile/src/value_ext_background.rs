//! Background / gradient value parser for ZSTYLE WP3 (G23–G32).
//!
//! 🔴 RENDERER-PENDING: this module lands **syntax + value data only**. There is
//! no gradient shader and no per-layer paint stack in the renderer yet, so no
//! pixels are produced. See the integration manifest for the renderer work item.
//!
//! # Contract
//!
//! Implements the `value.rs` extension contract: claim only ZSTYLE's background
//! keys by [`PropertyKey::name`], return `None` for everything else, and never
//! touch `input` before the key is claimed. Function bodies are parsed with
//! `Parser::parse_nested_block` (the same mechanism `value_filter` uses).
//!
//! # Syntax accepted
//!
//! ```text
//! background: linear-gradient(90deg, @accent_fill 0%, transparent 100%);
//! background: radial-gradient(circle at center, #fff 0%, @card 100%);
//! background: conic-gradient(from 90deg at center, @a 0turn, @b 0.5turn);
//! background: repeating-linear-gradient(45deg, #000 0, #fff 8px);
//! background: @a, linear-gradient(90deg, #fff, #000);   /* comma = layers */
//! background-image: url("hero.png"), @hero_texture, none;
//! background-color: @accent_fill;  /* kept as native Color / Resource */
//! background-position: center;  background-position: 10px 20px;
//! background-size: cover;       background-size: 64px 64px;
//! background-repeat: repeat-x;  background-clip: padding-box;
//! background-origin: content-box; background-attachment: local;
//! background-blend-mode: multiply, screen;
//! ```
//!
//! Units are explicit: `deg` / `turn` / `rad` for angles become radians;
//! `px`-style lengths become DIP; percentages become 0..1 fractions.
//! Unknown functions / keywords are hard errors — never a silent no-op.

use cssparser::{Parser, Token};
use zephyra_core::property::{PropertyKey, PropertyValue};

use super::value_core::{parse_hex_color, unexpected};
use crate::gradient::{
    AnchorPoint, Angle, BackgroundAttachment, BackgroundBlendModes, BackgroundBox, BackgroundFit,
    BackgroundImage, BackgroundLayer, BackgroundLayers, BackgroundPosition, BackgroundRepeat,
    BackgroundSize, ColorStop, Gradient, GradientColor, GradientPosition, PositionComponent,
    RadialShape, RadialSize, RepeatMode, SizeComponent, StopPosition, BLEND_KEYWORDS,
};
use crate::parse::ZstyleParser;

/// Extension entry point. `None` = this key is not mine.
pub(crate) fn parse_background_ext(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &'static PropertyKey,
) -> Option<Result<PropertyValue, ()>> {
    match key.name() {
        "Background" => Some(parse_background_shorthand(input, p, line)),
        "Background.Color" => Some(parse_background_color(input, p, line)),
        "Background.Image" => Some(parse_background_layers(input, p, line, true)),
        "Background.Position" => Some(parse_background_position_longhand(input, p, line)),
        "Background.Size" => Some(parse_background_size_longhand(input, p, line)),
        "Background.Repeat" => Some(parse_background_repeat_longhand(input, p, line)),
        "Background.Clip" => Some(parse_box_longhand(input, p, line, false)),
        "Background.Origin" => Some(parse_box_longhand(input, p, line, true)),
        "Background.Attachment" => Some(parse_attachment_longhand(input, p, line)),
        "Background.BlendMode" => Some(parse_blend_longhand(input, p, line)),
        _ => None,
    }
}

/// Record one diagnostic and return `Err(())`. Generic so it works both for
/// whole property values and for intermediate layer / helper results.
fn bad<T>(p: &mut ZstyleParser<'_>, line: u32, msg: &str, want: &[&str]) -> Result<T, ()> {
    p.errors.push(unexpected(p, line, msg, want));
    Err(())
}

const GRADIENT_WANT: &[&str] = &[
    "linear-gradient(90deg, @accent_fill 0%, transparent 100%)",
    "radial-gradient(circle at center, #fff 0%, @card 100%)",
    "conic-gradient(from 90deg at center, @a 0turn, @b 0.5turn)",
    "repeating-linear-gradient(45deg, #000 0, #fff 8px)",
];

// ---------------------------------------------------------------------------
//  Low-level token helpers (all try_parse-based: no token is lost on mismatch)
// ---------------------------------------------------------------------------

fn color_from_token(token: &Token<'_>) -> Option<GradientColor> {
    match token {
        Token::Hash(h) | Token::IDHash(h) => parse_hex_color(h).map(GradientColor::literal),
        Token::AtKeyword(name) => Some(GradientColor::token(name.to_string())),
        Token::Ident(w) if w.eq_ignore_ascii_case("transparent") => {
            Some(GradientColor::transparent())
        }
        _ => None,
    }
}

fn angle_from_token(token: &Token<'_>) -> Option<Angle> {
    match token {
        Token::Dimension { value, unit, .. } => {
            let unit = unit.as_ref();
            if unit.eq_ignore_ascii_case("deg") {
                Some(Angle::from_degrees(*value))
            } else if unit.eq_ignore_ascii_case("turn") {
                Some(Angle::from_turns(*value))
            } else if unit.eq_ignore_ascii_case("rad") {
                Some(Angle::from_radians(*value))
            } else if unit.eq_ignore_ascii_case("grad") {
                // 100 grad = 90 degrees.
                Some(Angle::from_degrees(*value * 0.9))
            } else {
                None
            }
        }
        // A bare number is never silently interpreted as an angle.
        _ => None,
    }
}

fn next_angle(input: &mut Parser) -> Option<Angle> {
    input
        .try_parse(|p| {
            let token = p.next().map_err(|_| ())?;
            angle_from_token(token).ok_or(())
        })
        .ok()
}

fn next_word(input: &mut Parser) -> Option<String> {
    input
        .try_parse(|p| match p.next().map_err(|_| ())? {
            Token::Ident(w) => Ok(w.as_ref().to_ascii_lowercase()),
            _ => Err(()),
        })
        .ok()
}

fn next_length(input: &mut Parser) -> Option<f32> {
    input
        .try_parse(|p| match p.next().map_err(|_| ())? {
            Token::Number { value, .. } | Token::Dimension { value, .. } => Ok(*value),
            _ => Err(()),
        })
        .ok()
}

fn next_component(input: &mut Parser) -> Option<PositionComponent> {
    input
        .try_parse(|p| match p.next().map_err(|_| ())? {
            Token::Percentage { unit_value, .. } => Ok(PositionComponent::Percentage(*unit_value)),
            Token::Number { value, .. } | Token::Dimension { value, .. } => {
                Ok(PositionComponent::Length(*value))
            }
            _ => Err(()),
        })
        .ok()
}

fn next_size_component(input: &mut Parser) -> Option<SizeComponent> {
    input
        .try_parse(|p| match p.next().map_err(|_| ())? {
            Token::Ident(w) if w.eq_ignore_ascii_case("auto") => Ok(SizeComponent::Auto),
            Token::Percentage { unit_value, .. } => Ok(SizeComponent::Percentage(*unit_value)),
            Token::Number { value, .. } | Token::Dimension { value, .. } => {
                Ok(SizeComponent::Length(*value))
            }
            _ => Err(()),
        })
        .ok()
}

fn is_position_word(word: &str) -> bool {
    AnchorPoint::from_keywords(word, None).is_some()
}

/// `at <position>` — anchor keywords or one/two offsets.
fn parse_gradient_position(input: &mut Parser) -> Option<GradientPosition> {
    // Try the anchor form first; on failure `try_parse` restores the position
    // so the offset form can read the same tokens.
    if let Ok(anchor) = input.try_parse(|p| -> Result<GradientPosition, ()> {
        let first = match p.next().map_err(|_| ())? {
            Token::Ident(w) => w.as_ref().to_ascii_lowercase(),
            _ => return Err(()),
        };
        let second: Option<String> = p
            .try_parse(|q| match q.next().map_err(|_| ())? {
                Token::Ident(w) if is_position_word(w.as_ref()) => {
                    Ok(w.as_ref().to_ascii_lowercase())
                }
                _ => Err(()),
            })
            .ok();
        AnchorPoint::from_keywords(&first, second.as_deref())
            .map(GradientPosition::Anchor)
            .ok_or(())
    }) {
        return Some(anchor);
    }
    let x = next_component(input)?;
    let y = next_component(input).unwrap_or(PositionComponent::CENTER);
    Some(GradientPosition::Offset { x, y })
}

/// `background-position` value (shares the component vocabulary).
fn parse_background_position_value(input: &mut Parser) -> Option<BackgroundPosition> {
    // `parse_gradient_position` consumes the tokens it reads, so both of its
    // outcomes must be handled here — dropping an `Offset` would make the
    // following `next_component` see end-of-input.
    match parse_gradient_position(input)? {
        GradientPosition::Anchor(anchor) => Some(BackgroundPosition::from_anchor(anchor)),
        GradientPosition::Offset { x, y } => Some(BackgroundPosition::new(x, y)),
    }
}

// ---------------------------------------------------------------------------
//  Gradient preambles and stops
// ---------------------------------------------------------------------------

fn is_direction_word(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "to" | "top" | "bottom" | "left" | "right"
    )
}

fn angle_from_direction(words: &[String]) -> Option<Angle> {
    let mut words: Vec<&str> = words.iter().map(String::as_str).collect();
    if words.first() == Some(&"to") {
        words.remove(0);
    }
    let deg = match words.as_slice() {
        ["top"] => 0.0,
        ["right"] => 90.0,
        ["bottom"] => 180.0,
        ["left"] => 270.0,
        [a, b] => {
            let pair = |x: &str, y: &str| (*a == x && *b == y) || (*a == y && *b == x);
            if pair("top", "right") {
                45.0
            } else if pair("bottom", "right") {
                135.0
            } else if pair("bottom", "left") {
                225.0
            } else if pair("top", "left") {
                315.0
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(Angle::from_degrees(deg))
}

/// Optional leading `<angle>` or `to <side>` / legacy `<side>` direction.
fn parse_linear_preamble(input: &mut Parser) -> Option<Angle> {
    input
        .try_parse(|p| -> Result<Angle, ()> {
            let first = match p.next().map_err(|_| ())? {
                Token::Ident(w) => w.as_ref().to_ascii_lowercase(),
                other => return angle_from_token(other).ok_or(()),
            };
            let mut words = vec![first];
            while words.len() < 3 {
                let next: Option<String> = p
                    .try_parse(|q| match q.next().map_err(|_| ())? {
                        Token::Ident(w) if is_direction_word(w.as_ref()) => {
                            Ok(w.as_ref().to_ascii_lowercase())
                        }
                        _ => Err(()),
                    })
                    .ok();
                match next {
                    Some(w) => words.push(w),
                    None => break,
                }
            }
            angle_from_direction(&words).ok_or(())
        })
        .ok()
}

fn parse_radial_preamble(
    input: &mut Parser,
) -> Option<(RadialShape, RadialSize, GradientPosition)> {
    let mut shape = RadialShape::Ellipse; // CSS initial value
    let mut size = RadialSize::default();
    let mut position = GradientPosition::default();

    let shape_word: Option<String> = input
        .try_parse(|p| match p.next().map_err(|_| ())? {
            Token::Ident(w)
                if w.eq_ignore_ascii_case("circle") || w.eq_ignore_ascii_case("ellipse") =>
            {
                Ok(w.as_ref().to_ascii_lowercase())
            }
            _ => Err(()),
        })
        .ok();
    if let Some(word) = shape_word {
        shape = if word == "circle" {
            RadialShape::Circle
        } else {
            RadialShape::Ellipse
        };
    }

    let size_word: Option<String> = input
        .try_parse(|p| match p.next().map_err(|_| ())? {
            Token::Ident(w)
                if matches!(
                    w.as_ref().to_ascii_lowercase().as_str(),
                    "closest-side" | "closest-corner" | "farthest-side" | "farthest-corner"
                ) =>
            {
                Ok(w.as_ref().to_ascii_lowercase())
            }
            _ => Err(()),
        })
        .ok();
    if let Some(word) = size_word {
        size = match word.as_str() {
            "closest-side" => RadialSize::ClosestSide,
            "closest-corner" => RadialSize::ClosestCorner,
            "farthest-side" => RadialSize::FarthestSide,
            _ => RadialSize::FarthestCorner,
        };
    } else if let Ok(radii) = input.try_parse(|p| -> Result<(f32, Option<f32>), ()> {
        let x = next_length(p).ok_or(())?;
        let y = p.try_parse(|q| next_length(q).ok_or(())).ok();
        Ok((x, y))
    }) {
        size = RadialSize::Explicit {
            x: radii.0,
            y: radii.1,
        };
    }

    let has_at = input
        .try_parse(|p| match p.next().map_err(|_| ())? {
            Token::Ident(w) if w.eq_ignore_ascii_case("at") => Ok(()),
            _ => Err(()),
        })
        .is_ok();
    if has_at {
        position = parse_gradient_position(input)?;
    }
    Some((shape, size, position))
}

fn parse_conic_preamble(input: &mut Parser) -> Option<(Angle, GradientPosition)> {
    let mut start = Angle::ZERO;
    let mut position = GradientPosition::default();
    let has_from = input
        .try_parse(|p| match p.next().map_err(|_| ())? {
            Token::Ident(w) if w.eq_ignore_ascii_case("from") => Ok(()),
            _ => Err(()),
        })
        .is_ok();
    if has_from {
        start = next_angle(input)?;
    }
    let has_at = input
        .try_parse(|p| match p.next().map_err(|_| ())? {
            Token::Ident(w) if w.eq_ignore_ascii_case("at") => Ok(()),
            _ => Err(()),
        })
        .is_ok();
    if has_at {
        position = parse_gradient_position(input)?;
    }
    Some((start, position))
}

fn attach_position(stops: &mut [ColorStop], pos: StopPosition) -> bool {
    let Some(last) = stops.last_mut() else {
        return false;
    };
    if last.position.is_none() {
        last.position = Some(pos);
    } else if last.end_position.is_none() {
        last.end_position = Some(pos);
    } else {
        return false;
    }
    true
}

/// Comma-separated color stops. Returns `None` for malformed lists (no color,
/// a position before the first color, an unknown token, or too many positions).
fn parse_stops(input: &mut Parser) -> Option<Vec<ColorStop>> {
    let mut stops: Vec<ColorStop> = Vec::new();
    loop {
        let token = match input.next() {
            Ok(t) => t,
            Err(_) => break, // end of the nested block or of the declaration
        };
        match token {
            Token::Comma => continue,
            Token::Hash(h) | Token::IDHash(h) => {
                stops.push(ColorStop::new(GradientColor::literal(parse_hex_color(h)?)));
            }
            Token::AtKeyword(name) => {
                stops.push(ColorStop::new(GradientColor::token(name.to_string())));
            }
            Token::Ident(w) if w.eq_ignore_ascii_case("transparent") => {
                stops.push(ColorStop::new(GradientColor::transparent()));
            }
            Token::Percentage { unit_value, .. } => {
                if !attach_position(&mut stops, StopPosition::Percentage(*unit_value)) {
                    return None;
                }
            }
            Token::Number { value, .. } => {
                if !attach_position(&mut stops, StopPosition::Length(*value)) {
                    return None;
                }
            }
            Token::Dimension { value, unit, .. } => {
                // Linear/radial stops use lengths (`px`); conic stops use
                // angles (`0turn`, `90deg`) per the G25 spec example. Every
                // unit is consumed explicitly — nothing is silently swapped.
                let u = unit.as_ref();
                let position = if u.eq_ignore_ascii_case("px") {
                    StopPosition::Length(*value)
                } else if u.eq_ignore_ascii_case("deg") {
                    StopPosition::Angle(Angle::from_degrees(*value))
                } else if u.eq_ignore_ascii_case("turn") {
                    StopPosition::Angle(Angle::from_turns(*value))
                } else if u.eq_ignore_ascii_case("rad") {
                    StopPosition::Angle(Angle::from_radians(*value))
                } else if u.eq_ignore_ascii_case("grad") {
                    StopPosition::Angle(Angle::from_degrees(*value * 0.9))
                } else {
                    return None;
                };
                if !attach_position(&mut stops, position) {
                    return None;
                }
            }
            _ => return None,
        }
    }
    if stops.is_empty() {
        None
    } else {
        Some(stops)
    }
}

/// Parse a gradient function body (`args` is already inside the parentheses).
fn parse_gradient_function(name: &str, args: &mut Parser) -> Option<Gradient> {
    let (repeating, base) = match name.strip_prefix("repeating-") {
        Some(rest) => (true, rest),
        None => (false, name),
    };
    let gradient = match base {
        "linear-gradient" => {
            let angle = parse_linear_preamble(args).unwrap_or(Angle::ZERO);
            Gradient::linear(angle, parse_stops(args)?)
        }
        "radial-gradient" => {
            let (shape, size, position) = parse_radial_preamble(args)?;
            Gradient::radial(shape, size, position, parse_stops(args)?)
        }
        "conic-gradient" => {
            let (start_angle, position) = parse_conic_preamble(args)?;
            Gradient::conic(start_angle, position, parse_stops(args)?)
        }
        _ => return None,
    };
    Some(if repeating {
        gradient.repeating()
    } else {
        gradient
    })
}

// ---------------------------------------------------------------------------
//  Layer stack (`background` / `background-image`)
// ---------------------------------------------------------------------------

/// A **non-consuming** look at the next layer token.
///
/// ⚠ `try_parse` only restores the parser when the closure returns `Err`; on
/// `Ok` it commits. That is why the closure below always returns `Err` and
/// hands the classification back through `found`. Without this, a peeked
/// `Function` token would clear `at_start_of` and the following
/// `parse_nested_block` would panic.
enum LayerItem {
    End,
    Comma,
    Slash,
    Function(String),
    Url(String),
    Color(GradientColor),
    BadColor(String),
    Keyword(String),
    Position(PositionComponent),
    Other,
}

fn peek_layer_item(input: &mut Parser) -> LayerItem {
    let mut found = LayerItem::End;
    let _: Result<(), ()> = input.try_parse(|p| {
        let token = p.next().map_err(|_| ())?;
        found = match token {
            Token::Comma => LayerItem::Comma,
            Token::Delim('/') => LayerItem::Slash,
            Token::Function(name) => LayerItem::Function(name.as_ref().to_ascii_lowercase()),
            Token::UnquotedUrl(url) => LayerItem::Url(url.to_string()),
            Token::Hash(h) | Token::IDHash(h) => match parse_hex_color(h) {
                Some(c) => LayerItem::Color(GradientColor::literal(c)),
                None => LayerItem::BadColor(h.to_string()),
            },
            Token::AtKeyword(name) => LayerItem::Color(GradientColor::token(name.to_string())),
            Token::Ident(w) if w.eq_ignore_ascii_case("transparent") => {
                LayerItem::Color(GradientColor::transparent())
            }
            Token::Ident(w) => LayerItem::Keyword(w.as_ref().to_ascii_lowercase()),
            Token::Percentage { unit_value, .. } => {
                LayerItem::Position(PositionComponent::Percentage(*unit_value))
            }
            Token::Number { value, .. } | Token::Dimension { value, .. } => {
                LayerItem::Position(PositionComponent::Length(*value))
            }
            _ => LayerItem::Other,
        };
        Err(()) // always restore: the caller consumes the token explicitly
    });
    found
}

fn is_repeat_word(word: &str) -> Option<RepeatMode> {
    match word.to_ascii_lowercase().as_str() {
        "repeat" => Some(RepeatMode::Repeat),
        "space" => Some(RepeatMode::Space),
        "round" => Some(RepeatMode::Round),
        "no-repeat" => Some(RepeatMode::NoRepeat),
        _ => None,
    }
}

fn is_box_word(word: &str) -> Option<BackgroundBox> {
    match word.to_ascii_lowercase().as_str() {
        "border-box" => Some(BackgroundBox::Border),
        "padding-box" => Some(BackgroundBox::Padding),
        "content-box" => Some(BackgroundBox::Content),
        _ => None,
    }
}

fn is_attachment_word(word: &str) -> Option<BackgroundAttachment> {
    match word.to_ascii_lowercase().as_str() {
        "scroll" => Some(BackgroundAttachment::Scroll),
        "fixed" => Some(BackgroundAttachment::Fixed),
        "local" => Some(BackgroundAttachment::Local),
        _ => None,
    }
}

fn set_image(layer: &mut BackgroundLayer, image: BackgroundImage) -> bool {
    if layer.image.is_some() {
        return false;
    }
    layer.image = Some(image);
    true
}

/// Parse one comma-separated layer, stopping at `,` or end of input.
fn parse_one_layer(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    image_only: bool,
) -> Result<BackgroundLayer, ()> {
    let mut layer = BackgroundLayer::default();
    let mut saw_slash = false;
    loop {
        match peek_layer_item(input) {
            LayerItem::End | LayerItem::Comma => break,
            LayerItem::Slash => {
                let _ = input.next();
                saw_slash = true;
            }
            LayerItem::Function(name) => {
                let _ = input.next(); // consume the Function token
                if name == "url" {
                    let url: Option<String> = input
                        .parse_nested_block(|args| {
                            Ok::<_, cssparser::ParseError<()>>(match args.next() {
                                Ok(Token::QuotedString(s)) => Some(s.to_string()),
                                Ok(Token::UnquotedUrl(s)) => Some(s.to_string()),
                                _ => None,
                            })
                        })
                        .ok()
                        .flatten();
                    let Some(url) = url else {
                        return bad(p, line, "expected url(\"...\") here.", GRADIENT_WANT);
                    };
                    if !set_image(&mut layer, BackgroundImage::Url(url.into())) {
                        return bad(p, line, "duplicate background image.", GRADIENT_WANT);
                    }
                    continue;
                }
                let parsed = input
                    .parse_nested_block(|args| {
                        Ok::<_, cssparser::ParseError<()>>(parse_gradient_function(&name, args))
                    })
                    .ok()
                    .flatten();
                let Some(gradient) = parsed else {
                    return bad(
                        p,
                        line,
                        &format!("unknown or malformed background function '{name}(...)'."),
                        GRADIENT_WANT,
                    );
                };
                if !set_image(&mut layer, BackgroundImage::Gradient(gradient)) {
                    return bad(p, line, "duplicate background image.", GRADIENT_WANT);
                }
            }
            LayerItem::Url(url) => {
                let _ = input.next();
                if !set_image(&mut layer, BackgroundImage::Url(url.into())) {
                    return bad(p, line, "duplicate background image.", GRADIENT_WANT);
                }
            }
            LayerItem::BadColor(hex) => {
                let _ = input.next();
                return bad(
                    p,
                    line,
                    &format!("'#{hex}' is not a valid color."),
                    &["#rgb", "#rrggbb", "#rrggbbaa"],
                );
            }
            LayerItem::Color(color) => {
                let _ = input.next();
                if image_only {
                    // In `background-image`, `@token` is a texture handle (G26).
                    let image =
                        match color {
                            GradientColor::Token(name) => BackgroundImage::TextureToken(name),
                            _ => return bad(
                                p,
                                line,
                                "background-image accepts gradients, url(...) or @texture tokens.",
                                &[
                                    "linear-gradient(...)",
                                    "url(\"hero.png\")",
                                    "@hero_texture",
                                    "none",
                                ],
                            ),
                        };
                    if !set_image(&mut layer, image) {
                        return bad(p, line, "duplicate background image.", GRADIENT_WANT);
                    }
                } else if layer.color.replace(color).is_some() {
                    return bad(
                        p,
                        line,
                        "duplicate background color in this layer.",
                        &["@accent_fill", "#rrggbbaa", "transparent"],
                    );
                }
            }
            LayerItem::Keyword(word) => {
                let _ = input.next();
                match word.as_str() {
                    "none" => {
                        let _ = set_image(&mut layer, BackgroundImage::None);
                    }
                    "cover" | "contain" => {
                        let fit = if word == "cover" {
                            BackgroundFit::Cover
                        } else {
                            BackgroundFit::Contain
                        };
                        let mut size = layer.size.unwrap_or_default();
                        size.fit = Some(fit);
                        layer.size = Some(size);
                    }
                    "auto" => {
                        let mut size = layer.size.unwrap_or_default();
                        size.width = SizeComponent::Auto;
                        size.height = SizeComponent::Auto;
                        layer.size = Some(size);
                    }
                    word if is_repeat_word(word).is_some() => {
                        let first = is_repeat_word(word).unwrap();
                        let second = next_word(input).and_then(|w| is_repeat_word(&w));
                        layer.repeat = Some(match second {
                            Some(y) => BackgroundRepeat::new(first, y),
                            None => BackgroundRepeat::new(first, first),
                        });
                    }
                    word if is_attachment_word(word).is_some() => {
                        layer.attachment = is_attachment_word(word);
                    }
                    word if is_box_word(word).is_some() => {
                        let box_value = is_box_word(word).unwrap();
                        // CSS order: first box = origin, second = clip.
                        if layer.origin.is_none() {
                            layer.origin = Some(box_value);
                        } else if layer.clip.is_none() {
                            layer.clip = Some(box_value);
                        } else {
                            return bad(
                                p,
                                line,
                                "too many background box keywords.",
                                &["padding-box", "content-box"],
                            );
                        }
                    }
                    word if BLEND_KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(word)) => {
                        layer.blend_mode.push(word.into());
                    }
                    word if is_position_word(word) => {
                        if layer.position.is_some() {
                            return bad(
                                p,
                                line,
                                "duplicate background position.",
                                &["center", "10px 20px"],
                            );
                        }
                        let second: Option<String> = input
                            .try_parse(|q| match q.next().map_err(|_| ())? {
                                Token::Ident(w) if is_position_word(w.as_ref()) => {
                                    Ok(w.as_ref().to_ascii_lowercase())
                                }
                                _ => Err(()),
                            })
                            .ok();
                        match AnchorPoint::from_keywords(word, second.as_deref()) {
                            Some(anchor) => {
                                layer.position = Some(BackgroundPosition::from_anchor(anchor))
                            }
                            None => {
                                return bad(
                                    p,
                                    line,
                                    "invalid background position keywords.",
                                    &["center", "top left"],
                                )
                            }
                        }
                    }
                    _ => {
                        // Same wording as the generic value parser, so
                        // `background: red;` still reports the documented
                        // "named colors are deliberately unsupported" reason.
                        return bad(
                            p,
                            line,
                            &format!("unknown value '{word}'."),
                            &["transparent", "#rrggbb", "@theme-token"],
                        );
                    }
                }
            }
            LayerItem::Position(first) => {
                let _ = input.next();
                let mut comps = vec![first];
                while comps.len() < 2 {
                    match next_component(input) {
                        Some(c) => comps.push(c),
                        None => break,
                    }
                }
                if saw_slash {
                    if layer.size.is_some() {
                        return bad(
                            p,
                            line,
                            "duplicate background size.",
                            &["cover", "64px 64px"],
                        );
                    }
                    let to_size = |c: PositionComponent| match c {
                        PositionComponent::Length(v) => SizeComponent::Length(v),
                        PositionComponent::Percentage(v) => SizeComponent::Percentage(v),
                    };
                    layer.size = Some(BackgroundSize::new(
                        to_size(comps[0]),
                        comps
                            .get(1)
                            .copied()
                            .map(to_size)
                            .unwrap_or(SizeComponent::Auto),
                    ));
                    saw_slash = false;
                } else {
                    if layer.position.is_some() {
                        return bad(
                            p,
                            line,
                            "duplicate background position.",
                            &["center", "10px 20px"],
                        );
                    }
                    layer.position = Some(BackgroundPosition::new(
                        comps[0],
                        comps.get(1).copied().unwrap_or(PositionComponent::CENTER),
                    ));
                }
            }
            LayerItem::Other => {
                return bad(
                    p,
                    line,
                    "unexpected token in background layer.",
                    &["linear-gradient(...)", "@token", "#rrggbbaa", "center"],
                )
            }
        }
    }
    Ok(layer)
}

/// `background` / `background-image`: comma-separated layer stack.
fn parse_background_layers(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    image_only: bool,
) -> Result<PropertyValue, ()> {
    let mut layers = Vec::new();
    loop {
        layers.push(parse_one_layer(input, p, line, image_only)?);
        match input.next() {
            Ok(Token::Comma) => continue,
            Ok(_) => {
                return bad(
                    p,
                    line,
                    "unexpected token after a background layer.",
                    &[",", ";"],
                )
            }
            Err(_) => break,
        }
    }
    if layers.iter().all(|l| l == &BackgroundLayer::default()) {
        return bad(
            p,
            line,
            "expected at least one background layer.",
            GRADIENT_WANT,
        );
    }
    Ok(PropertyValue::custom(BackgroundLayers::new(layers)))
}

fn layer_is_plain_color(layer: &BackgroundLayer) -> bool {
    layer.color.is_some()
        && layer.image.is_none()
        && layer.position.is_none()
        && layer.size.is_none()
        && layer.repeat.is_none()
        && layer.clip.is_none()
        && layer.origin.is_none()
        && layer.attachment.is_none()
        && layer.blend_mode.is_empty()
}

fn parse_background_shorthand(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    // Preserve the existing single-color / token spelling used by every
    // stylesheet in the repo: `background: @accent_fill;` and
    // `background: transparent;` still produce native Color / Resource values.
    // Gradients and comma-separated stacks become typed layer data.
    //
    // Parse one layer first, then look at the separator. This avoids any
    // lookahead/clone of `Parser` and keeps function-internal commas out of
    // the layer split (they are consumed inside `parse_nested_block`).
    let mut layers = vec![parse_one_layer(input, p, line, false)?];
    let mut has_comma = false;
    loop {
        match input.next() {
            Ok(Token::Comma) => {
                has_comma = true;
                layers.push(parse_one_layer(input, p, line, false)?);
            }
            Ok(_) => {
                return bad(
                    p,
                    line,
                    "unexpected token after a background layer.",
                    &[",", ";"],
                )
            }
            Err(_) => break,
        }
    }
    if !has_comma && layers.len() == 1 && layer_is_plain_color(&layers[0]) {
        let color = layers[0].color.as_ref().unwrap();
        return Ok(match color {
            GradientColor::Literal(c) => PropertyValue::color(*c),
            GradientColor::Token(name) => PropertyValue::Resource(name.clone()),
        });
    }
    Ok(PropertyValue::custom(BackgroundLayers::new(layers)))
}

fn parse_background_color(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let token = match input.next() {
        Ok(token) => token,
        Err(_) => {
            return bad(
                p,
                line,
                "expected a background color here.",
                &["#rrggbbaa", "transparent", "@token"],
            )
        }
    };
    let color = match color_from_token(token) {
        Some(color) => color,
        None => {
            return bad(
                p,
                line,
                "expected a background color here.",
                &["#rrggbbaa", "transparent", "@token"],
            )
        }
    };
    Ok(match color {
        GradientColor::Literal(c) => PropertyValue::color(c),
        GradientColor::Token(name) => PropertyValue::Resource(name),
    })
}

// ---------------------------------------------------------------------------
//  Longhands
// ---------------------------------------------------------------------------

fn parse_background_position_longhand(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    match parse_background_position_value(input) {
        Some(pos) => Ok(PropertyValue::custom(pos)),
        None => bad(
            p,
            line,
            "expected a background position here.",
            &["center", "top-left", "10px 20px", "50% 50%"],
        ),
    }
}

fn parse_background_size_longhand(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let first = next_word(input);
    let size = match first.as_deref() {
        Some("cover") => BackgroundSize::COVER,
        Some("contain") => BackgroundSize::CONTAIN,
        Some("auto") => BackgroundSize::AUTO,
        _ => {
            // Re-read as a size pair; `next_word` restored the position when
            // the first token was not an identifier.
            let width = next_size_component(input);
            let height = next_size_component(input).unwrap_or(SizeComponent::Auto);
            match width {
                Some(width) => BackgroundSize::new(width, height),
                None => {
                    return bad(
                        p,
                        line,
                        "expected a background size here.",
                        &["cover", "contain", "64px 64px", "50%"],
                    )
                }
            }
        }
    };
    Ok(PropertyValue::custom(size))
}

fn parse_background_repeat_longhand(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let Some(word) = next_word(input) else {
        return bad(
            p,
            line,
            "expected a background repeat mode here.",
            &[
                "repeat",
                "repeat-x",
                "repeat-y",
                "no-repeat",
                "space",
                "round",
            ],
        );
    };
    let repeat = match word.as_str() {
        "repeat" => BackgroundRepeat::REPEAT,
        "no-repeat" => BackgroundRepeat::new(RepeatMode::NoRepeat, RepeatMode::NoRepeat),
        "space" => BackgroundRepeat::new(RepeatMode::Space, RepeatMode::Space),
        "round" => BackgroundRepeat::new(RepeatMode::Round, RepeatMode::Round),
        "repeat-x" => BackgroundRepeat::new(RepeatMode::Repeat, RepeatMode::NoRepeat),
        "repeat-y" => BackgroundRepeat::new(RepeatMode::NoRepeat, RepeatMode::Repeat),
        _ => {
            return bad(
                p,
                line,
                &format!("unknown background repeat mode '{word}'."),
                &[
                    "repeat",
                    "repeat-x",
                    "repeat-y",
                    "no-repeat",
                    "space",
                    "round",
                ],
            )
        }
    };
    // A second keyword overrides the y axis (`repeat no-repeat`).
    if let Some(second) = next_word(input) {
        match is_repeat_word(&second) {
            Some(y) => {
                let mut repeat = repeat;
                repeat.y = y;
                return Ok(PropertyValue::custom(repeat));
            }
            None => {
                return bad(
                    p,
                    line,
                    &format!("unknown background repeat mode '{second}'."),
                    &["repeat", "space", "round", "no-repeat"],
                )
            }
        }
    }
    Ok(PropertyValue::custom(repeat))
}

fn parse_box_longhand(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    origin: bool,
) -> Result<PropertyValue, ()> {
    let word = next_word(input);
    let value = match word.as_deref().and_then(is_box_word) {
        Some(value) => value,
        None => {
            return bad(
                p,
                line,
                "expected a background box here.",
                &["border-box", "padding-box", "content-box"],
            )
        }
    };
    let _ = origin; // key identity already distinguishes origin from clip
    Ok(PropertyValue::custom(value))
}

fn parse_attachment_longhand(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let word = next_word(input);
    let value = match word.as_deref().and_then(is_attachment_word) {
        Some(value) => value,
        None => {
            return bad(
                p,
                line,
                "expected a background attachment here.",
                &["scroll", "fixed", "local"],
            )
        }
    };
    Ok(PropertyValue::custom(value))
}

fn parse_blend_longhand(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let mut names: Vec<std::sync::Arc<str>> = Vec::new();
    loop {
        match input.next() {
            Ok(Token::Comma) => continue,
            Ok(Token::Ident(w)) => {
                let name = w.as_ref().to_ascii_lowercase();
                if !BLEND_KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(&name)) {
                    return bad(
                        p,
                        line,
                        &format!("unknown blend mode '{name}'."),
                        BLEND_KEYWORDS,
                    );
                }
                names.push(name.into());
            }
            Ok(_) => {
                return bad(
                    p,
                    line,
                    "expected a blend-mode keyword here.",
                    &["multiply", "screen", "overlay"],
                )
            }
            Err(_) => break,
        }
    }
    if names.is_empty() {
        return bad(
            p,
            line,
            "expected at least one blend-mode keyword.",
            &["multiply", "screen", "overlay"],
        );
    }
    Ok(PropertyValue::custom(BackgroundBlendModes(names)))
}
