//! Tests for ZSTYLE WP3 background / gradient parsing (G23–G32).
//!
//! All tests drive the exact extension entry point the dispatcher calls, with
//! provisional `PropertyKey` statics for the keys the integrator will add to
//! `zephyra-core/src/props.rs`. Testing the parser directly (rather than going
//! through `crate::parse`) keeps these tests runnable before the map rows land.
//!
//! 🔴 These tests verify **syntax and value data only**; no test claims that
//! gradient pixels are rendered.

use cssparser::{Parser, ParserInput};
use zephyra_core::core::Color;
use zephyra_core::property::{PropertyKey, PropertyValue};
use zephyra_core::props;

use super::value_ext_background::parse_background_ext;
use crate::gradient::{
    Angle, BackgroundAttachment, BackgroundBlendModes, BackgroundBox, BackgroundFit,
    BackgroundImage, BackgroundLayers, BackgroundPosition, BackgroundRepeat, BackgroundSize,
    Gradient, GradientColor, GradientKind, GradientPosition, PositionComponent, RadialShape,
    RadialSize, RepeatMode, SizeComponent, StopPosition,
};

// Provisional keys: the integrator adds the real ones to `props.rs` with these
// exact names (see manifest). `PropertyKey::new` is const, so statics are fine.
static BACKGROUND_IMAGE: PropertyKey =
    PropertyKey::new("Background.Image", PropertyValue::static_str(""));
static BACKGROUND_COLOR: PropertyKey =
    PropertyKey::new("Background.Color", PropertyValue::static_str(""));
static BACKGROUND_POSITION: PropertyKey =
    PropertyKey::new("Background.Position", PropertyValue::static_str(""));
static BACKGROUND_SIZE: PropertyKey =
    PropertyKey::new("Background.Size", PropertyValue::static_str(""));
static BACKGROUND_REPEAT: PropertyKey =
    PropertyKey::new("Background.Repeat", PropertyValue::static_str(""));
static BACKGROUND_CLIP: PropertyKey =
    PropertyKey::new("Background.Clip", PropertyValue::static_str(""));
static BACKGROUND_ORIGIN: PropertyKey =
    PropertyKey::new("Background.Origin", PropertyValue::static_str(""));
static BACKGROUND_ATTACHMENT: PropertyKey =
    PropertyKey::new("Background.Attachment", PropertyValue::static_str(""));
static BACKGROUND_BLEND_MODE: PropertyKey =
    PropertyKey::new("Background.BlendMode", PropertyValue::static_str(""));

fn parse_for(
    input: &str,
    key: &'static PropertyKey,
) -> (Option<Result<PropertyValue, ()>>, Vec<crate::errors::Error>) {
    let mut p = crate::parse::test_parser("t.zstyle", input);
    let mut source = ParserInput::new(input);
    let mut parser = Parser::new(&mut source);
    let result = parse_background_ext(&mut parser, &mut p, 1, key);
    (result, std::mem::take(&mut p.errors))
}

fn parse_value(input: &str, key: &'static PropertyKey) -> PropertyValue {
    let (claimed, errors) = parse_for(input, key);
    assert!(claimed.is_some(), "key {} was not claimed", key.name());
    let value = claimed.unwrap().unwrap_or_else(|_| {
        panic!(
            "expected '{input}' to parse, errors: {:?}",
            errors.iter().map(|e| &e.headline).collect::<Vec<_>>()
        )
    });
    assert!(
        errors.is_empty(),
        "unexpected diagnostics for '{input}': {errors:?}"
    );
    value
}

fn layers(input: &str) -> BackgroundLayers {
    parse_value(input, &props::BACKGROUND)
        .get::<BackgroundLayers>()
        .unwrap_or_else(|| panic!("expected BackgroundLayers for '{input}'"))
}

fn first_gradient(input: &str) -> Gradient {
    let layers = layers(input);
    match &layers.layers()[0].image {
        Some(BackgroundImage::Gradient(g)) => g.clone(),
        other => panic!("expected a gradient image, got {other:?}"),
    }
}

#[test]
fn linear_gradient_parses_angle_and_stops() {
    let g = first_gradient("linear-gradient(90deg, @accent_fill 0%, transparent 100%)");
    assert!(!g.repeating);
    match &g.kind {
        GradientKind::Linear { angle, stops } => {
            assert_eq!(*angle, Angle::from_degrees(90.0));
            assert_eq!(stops.len(), 2);
            assert_eq!(stops[0].color, GradientColor::token("accent_fill"));
            assert_eq!(stops[0].position, Some(StopPosition::Percentage(0.0)));
            assert_eq!(
                stops[1].color,
                GradientColor::Literal(Color::rgba(0.0, 0.0, 0.0, 0.0))
            );
            assert_eq!(stops[1].position, Some(StopPosition::Percentage(1.0)));
        }
        other => panic!("expected Linear, got {other:?}"),
    }
}

#[test]
fn linear_gradient_parses_direction_keywords() {
    for (direction, degrees) in [
        ("to top", 0.0),
        ("to right", 90.0),
        ("to bottom", 180.0),
        ("to left", 270.0),
        ("to top right", 45.0),
        ("to bottom left", 225.0),
        ("right", 90.0), // legacy single-side direction
    ] {
        let g = first_gradient(&format!("linear-gradient({direction}, #000 0%, #fff 100%)"));
        match &g.kind {
            GradientKind::Linear { angle, .. } => {
                assert_eq!(
                    *angle,
                    Angle::from_degrees(degrees),
                    "direction={direction}"
                )
            }
            other => panic!("expected Linear, got {other:?}"),
        }
    }
}

#[test]
fn gradient_stops_accept_percentage_pixel_and_two_positions() {
    let g = first_gradient("linear-gradient(#fff 10%, #000 8px 24px, transparent)");
    let stops = g.stops();
    assert_eq!(stops.len(), 3);
    assert_eq!(stops[0].position, Some(StopPosition::Percentage(0.1)));
    assert_eq!(stops[1].position, Some(StopPosition::Length(8.0)));
    assert_eq!(stops[1].end_position, Some(StopPosition::Length(24.0)));
    assert_eq!(stops[2].position, None, "a stop may omit its position");
    // Literal hex (3 / 6 / 8 digits) is handled by value_core::parse_hex_color.
    assert_eq!(
        stops[0].color.as_literal(),
        Some(Color::rgba(1.0, 1.0, 1.0, 1.0))
    );
}

#[test]
fn angle_units_are_converted_to_radians() {
    for (text, want) in [
        ("90deg", Angle::from_degrees(90.0)),
        ("0.5turn", Angle::from_turns(0.5)),
        (
            "1.5707964rad",
            Angle::from_radians(std::f32::consts::FRAC_PI_2),
        ),
        ("100grad", Angle::from_degrees(90.0)),
    ] {
        let g = first_gradient(&format!("linear-gradient({text}, #000, #fff)"));
        match &g.kind {
            GradientKind::Linear { angle, .. } => assert_eq!(*angle, want, "angle={text}"),
            other => panic!("expected Linear, got {other:?}"),
        }
    }
    assert_eq!(
        Angle::from_degrees(90.0).radians,
        std::f32::consts::FRAC_PI_2
    );
}

#[test]
fn bare_number_angle_is_rejected() {
    let (claimed, errors) = parse_for("linear-gradient(90, #000, #fff)", &props::BACKGROUND);
    assert!(claimed.is_some());
    assert!(claimed.unwrap().is_err(), "unitless angle must be an error");
    assert_eq!(errors.len(), 1, "exactly one precise diagnostic expected");
}

#[test]
fn radial_gradient_parses_circle_at_anchor_and_size_keywords() {
    let g = first_gradient("radial-gradient(circle farthest-side at center, #fff 0%, @card 100%)");
    match &g.kind {
        GradientKind::Radial {
            shape,
            size,
            position,
            stops,
        } => {
            assert_eq!(*shape, RadialShape::Circle);
            assert_eq!(*size, RadialSize::FarthestSide);
            assert_eq!(*position, GradientPosition::default());
            assert_eq!(stops.len(), 2);
            assert_eq!(stops[1].color, GradientColor::token("card"));
        }
        other => panic!("expected Radial, got {other:?}"),
    }
}

#[test]
fn radial_gradient_parses_ellipse_with_explicit_radii_and_offset_position() {
    let g = first_gradient("radial-gradient(ellipse 120px 80px at 10px 20px, #fff, #000)");
    match &g.kind {
        GradientKind::Radial {
            shape,
            size,
            position,
            ..
        } => {
            assert_eq!(*shape, RadialShape::Ellipse);
            assert_eq!(
                *size,
                RadialSize::Explicit {
                    x: 120.0,
                    y: Some(80.0)
                }
            );
            assert_eq!(
                *position,
                GradientPosition::Offset {
                    x: PositionComponent::Length(10.0),
                    y: PositionComponent::Length(20.0),
                }
            );
        }
        other => panic!("expected Radial, got {other:?}"),
    }
}

#[test]
fn conic_gradient_parses_from_angle_and_anchor() {
    let g = first_gradient("conic-gradient(from 0.5turn at top-left, @a 0turn, @b 0.5turn)");
    match &g.kind {
        GradientKind::Conic {
            start_angle,
            position,
            stops,
        } => {
            assert_eq!(*start_angle, Angle::from_turns(0.5));
            assert_eq!(
                *position,
                GradientPosition::Anchor(crate::gradient::AnchorPoint::TopLeft)
            );
            assert_eq!(stops.len(), 2);
            assert_eq!(
                stops[1].position,
                Some(StopPosition::Angle(Angle::from_turns(0.5)))
            );
        }
        other => panic!("expected Conic, got {other:?}"),
    }
}

#[test]
fn repeating_gradients_set_the_repeating_flag() {
    for text in [
        "repeating-linear-gradient(45deg, #000 0, #fff 8px)",
        "repeating-radial-gradient(circle at center, #000 0, #fff 8px)",
        "repeating-conic-gradient(from 0deg, #000 0turn, #fff 0.5turn)",
    ] {
        assert!(first_gradient(text).repeating, "text={text}");
    }
}

#[test]
fn background_shorthand_builds_multiple_layers() {
    let value = parse_value(
        "@a, linear-gradient(90deg, #fff, #000), #123456",
        &props::BACKGROUND,
    );
    let stack = value.get::<BackgroundLayers>().unwrap();
    assert_eq!(stack.layers().len(), 3);
    assert_eq!(stack.layers()[0].color, Some(GradientColor::token("a")));
    assert!(matches!(
        stack.layers()[1].image,
        Some(BackgroundImage::Gradient(_))
    ));
    assert!(matches!(
        stack.layers()[2].color,
        Some(GradientColor::Literal(_))
    ));
}

#[test]
fn single_color_background_keeps_the_native_value_shape() {
    // No regression for existing stylesheets: plain colors stay native.
    let value = parse_value("@accent_fill", &props::BACKGROUND);
    assert!(value.is_resource());
    assert_eq!(value.resource_key(), Some("accent_fill"));
    let value = parse_value("transparent", &props::BACKGROUND);
    assert_eq!(value.get::<Color>(), Some(Color::rgba(0.0, 0.0, 0.0, 0.0)));
}

#[test]
fn background_image_accepts_url_and_texture_token() {
    let stack = parse_value("url(\"hero.png\"), @hero_texture, none", &BACKGROUND_IMAGE)
        .get::<BackgroundLayers>()
        .unwrap();
    assert_eq!(stack.layers().len(), 3);
    assert_eq!(
        stack.layers()[0].image,
        Some(BackgroundImage::Url("hero.png".into()))
    );
    assert_eq!(
        stack.layers()[1].image,
        Some(BackgroundImage::TextureToken("hero_texture".into()))
    );
    assert_eq!(stack.layers()[2].image, Some(BackgroundImage::None));
}

#[test]
fn background_longhands_produce_typed_values() {
    let pos = parse_value("10px 20px", &BACKGROUND_POSITION)
        .get::<BackgroundPosition>()
        .unwrap();
    assert_eq!(pos.x, PositionComponent::Length(10.0));
    assert_eq!(pos.y, PositionComponent::Length(20.0));

    assert_eq!(
        parse_value("center", &BACKGROUND_POSITION)
            .get::<BackgroundPosition>()
            .unwrap(),
        BackgroundPosition::CENTER
    );
    assert_eq!(
        parse_value("cover", &BACKGROUND_SIZE)
            .get::<BackgroundSize>()
            .unwrap()
            .fit,
        Some(BackgroundFit::Cover)
    );
    let size = parse_value("64px 32px", &BACKGROUND_SIZE)
        .get::<BackgroundSize>()
        .unwrap();
    assert_eq!(size.width, SizeComponent::Length(64.0));
    assert_eq!(size.height, SizeComponent::Length(32.0));

    let repeat = parse_value("repeat-x", &BACKGROUND_REPEAT)
        .get::<BackgroundRepeat>()
        .unwrap();
    assert_eq!(repeat.x, RepeatMode::Repeat);
    assert_eq!(repeat.y, RepeatMode::NoRepeat);

    assert_eq!(
        parse_value("padding-box", &BACKGROUND_CLIP)
            .get::<BackgroundBox>()
            .unwrap(),
        BackgroundBox::Padding
    );
    assert_eq!(
        parse_value("content-box", &BACKGROUND_ORIGIN)
            .get::<BackgroundBox>()
            .unwrap(),
        BackgroundBox::Content
    );
    assert_eq!(
        parse_value("local", &BACKGROUND_ATTACHMENT)
            .get::<BackgroundAttachment>()
            .unwrap(),
        BackgroundAttachment::Local
    );
    let blend = parse_value("multiply, screen", &BACKGROUND_BLEND_MODE)
        .get::<BackgroundBlendModes>()
        .unwrap();
    assert_eq!(blend.0, vec!["multiply".into(), "screen".into()]);

    let color = parse_value("@accent_fill", &BACKGROUND_COLOR);
    assert!(color.is_resource());
}

#[test]
fn invalid_gradient_syntax_reports_exactly_one_error() {
    for bad in [
        "linear-gradient()",
        "linear-gradient(90, #000, #fff)",
        "linear-gradient(90deg, 10px, #fff)",
        "radial-gradient(circle at bogus, #000, #fff)",
        "conic-gradient(from bogus, #000, #fff)",
        "bogus-gradient(#000, #fff)",
        "linear-gradient(90deg, #zzzzzz)",
    ] {
        let (claimed, errors) = parse_for(bad, &props::BACKGROUND);
        assert!(claimed.is_some(), "key must be claimed for '{bad}'");
        assert!(claimed.unwrap().is_err(), "bad input must fail: '{bad}'");
        assert_eq!(
            errors.len(),
            1,
            "one precise error for '{bad}', got {errors:?}"
        );
    }
}

#[test]
fn invalid_longhand_values_are_not_silently_ignored() {
    for (input, key) in [
        ("bogus", &BACKGROUND_POSITION),
        ("bogus", &BACKGROUND_SIZE),
        ("bogus", &BACKGROUND_REPEAT),
        ("bogus", &BACKGROUND_CLIP),
        ("bogus", &BACKGROUND_ATTACHMENT),
        ("bogus", &BACKGROUND_BLEND_MODE),
        ("", &BACKGROUND_COLOR),
    ] {
        let (claimed, errors) = parse_for(input, key);
        assert!(claimed.is_some());
        assert!(claimed.unwrap().is_err(), "bad input must fail: '{input}'");
        assert_eq!(errors.len(), 1, "one error for '{input}', got {errors:?}");
    }
}

#[test]
fn parse_background_ext_ignores_unrelated_keys() {
    let (claimed, _) = parse_for("90deg", &props::WIDTH);
    assert!(claimed.is_none(), "unrelated keys must return None");
    let (claimed, _) = parse_for("linear-gradient(#000, #fff)", &props::CORNER_SHAPE);
    assert!(claimed.is_none());
}

#[test]
fn gradient_display_round_trips_through_the_parser() {
    for text in [
        "linear-gradient(90deg, @accent_fill 0%, transparent 100%)",
        "radial-gradient(circle at top-left, #fff 0%, @card 100%)",
        "conic-gradient(from 0.5turn at center, @a 0turn, @b 0.5turn)",
        "repeating-linear-gradient(45deg, #000 0px, #fff 8px)",
    ] {
        let original = first_gradient(text);
        let rendered = original.to_css();
        assert!(
            rendered.starts_with("linear-gradient")
                || rendered.starts_with("radial-gradient")
                || rendered.starts_with("conic-gradient")
                || rendered.starts_with("repeating-"),
            "canonical syntax expected: {rendered}"
        );
        let reparsed = first_gradient(&rendered);
        assert_eq!(
            original, reparsed,
            "round-trip failed for '{text}' -> '{rendered}'"
        );
    }
}

#[test]
fn formatter_preserves_gradient_syntax_verbatim() {
    // `fmt.rs` is whitespace-only: no formatter change is needed for gradients.
    // This test pins that promise for the new function / comma syntax.
    let src = "box hero {\n    background: linear-gradient(90deg, @accent_fill 0%, transparent 100%);\n    background-image: radial-gradient(circle at center, #fff, @card), url(\"a.png\");\n}\n";
    let out = crate::format_style(src).expect("source must be recognizable");
    assert_eq!(out, src, "formatter must not rewrite gradient values");
    assert!(crate::is_formatted(src));
}
