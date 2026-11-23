//! Tests for the transform domain parsers and value types (WP2, G14–G22).
//!
//! Wired as `#[cfg(test)] #[path = "transform_tests.rs"] mod transform_tests;`
//! by the temporary validation crate (and by the integrator, when merging).

use cssparser::{Parser, ParserInput};
use zephyra_core::layout::Anchor;
use zephyra_core::property::{PropertyKey, PropertyValue};
use zephyra_core::props;

use crate::errors::Error;
use crate::value::value_ext_transform::{
    parse_transform_ext, Angle, Rotate, Scale2D, Skew, Transform, TransformFunction,
    TransformLength, TransformOrigin, Translate2D,
};

/// The integrator defines these statics with these exact names (see the manifest).
/// A leaked key is fine in a *test* fixture; production code never allocates keys.
fn key(name: &'static str) -> &'static PropertyKey {
    Box::leak(Box::new(PropertyKey::new(name, PropertyValue::float(0.0))))
}

fn claims(claimed: &'static PropertyKey, input: &str) -> bool {
    let mut p = crate::parse::test_parser("t.zstyle", input);
    let mut source = ParserInput::new(input);
    let mut parser = Parser::new(&mut source);
    parse_transform_ext(&mut parser, &mut p, 1, claimed).is_some()
}

fn parse(name: &'static str, input: &str) -> (Result<PropertyValue, ()>, Vec<Error>) {
    let mut p = crate::parse::test_parser("t.zstyle", input);
    let mut source = ParserInput::new(input);
    let mut parser = Parser::new(&mut source);
    let out = parse_transform_ext(&mut parser, &mut p, 1, key(name))
        .expect("a transform key must be claimed");
    (out, std::mem::take(&mut p.errors))
}

fn ok(name: &'static str, input: &str) -> PropertyValue {
    let (out, errors) = parse(name, input);
    assert!(errors.is_empty(), "input={input} errors={errors:?}");
    out.unwrap_or_else(|_| panic!("input={input} should parse"))
}

fn close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-5,
        "actual={actual} expected={expected}"
    );
}

#[test]
fn parse_transform_ext_claims_only_transform_keys() {
    for name in [
        "Translate",
        "Scale",
        "Rotate",
        "SkewX",
        "SkewY",
        "TransformOrigin",
        "Transform",
    ] {
        assert!(claims(key(name), "1"), "key={name} should be claimed");
    }
    // Unrelated keys — including the four existing split transform keys used by
    // hover states — must stay on the generic scalar path.
    for existing in [
        &props::WIDTH,
        &props::BACKGROUND,
        &props::TRANSLATE_X,
        &props::TRANSLATE_Y,
        &props::SCALE_X,
        &props::SCALE_Y,
    ] {
        assert!(
            !claims(existing, "1"),
            "key={} must not be claimed",
            existing.name()
        );
    }
}

#[test]
fn translate_parses_px_pair_single_value_bare_numbers_and_commas() {
    let value = ok("Translate", "8px -4px").get::<Translate2D>().unwrap();
    assert_eq!(value.dx, TransformLength::px(8.0));
    assert_eq!(value.dy, TransformLength::px(-4.0));
    assert_eq!(
        value.as_split(),
        (TransformLength::px(8.0), TransformLength::px(-4.0))
    );
    assert_eq!(value.as_split_px((100.0, 100.0)), (8.0, -4.0));

    let value = ok("Translate", "8px").get::<Translate2D>().unwrap();
    assert_eq!(
        value.dy,
        TransformLength::zero(),
        "one value means dy = 0px"
    );

    // A bare number is DIP in zstyle, and commas are accepted as separators.
    let value = ok("Translate", "8 -4").get::<Translate2D>().unwrap();
    assert_eq!(value.dx, TransformLength::px(8.0));
    assert_eq!(value.dy, TransformLength::px(-4.0));
    let value = ok("Translate", "8px, -4px").get::<Translate2D>().unwrap();
    assert_eq!(value.dy, TransformLength::px(-4.0));
}

#[test]
fn translate_parses_percentages_and_mixed_lengths() {
    let value = ok("Translate", "50% 25%").get::<Translate2D>().unwrap();
    assert_eq!(value.dx, TransformLength::percent(0.5));
    assert_eq!(value.dy, TransformLength::percent(0.25));
    assert_eq!(value.as_split_px((200.0, 400.0)), (100.0, 100.0));

    let value = ok("Translate", "8px 50%").get::<Translate2D>().unwrap();
    assert_eq!(value.dx.as_px(), Some(8.0));
    assert_eq!(value.dy.as_percent(), Some(0.5));
    assert_eq!(
        value.as_split(),
        (TransformLength::px(8.0), TransformLength::percent(0.5))
    );
}

#[test]
fn scale_parses_uniform_pair_percentage_and_sanitizes_non_positive() {
    let value = ok("Scale", "1.05").get::<Scale2D>().unwrap();
    assert_eq!(value.as_split(), (1.05, 1.05));

    let value = ok("Scale", "1.1 0.9").get::<Scale2D>().unwrap();
    assert_eq!(value.as_split(), (1.1, 0.9));

    // CSS-style percentage: 110% == 1.1.
    let value = ok("Scale", "110%").get::<Scale2D>().unwrap();
    assert_eq!(value.as_split(), (1.1, 1.1));

    // <= 0 becomes 1.0, matching the existing SCALE_X/Y paint rule.
    let value = ok("Scale", "0 -2").get::<Scale2D>().unwrap();
    assert_eq!(value.as_split(), (1.0, 1.0));
}

#[test]
fn rotate_converts_deg_rad_and_turn_to_radians() {
    let value = ok("Rotate", "30deg").get::<Rotate>().unwrap();
    close(value.angle.radians(), std::f32::consts::PI / 6.0);

    let value = ok("Rotate", "0.5turn").get::<Rotate>().unwrap();
    close(value.angle.radians(), std::f32::consts::PI);

    let value = ok("Rotate", "1rad").get::<Rotate>().unwrap();
    close(value.angle.radians(), 1.0);

    // Angle units are ASCII-case insensitive, like the rest of zstyle's keywords.
    let value = ok("Rotate", "90DEG").get::<Rotate>().unwrap();
    close(value.angle.radians(), std::f32::consts::FRAC_PI_2);
    close(value.angle.degrees(), 90.0);
}

#[test]
fn rotate_rejects_unitless_and_unknown_angle_units() {
    for input in ["30", "30grad", "30%", "30px", "bogus"] {
        let (out, errors) = parse("Rotate", input);
        assert!(out.is_err(), "input={input} must fail");
        assert_eq!(
            errors.len(),
            1,
            "input={input} must record exactly one error"
        );
    }
    assert_eq!(Angle::ZERO.radians(), 0.0);
}

#[test]
fn skew_x_and_skew_y_store_the_named_axis() {
    let value = ok("SkewX", "10deg").get::<Skew>().unwrap();
    close(value.x.radians(), 10.0_f32.to_radians());
    assert_eq!(value.y, Angle::ZERO);

    let value = ok("SkewY", "0.25turn").get::<Skew>().unwrap();
    assert_eq!(value.x, Angle::ZERO);
    close(value.y.radians(), std::f32::consts::FRAC_PI_2);

    let value = ok("SkewY", "0.5rad").get::<Skew>().unwrap();
    close(value.y.radians(), 0.5);
}

#[test]
fn transform_origin_maps_anchor_keywords_and_nine_point_names() {
    for (input, want) in [
        ("center", Anchor::Center),
        ("CENTER", Anchor::Center),
        ("left top", Anchor::TopLeft),
        ("top left", Anchor::TopLeft),
        ("top right", Anchor::TopRight),
        ("right top", Anchor::TopRight),
        ("left bottom", Anchor::BottomLeft),
        ("bottom-right", Anchor::BottomRight),
        ("right bottom", Anchor::BottomRight),
        ("center-right", Anchor::CenterRight),
        ("bottom-center", Anchor::BottomCenter),
        ("left", Anchor::CenterLeft),
        ("top", Anchor::TopCenter),
    ] {
        let value = ok("TransformOrigin", input)
            .get::<TransformOrigin>()
            .unwrap();
        assert_eq!(value, TransformOrigin::Anchor(want), "input={input}");
    }
    // The keyword form reuses core's Anchor vocabulary verbatim.
    assert_eq!(
        TransformOrigin::Anchor(Anchor::BottomRight).factors((100.0, 200.0)),
        (1.0, 1.0)
    );
}

#[test]
fn transform_origin_parses_percentage_pixel_and_mixed_pairs() {
    let value = ok("TransformOrigin", "50% 20%")
        .get::<TransformOrigin>()
        .unwrap();
    assert_eq!(
        value,
        TransformOrigin::Point {
            x: TransformLength::percent(0.5),
            y: TransformLength::percent(0.2),
        }
    );
    assert_eq!(value.factors((200.0, 100.0)), (0.5, 0.2));

    let value = ok("TransformOrigin", "8px 12px")
        .get::<TransformOrigin>()
        .unwrap();
    assert_eq!(
        value,
        TransformOrigin::Point {
            x: TransformLength::px(8.0),
            y: TransformLength::px(12.0),
        }
    );

    // One numeric component defaults the other axis to 50%.
    let value = ok("TransformOrigin", "8px")
        .get::<TransformOrigin>()
        .unwrap();
    assert_eq!(
        value,
        TransformOrigin::Point {
            x: TransformLength::px(8.0),
            y: TransformLength::center(),
        }
    );

    // Mixed keyword + length (`left 20px`).
    let value = ok("TransformOrigin", "left 20px")
        .get::<TransformOrigin>()
        .unwrap();
    assert_eq!(
        value,
        TransformOrigin::Point {
            x: TransformLength::percent(0.0),
            y: TransformLength::px(20.0),
        }
    );
}

#[test]
fn transform_origin_rejects_unknown_words_and_bad_lengths() {
    for input in [
        "middle",
        "10deg 20deg",
        "center bogus",
        "left, bogus",
        "50% foo",
    ] {
        let (out, errors) = parse("TransformOrigin", input);
        assert!(out.is_err(), "input={input} must fail");
        assert_eq!(
            errors.len(),
            1,
            "input={input} must record exactly one error"
        );
    }
}

#[test]
fn transform_function_list_preserves_order_and_values() {
    let value = ok("Transform", "translate(8px, -4px) rotate(30deg) scale(1.1)")
        .get::<Transform>()
        .unwrap();
    assert_eq!(
        value.functions.len(),
        3,
        "order and count are part of the value"
    );

    match &value.functions[0] {
        TransformFunction::Translate(t) => {
            assert_eq!(t.dx, TransformLength::px(8.0));
            assert_eq!(t.dy, TransformLength::px(-4.0));
        }
        other => panic!("expected translate, got {other:?}"),
    }
    match &value.functions[1] {
        TransformFunction::Rotate(a) => close(a.radians(), std::f32::consts::PI / 6.0),
        other => panic!("expected rotate, got {other:?}"),
    }
    match &value.functions[2] {
        TransformFunction::Scale(s) => assert_eq!(s.as_split(), (1.1, 1.1)),
        other => panic!("expected scale, got {other:?}"),
    }
}

#[test]
fn transform_function_list_accepts_axis_aliases_and_none() {
    let value = ok("Transform", "none").get::<Transform>().unwrap();
    assert!(value.is_empty(), "transform: none is the empty list");
    assert_eq!(value, Transform::none());

    let value = ok("Transform", "scaleX(2) skewY(10deg)")
        .get::<Transform>()
        .unwrap();
    let mut expected = Transform::none();
    expected.push(TransformFunction::Scale(Scale2D::new(2.0, 1.0)));
    expected.push(TransformFunction::SkewY(Angle::from_degrees(10.0)));
    assert_eq!(value, expected);
    assert_eq!(value.functions.len(), 2);
    assert_eq!(
        value.functions[0],
        TransformFunction::Scale(Scale2D::new(2.0, 1.0))
    );
    match &value.functions[1] {
        TransformFunction::SkewY(a) => close(a.radians(), 10.0_f32.to_radians()),
        other => panic!("expected skewY, got {other:?}"),
    }

    let value = ok("Transform", "translate-x(4px) scale-y(0.5)")
        .get::<Transform>()
        .unwrap();
    assert_eq!(
        value.functions[0],
        TransformFunction::Translate(Translate2D::x_only(TransformLength::px(4.0)))
    );
    assert_eq!(
        value.functions[1],
        TransformFunction::Scale(Scale2D::new(1.0, 0.5))
    );
}

#[test]
fn transform_function_list_rejects_unknown_and_malformed_functions() {
    for input in [
        "bogus(1px)",
        "rotate(30)",
        "translate()",
        "scale(1px)",
        "30deg",
        "rotate(30deg) oops",
    ] {
        let (out, errors) = parse("Transform", input);
        assert!(out.is_err(), "input={input} must fail");
        assert_eq!(
            errors.len(),
            1,
            "input={input} must record exactly one error"
        );
    }
}

#[test]
fn invalid_values_record_exactly_one_error() {
    for (name, input) in [
        ("Translate", "#fff"),
        ("Translate", "8px bogus"),
        ("Translate", "8em"),
        ("Scale", "1px"),
        ("Rotate", "30"),
        ("SkewX", "10"),
        ("TransformOrigin", "middle"),
        ("TransformOrigin", "left bogus"),
        ("Transform", "bogus(1px)"),
    ] {
        let (out, errors) = parse(name, input);
        assert!(out.is_err(), "{name}: {input} must fail");
        assert_eq!(
            errors.len(),
            1,
            "{name}: {input} must record exactly one diagnostic"
        );
        assert!(!errors[0].hint.is_empty(), "diagnostics must carry a hint");
    }
}

#[test]
fn existing_split_transform_keys_still_parse_through_generic_path() {
    // `scale-x` / `translate-x` are used by hover rules today; claiming only the new
    // shorthand keys must not disturb them.
    let result = crate::parse::parse("t.zstyle", "box { scale-x: 1.2; translate-x: 8px; }");
    assert!(result.errors.is_empty(), "errors={:?}", result.errors);
    let declarations = &result.sheet.rules()[0].declarations;
    assert_eq!(declarations.len(), 2);
    assert_eq!(declarations[0].value.get::<f32>(), Some(1.2));
    assert_eq!(declarations[1].value.get::<f32>(), Some(8.0));
}
