//! Tests for the WP6 layout extension (`value_ext_layout` + `layout_extra`).
//!
//! The keys are local test doubles: the real `PropertyKey` statics are added by
//! the integrator (see the manifest), and `parse_layout_ext` claims them by
//! `key.name()`. Each static below uses exactly the name from
//! `HANDLED_KEY_NAMES`, so these tests fail loudly if the two drift apart.

use cssparser::{Parser, ParserInput};
use zephyra_core::core::Color;
use zephyra_core::layout::Overflow;
use zephyra_core::property::{PropertyKey, PropertyValue};

use super::layout_extra::*;
use super::value_ext_layout::{parse_layout_ext, HANDLED_KEY_NAMES};
use crate::errors::Error;

macro_rules! layout_key {
    ($name:ident, $key_name:expr) => {
        static $name: PropertyKey = PropertyKey::new($key_name, PropertyValue::float(f32::NAN));
    };
}

layout_key!(Z_INDEX, "ZIndex");
layout_key!(OUTLINE, "Outline");
layout_key!(OUTLINE_WIDTH, "OutlineWidth");
layout_key!(OUTLINE_COLOR, "OutlineColor");
layout_key!(OUTLINE_STYLE, "OutlineStyle");
layout_key!(OUTLINE_OFFSET, "OutlineOffset");
layout_key!(MARGIN, "Margin");
layout_key!(MARGIN_TOP, "MarginTop");
layout_key!(MARGIN_RIGHT, "MarginRight");
layout_key!(MARGIN_BOTTOM, "MarginBottom");
layout_key!(MARGIN_LEFT, "MarginLeft");
layout_key!(GRID_COLUMNS, "GridTemplateColumns");
layout_key!(GRID_ROWS, "GridTemplateRows");
layout_key!(GRID_AUTO_FLOW, "GridAutoFlow");
layout_key!(GRID_AREA, "GridArea");
layout_key!(MASK_IMAGE, "MaskImage");
layout_key!(MASK_MODE, "MaskMode");
layout_key!(MASK_COMPOSITE, "MaskComposite");
layout_key!(PADDING_TOP, "PaddingTop");
layout_key!(OVERFLOW_X, "OverflowX");
layout_key!(ASPECT_RATIO, "AspectRatio");
layout_key!(BOX_SIZING, "BoxSizing");
layout_key!(STICKY_TOP, "StickyTop");
layout_key!(SCROLL_BEHAVIOR, "ScrollBehavior");
layout_key!(SCROLL_SNAP_TYPE, "ScrollSnapType");
layout_key!(SCROLLBAR_WIDTH, "ScrollbarWidth");
layout_key!(OBJECT_FIT, "ObjectFit");
layout_key!(OBJECT_POSITION, "ObjectPosition");
layout_key!(IMAGE_RENDERING, "ImageRendering");
layout_key!(STROKE_WIDTH, "StrokeWidth");
layout_key!(STROKE_COLOR, "StrokeColor");
layout_key!(FILL_RULE, "FillRule");
layout_key!(WIDTH, "Width");

fn parse(key: &'static PropertyKey, css: &str) -> (Result<PropertyValue, ()>, Vec<Error>) {
    let mut p = crate::parse::test_parser("layout.zstyle", css);
    let mut source = ParserInput::new(css);
    let mut parser = Parser::new(&mut source);
    let result = parse_layout_ext(&mut parser, &mut p, 1, key)
        .unwrap_or_else(|| panic!("parser did not claim key {}", key.name()));
    (result, std::mem::take(&mut p.errors))
}

fn assert_invalid(key: &'static PropertyKey, css: &str) {
    let (result, errors) = parse(key, css);
    assert!(result.is_err(), "expected an error for `{css}`");
    assert_eq!(
        errors.len(),
        1,
        "exactly one diagnostic expected for `{css}`"
    );
}

#[test]
fn handled_key_names_are_unique() {
    let mut names = HANDLED_KEY_NAMES.to_vec();
    names.sort_unstable();
    let count = names.len();
    names.dedup();
    assert_eq!(
        names.len(),
        count,
        "duplicate key name in HANDLED_KEY_NAMES"
    );
}

#[test]
fn z_index_parses_auto_and_signed_integers() {
    let (value, errors) = parse(&Z_INDEX, "auto");
    assert!(errors.is_empty());
    assert_eq!(value.unwrap().get::<ZIndex>(), Some(ZIndex::Auto));

    for (css, z) in [("5", 5), ("-3", -3), ("0", 0)] {
        let (value, errors) = parse(&Z_INDEX, css);
        assert!(errors.is_empty(), "css={css}");
        let got = value.unwrap().get::<ZIndex>().unwrap();
        assert_eq!(got, ZIndex::Value(z), "css={css}");
        assert_eq!(got.z(), z);
    }
    assert_eq!(ZIndex::Auto.z(), 0);
}

#[test]
fn z_index_rejects_fractions_and_unknown_keywords() {
    for css in ["2.5", "top", "5 6", ""] {
        assert_invalid(&Z_INDEX, css);
    }
}

#[test]
fn outline_shorthand_parses_width_style_and_token_color() {
    let (value, errors) = parse(&OUTLINE, "2px solid @accent_fill");
    assert!(errors.is_empty());
    let outline = value.unwrap().get::<Outline>().unwrap();
    assert_eq!(outline.width, 2.0);
    assert_eq!(outline.style, OutlineStyle::Solid);
    assert_eq!(outline.color, OutlineColor::token("accent_fill"));
    assert_eq!(outline.offset, 0.0);
}

#[test]
fn outline_shorthand_accepts_none_and_any_token_order() {
    let (value, errors) = parse(&OUTLINE, "none");
    assert!(errors.is_empty());
    let outline = value.unwrap().get::<Outline>().unwrap();
    assert_eq!(outline.style, OutlineStyle::None);
    assert_eq!(outline.width, 0.0);

    let (value, errors) = parse(&OUTLINE, "@accent_fill dashed 3px");
    assert!(errors.is_empty());
    let outline = value.unwrap().get::<Outline>().unwrap();
    assert_eq!(outline.width, 3.0);
    assert_eq!(outline.style, OutlineStyle::Dashed);
    assert_eq!(outline.color, OutlineColor::token("accent_fill"));

    let (value, errors) = parse(&OUTLINE, "1px #ff000080");
    assert!(errors.is_empty());
    let outline = value.unwrap().get::<Outline>().unwrap();
    assert_eq!(
        outline.color,
        OutlineColor::color(Color::rgba(1.0, 0.0, 0.0, 128.0 / 255.0))
    );
    // Omitted style defaults to solid rather than silently painting nothing.
    assert_eq!(outline.style, OutlineStyle::Solid);
}

#[test]
fn outline_longhands_parse_width_color_style_and_offset() {
    let (value, errors) = parse(&OUTLINE_WIDTH, "4px");
    assert!(errors.is_empty());
    assert_eq!(value.unwrap().get::<f32>(), Some(4.0));

    let (value, errors) = parse(&OUTLINE_OFFSET, "-2px");
    assert!(errors.is_empty());
    assert_eq!(value.unwrap().get::<f32>(), Some(-2.0));

    let (value, errors) = parse(&OUTLINE_COLOR, "@focus_ring");
    assert!(errors.is_empty());
    assert_eq!(value.unwrap().resource_key(), Some("focus_ring"));

    let (value, errors) = parse(&OUTLINE_COLOR, "transparent");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<Color>(),
        Some(Color::rgba(0.0, 0.0, 0.0, 0.0))
    );

    let (value, errors) = parse(&OUTLINE_STYLE, "DOTTED");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<OutlineStyle>(),
        Some(OutlineStyle::Dotted)
    );
}

#[test]
fn outline_rejects_unknown_style_and_malformed_color() {
    assert_invalid(&OUTLINE_STYLE, "wavy");
    assert_invalid(&OUTLINE_COLOR, "red");
    assert_invalid(&OUTLINE, "2px bogus @accent_fill");
    assert_invalid(&OUTLINE_WIDTH, "2px 3px");
}

#[test]
fn margin_shorthand_expands_one_to_four_values() {
    let cases: &[(&str, Margin)] = &[
        ("4px", Margin::new(4.0, 4.0, 4.0, 4.0)),
        ("8px 12px", Margin::new(8.0, 12.0, 8.0, 12.0)),
        ("8px 12px 16px", Margin::new(8.0, 12.0, 16.0, 12.0)),
        ("8px 12px 16px 20px", Margin::new(8.0, 12.0, 16.0, 20.0)),
    ];
    for (css, want) in cases {
        let (value, errors) = parse(&MARGIN, css);
        assert!(errors.is_empty(), "css={css}");
        assert_eq!(value.unwrap().get::<Margin>(), Some(*want), "css={css}");
    }
}

#[test]
fn margin_longhands_parse_floats() {
    for (key, css) in [
        (&MARGIN_TOP, "4px"),
        (&MARGIN_RIGHT, "5px"),
        (&MARGIN_BOTTOM, "6px"),
        (&MARGIN_LEFT, "7px"),
    ] {
        let (value, errors) = parse(key, css);
        assert!(errors.is_empty(), "css={css}");
        let want = css.trim_end_matches("px").parse::<f32>().unwrap();
        assert_eq!(value.unwrap().get::<f32>(), Some(want));
    }
}

#[test]
fn margin_rejects_too_many_values_and_non_numbers() {
    for css in ["1px 2px 3px 4px 5px", "4px auto", "", "4px, #fff"] {
        assert_invalid(&MARGIN, css);
    }
}

#[test]
fn grid_template_columns_parses_fr_px_and_repeat() {
    let (value, errors) = parse(&GRID_COLUMNS, "repeat(3, 1fr) 100px");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<Vec<GridTrackSize>>(),
        Some(vec![
            GridTrackSize::Fr(1.0),
            GridTrackSize::Fr(1.0),
            GridTrackSize::Fr(1.0),
            GridTrackSize::Px(100.0),
        ])
    );

    let (value, errors) = parse(&GRID_COLUMNS, "1fr 2fr");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<Vec<GridTrackSize>>(),
        Some(vec![GridTrackSize::Fr(1.0), GridTrackSize::Fr(2.0)])
    );

    let (value, errors) = parse(&GRID_COLUMNS, "auto 25%");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<Vec<GridTrackSize>>(),
        Some(vec![GridTrackSize::Auto, GridTrackSize::Percent(0.25)])
    );
}

#[test]
fn grid_template_rows_and_auto_flow_parse() {
    let (value, errors) = parse(&GRID_ROWS, "repeat(2, 100px 1fr)");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<Vec<GridTrackSize>>(),
        Some(vec![
            GridTrackSize::Px(100.0),
            GridTrackSize::Fr(1.0),
            GridTrackSize::Px(100.0),
            GridTrackSize::Fr(1.0),
        ])
    );

    for (css, want) in [
        ("row", GridAutoFlow::Row),
        ("column", GridAutoFlow::Column),
        ("row dense", GridAutoFlow::RowDense),
        ("column dense", GridAutoFlow::ColumnDense),
    ] {
        let (value, errors) = parse(&GRID_AUTO_FLOW, css);
        assert!(errors.is_empty(), "css={css}");
        assert_eq!(value.unwrap().get::<GridAutoFlow>(), Some(want));
    }
}

#[test]
fn grid_area_parses_line_numbers_auto_and_span() {
    let (value, errors) = parse(&GRID_AREA, "1 / 2 / 3 / 4");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<GridArea>(),
        Some(GridArea::new(
            GridLine::line(1),
            GridLine::line(2),
            GridLine::line(3),
            GridLine::line(4),
        ))
    );

    let (value, errors) = parse(&GRID_AREA, "1 / span 2");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<GridArea>(),
        Some(GridArea::new(
            GridLine::line(1),
            GridLine::span(2),
            GridLine::Auto,
            GridLine::Auto,
        ))
    );

    let (value, errors) = parse(&GRID_AREA, "auto");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<GridArea>(),
        Some(GridArea::new(
            GridLine::Auto,
            GridLine::Auto,
            GridLine::Auto,
            GridLine::Auto,
        ))
    );
}

#[test]
fn grid_rejects_bad_repeat_and_unknown_track() {
    for css in [
        "repeat(0, 1fr)",
        "repeat(3)",
        "repeat(3, bogus)",
        "min-content",
        "1 / 2 / 3 / 4 / 5",
        "",
    ] {
        let key = if css.contains('/') || css.is_empty() {
            &GRID_AREA
        } else {
            &GRID_COLUMNS
        };
        assert_invalid(key, css);
    }
}

#[test]
fn mask_image_parses_token_url_unquoted_url_and_none() {
    let (value, errors) = parse(&MASK_IMAGE, "@fade_mask");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<MaskImage>(),
        Some(MaskImage::Token("fade_mask".into()))
    );

    for css in [r#"url("fade.png")"#, "url(fade.png)"] {
        let (value, errors) = parse(&MASK_IMAGE, css);
        assert!(errors.is_empty(), "css={css}");
        assert_eq!(
            value.unwrap().get::<MaskImage>(),
            Some(MaskImage::Url("fade.png".into())),
            "css={css}"
        );
    }

    let (value, errors) = parse(&MASK_IMAGE, "none");
    assert!(errors.is_empty());
    assert_eq!(value.unwrap().get::<MaskImage>(), Some(MaskImage::None));
}

#[test]
fn mask_image_parses_linear_gradient_with_color_stops() {
    let (value, errors) = parse(
        &MASK_IMAGE,
        "linear-gradient(90deg, #fff 0%, transparent 100%)",
    );
    assert!(errors.is_empty());
    let Some(MaskImage::Gradient(gradient)) = value.unwrap().get::<MaskImage>() else {
        panic!("expected a gradient mask");
    };
    assert_eq!(gradient.kind, MaskGradientKind::Linear);
    assert!(!gradient.repeating);
    assert_eq!(gradient.angle_rad, Some(std::f32::consts::FRAC_PI_2));
    assert_eq!(gradient.stops.len(), 2);
    assert_eq!(
        gradient.stops[0].color,
        MaskColor::Color(Color::rgb(1.0, 1.0, 1.0))
    );
    assert_eq!(gradient.stops[0].position, Some(0.0));
    assert_eq!(gradient.stops[1].position, Some(1.0));
}

#[test]
fn mask_image_parses_repeating_radial_gradient_with_token_stop() {
    let (value, errors) = parse(
        &MASK_IMAGE,
        "repeating-radial-gradient(circle at center, #000 0%, @card 100%)",
    );
    assert!(errors.is_empty());
    let Some(MaskImage::Gradient(gradient)) = value.unwrap().get::<MaskImage>() else {
        panic!("expected a gradient mask");
    };
    assert_eq!(gradient.kind, MaskGradientKind::Radial);
    assert!(gradient.repeating);
    assert_eq!(gradient.stops.len(), 2);
    assert_eq!(gradient.stops[1].color, MaskColor::Token("card".into()));
}

#[test]
fn mask_mode_and_composite_parse_keywords() {
    for (css, want) in [
        ("alpha", MaskMode::Alpha),
        ("luminance", MaskMode::Luminance),
        ("match-source", MaskMode::MatchSource),
    ] {
        let (value, errors) = parse(&MASK_MODE, css);
        assert!(errors.is_empty(), "css={css}");
        assert_eq!(value.unwrap().get::<MaskMode>(), Some(want));
    }
    for (css, want) in [
        ("add", MaskComposite::Add),
        ("subtract", MaskComposite::Subtract),
        ("intersect", MaskComposite::Intersect),
        ("exclude", MaskComposite::Exclude),
    ] {
        let (value, errors) = parse(&MASK_COMPOSITE, css);
        assert!(errors.is_empty(), "css={css}");
        assert_eq!(value.unwrap().get::<MaskComposite>(), Some(want));
    }
}

#[test]
fn mask_rejects_unknown_url_gradient_and_mode() {
    assert_invalid(&MASK_IMAGE, "linear-gradient(90deg, #fff)");
    assert_invalid(&MASK_IMAGE, "url()");
    assert_invalid(&MASK_IMAGE, "rgb(0, 0, 0)");
    assert_invalid(&MASK_MODE, "bogus");
    assert_invalid(&MASK_COMPOSITE, "union");
}

#[test]
fn other_wp6_properties_parse_their_documented_forms() {
    let (value, errors) = parse(&PADDING_TOP, "4px");
    assert!(errors.is_empty());
    assert_eq!(value.unwrap().get::<f32>(), Some(4.0));

    let (value, errors) = parse(&OVERFLOW_X, "scroll");
    assert!(errors.is_empty());
    assert_eq!(value.unwrap().get::<Overflow>(), Some(Overflow::Scroll));

    let (value, errors) = parse(&ASPECT_RATIO, "16/9");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<AspectRatio>(),
        Some(AspectRatio::new(16.0, 9.0))
    );

    let (value, errors) = parse(&BOX_SIZING, "border-box");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<BoxSizing>(),
        Some(BoxSizing::BorderBox)
    );

    let (value, errors) = parse(&STICKY_TOP, "8px");
    assert!(errors.is_empty());
    assert_eq!(value.unwrap().get::<f32>(), Some(8.0));

    let (value, errors) = parse(&SCROLL_BEHAVIOR, "smooth");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<ScrollBehavior>(),
        Some(ScrollBehavior::Smooth)
    );

    let (value, errors) = parse(&SCROLL_SNAP_TYPE, "y mandatory");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<ScrollSnapType>(),
        Some(ScrollSnapType::new(
            ScrollSnapAxis::Y,
            Some(ScrollSnapStrictness::Mandatory)
        ))
    );

    let (value, errors) = parse(&SCROLLBAR_WIDTH, "thin");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<ScrollbarWidth>(),
        Some(ScrollbarWidth::Thin)
    );

    let (value, errors) = parse(&OBJECT_FIT, "cover");
    assert!(errors.is_empty());
    assert_eq!(value.unwrap().get::<ObjectFit>(), Some(ObjectFit::Cover));

    let (value, errors) = parse(&OBJECT_POSITION, "center");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<ObjectPosition>(),
        Some(ObjectPosition::new(0.5, 0.5))
    );

    let (value, errors) = parse(&OBJECT_POSITION, "10px 20px");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<ObjectPosition>(),
        Some(ObjectPosition::new(10.0, 20.0))
    );

    let (value, errors) = parse(&IMAGE_RENDERING, "pixelated");
    assert!(errors.is_empty());
    assert_eq!(
        value.unwrap().get::<ImageRendering>(),
        Some(ImageRendering::Pixelated)
    );

    let (value, errors) = parse(&STROKE_WIDTH, "2px");
    assert!(errors.is_empty());
    assert_eq!(value.unwrap().get::<f32>(), Some(2.0));

    let (value, errors) = parse(&STROKE_COLOR, "@accent_fill");
    assert!(errors.is_empty());
    assert_eq!(value.unwrap().resource_key(), Some("accent_fill"));

    let (value, errors) = parse(&FILL_RULE, "evenodd");
    assert!(errors.is_empty());
    assert_eq!(value.unwrap().get::<FillRule>(), Some(FillRule::Evenodd));
}

#[test]
fn other_wp6_properties_reject_invalid_values() {
    for (key, css) in [
        (&PADDING_TOP, "auto"),
        (&OVERFLOW_X, "clip"),
        (&ASPECT_RATIO, "0/9"),
        (&BOX_SIZING, "content"),
        (&SCROLL_BEHAVIOR, "instant"),
        (&SCROLL_SNAP_TYPE, "z mandatory"),
        (&SCROLLBAR_WIDTH, "medium"),
        (&OBJECT_FIT, "stretch"),
        (&OBJECT_POSITION, "bogus"),
        (&IMAGE_RENDERING, "smooth"),
        (&FILL_RULE, "winding"),
    ] {
        assert_invalid(key, css);
    }
}

#[test]
fn unknown_key_is_not_claimed() {
    let mut p = crate::parse::test_parser("layout.zstyle", "5");
    let mut source = ParserInput::new("5");
    let mut parser = Parser::new(&mut source);
    assert!(parse_layout_ext(&mut parser, &mut p, 1, &WIDTH).is_none());
    assert!(p.errors.is_empty());
}
