//! WP4 扩展值解析器的纯解析单元测试。
//!
//! 全部直接调用 [`super::value_ext_filter::parse_filter_ext`]，不依赖调度器接线顺序，
//! 因此集成方按任意顺序插入 `mod` 声明都能通过。

use super::value_ext_filter::*;
use crate::errors::Error;
use crate::parse::test_parser;
use cssparser::{Parser, ParserInput};
use zephyra_core::core::{Color, Point};
use zephyra_core::filter::{BlendMode, Filter, FilterChain};
use zephyra_core::property::{PropertyKey, PropertyValue};
use zephyra_core::props;
use zephyra_core::text::TextShadow;

/// 跑一次扩展解析，返回 `(结果, 收集到的错误)`。
fn run(input: &str, key: &'static PropertyKey) -> (Result<PropertyValue, ()>, Vec<Error>) {
    let mut p = test_parser("t.zstyle", input);
    let mut source = ParserInput::new(input);
    let mut parser = Parser::new(&mut source);
    let out = parse_filter_ext(&mut parser, &mut p, 1, key);
    (
        out.expect("the key must be claimed by parse_filter_ext"),
        std::mem::take(&mut p.errors),
    )
}

/// 16 个 CSS `mix-blend-mode` 关键字 → core 变体。
const CSS_BLEND_MODES: &[(&str, BlendMode)] = &[
    ("normal", BlendMode::SrcOver),
    ("multiply", BlendMode::Multiply),
    ("screen", BlendMode::Screen),
    ("overlay", BlendMode::Overlay),
    ("darken", BlendMode::Darken),
    ("lighten", BlendMode::Lighten),
    ("color-dodge", BlendMode::ColorDodge),
    ("color-burn", BlendMode::ColorBurn),
    ("hard-light", BlendMode::HardLight),
    ("soft-light", BlendMode::SoftLight),
    ("difference", BlendMode::Difference),
    ("exclusion", BlendMode::Exclusion),
    ("hue", BlendMode::Hue),
    ("saturation", BlendMode::Saturation),
    ("color", BlendMode::Color),
    ("luminosity", BlendMode::Luminosity),
];

/// CSS 没有、但 core 有的 13 个值 + 常用别名。
const EXTRA_BLEND_MODES: &[(&str, BlendMode)] = &[
    ("src-over", BlendMode::SrcOver),
    ("source-over", BlendMode::SrcOver),
    ("clear", BlendMode::Clear),
    ("src", BlendMode::Src),
    ("dst", BlendMode::Dst),
    ("dst-over", BlendMode::DstOver),
    ("src-in", BlendMode::SrcIn),
    ("dst-in", BlendMode::DstIn),
    ("src-out", BlendMode::SrcOut),
    ("dst-out", BlendMode::DstOut),
    ("src-atop", BlendMode::SrcATop),
    ("dst-atop", BlendMode::DstATop),
    ("xor", BlendMode::Xor),
    ("plus", BlendMode::Plus),
    ("add", BlendMode::Plus),
    ("modulate", BlendMode::Modulate),
];

fn blend(word: &str) -> Result<PropertyValue, ()> {
    run(word, &props::BLEND_MODE).0
}

fn chain(input: &str) -> Result<PropertyValue, ()> {
    run(input, &props::FILTER).0
}

fn filters(value: &PropertyValue) -> Vec<Filter> {
    value
        .get::<FilterChain>()
        .expect("value must be a filter chain")
        .filters()
        .to_vec()
}

// ---------------------------------------------------------------------------
// G33 — blend-mode
// ---------------------------------------------------------------------------

#[test]
fn blend_mode_maps_all_sixteen_css_keywords() {
    assert_eq!(CSS_BLEND_MODES.len(), 16);
    for &(word, want) in CSS_BLEND_MODES {
        let value = blend(word).unwrap_or_else(|_| panic!("{word} should parse"));
        assert_eq!(value.get::<BlendMode>(), Some(want), "word={word}");
    }
}

#[test]
fn blend_mode_exposes_every_core_variant_and_aliases() {
    for &(word, want) in EXTRA_BLEND_MODES {
        assert_eq!(
            blend(word).unwrap().get::<BlendMode>(),
            Some(want),
            "word={word}"
        );
    }
    // CSS 表 + 别名表去重后必须恰好覆盖 core 的 29 个值。
    let mut all: Vec<BlendMode> = CSS_BLEND_MODES
        .iter()
        .chain(EXTRA_BLEND_MODES.iter())
        .map(|(_, mode)| *mode)
        .collect();
    all.sort();
    all.dedup();
    assert_eq!(
        all.len(),
        BlendMode::COUNT,
        "all 29 core variants must be reachable"
    );
}

#[test]
fn blend_mode_is_ascii_case_insensitive() {
    assert_eq!(
        blend("MULTIPLY").unwrap().get::<BlendMode>(),
        Some(BlendMode::Multiply)
    );
    assert_eq!(
        blend("Color-Dodge").unwrap().get::<BlendMode>(),
        Some(BlendMode::ColorDodge)
    );
}

#[test]
fn blend_mode_rejects_unknown_keyword_with_one_error() {
    let (out, errors) = run("no-such-mode", &props::BLEND_MODE);
    assert!(out.is_err());
    assert_eq!(errors.len(), 1, "exactly one precise error expected");
}

// ---------------------------------------------------------------------------
// G34–G36 — filter chain
// ---------------------------------------------------------------------------

#[test]
fn filter_chain_parses_backdrop_blur() {
    let got = filters(&chain("backdrop-blur(8px)").unwrap());
    assert_eq!(got, vec![Filter::BackdropBlur { sigma: 8.0 }]);
}

#[test]
fn filter_chain_parses_lens() {
    let got = filters(&chain("lens(24px, 12px)").unwrap());
    assert_eq!(
        got,
        vec![Filter::Lens {
            refraction_height: 24.0,
            refraction_amount: 12.0,
        }]
    );
    // 两个参数缺一不可（core `Lens` 要求两个都有效）。
    assert!(chain("lens(24px)").is_err());
}

#[test]
fn filter_chain_parses_pixel_offset() {
    let got = filters(&chain("pixel-offset(6px, 14px)").unwrap());
    assert_eq!(
        got,
        vec![Filter::PixelOffset {
            amount: 6.0,
            bezel: 14.0,
        }]
    );
    // 省略 bezel 时用玻璃默认值。
    let got = filters(&chain("pixel-offset(6px)").unwrap());
    assert_eq!(
        got,
        vec![Filter::PixelOffset {
            amount: 6.0,
            bezel: zephyra_core::filter::Material::GLASS_OFFSET_BEZEL,
        }]
    );
}

#[test]
fn filter_chain_parses_mixed_new_and_existing_functions() {
    let got = filters(&chain("blur(2px) pixel-offset(6px, 14px)").unwrap());
    assert_eq!(
        got,
        vec![
            Filter::Blur {
                sigma_x: 2.0,
                sigma_y: 2.0,
            },
            Filter::PixelOffset {
                amount: 6.0,
                bezel: 14.0,
            },
        ]
    );
    let got = filters(&chain("backdrop-blur(4px), lens(10px, 5px)").unwrap());
    assert_eq!(got.len(), 2);
    assert_eq!(got[0], Filter::BackdropBlur { sigma: 4.0 });
    assert_eq!(
        got[1],
        Filter::Lens {
            refraction_height: 10.0,
            refraction_amount: 5.0,
        }
    );
}

#[test]
fn filter_chain_preserves_existing_functions() {
    assert_eq!(
        filters(&chain("blur(3px, 6px)").unwrap()),
        vec![Filter::Blur {
            sigma_x: 3.0,
            sigma_y: 6.0,
        }]
    );
    assert_eq!(
        filters(&chain("refraction(16px)").unwrap()),
        vec![Filter::Refraction {
            strength: 16.0,
            bezel: 20.0,
            dispersion: 0.0,
            ior: 1.5,
        }]
    );
    assert_eq!(
        filters(&chain("drop-shadow(1px 2px 3px #00000080)").unwrap()),
        vec![Filter::DropShadow {
            color: Color::rgba(0.0, 0.0, 0.0, 128.0 / 255.0),
            offset: Point::new(1.0, 2.0),
            sigma: 3.0,
        }]
    );
    // `none` 清空前面的链。
    assert!(filters(&chain("blur(2px) none").unwrap()).is_empty());
}

#[test]
fn filter_chain_rejects_unknown_or_malformed_function() {
    for bad in ["bogus(1px)", "blur()", "lens()", "backdrop-blur()"] {
        let (out, errors) = run(bad, &props::FILTER);
        assert!(out.is_err(), "bad={bad}");
        assert_eq!(errors.len(), 1, "bad={bad} must report exactly one error");
    }
}

// ---------------------------------------------------------------------------
// G42 — box-shadow 糖
// ---------------------------------------------------------------------------

#[test]
fn box_shadow_sugar_maps_to_drop_shadow_filter() {
    let got = filters(&chain("0 4px 8px #00000080").unwrap());
    assert_eq!(
        got,
        vec![Filter::DropShadow {
            color: Color::rgba(0.0, 0.0, 0.0, 128.0 / 255.0),
            offset: Point::new(0.0, 4.0),
            sigma: 8.0,
        }]
    );
}

#[test]
fn box_shadow_sugar_defaults_color_and_blur() {
    let got = filters(&chain("1px 2px").unwrap());
    assert_eq!(
        got,
        vec![Filter::DropShadow {
            color: Color::rgba(0.0, 0.0, 0.0, 0.4),
            offset: Point::new(1.0, 2.0),
            sigma: 0.0,
        }]
    );
}

#[test]
fn box_shadow_sugar_rejects_missing_offset() {
    let (out, errors) = run("4px", &props::FILTER);
    assert!(out.is_err());
    assert_eq!(errors.len(), 1);
}

// A dedicated key named "BoxShadow" (if the integrator adds one) is claimed by name.
static BOX_SHADOW_KEY: PropertyKey = PropertyKey::new("BoxShadow", PropertyValue::float(0.0));

#[test]
fn box_shadow_dedicated_key_is_claimed_by_name() {
    let (out, errors) = run("0 4px 8px #00000080", &BOX_SHADOW_KEY);
    assert!(out.is_ok());
    assert!(errors.is_empty());
    assert_eq!(
        filters(&out.unwrap()),
        vec![Filter::DropShadow {
            color: Color::rgba(0.0, 0.0, 0.0, 128.0 / 255.0),
            offset: Point::new(0.0, 4.0),
            sigma: 8.0,
        }]
    );
}

// ---------------------------------------------------------------------------
// A8 — trailing garbage / unregistered syntax
// ---------------------------------------------------------------------------

/// A8 gate：函数链之后出现未注册的 motion-* / state-selector 裸 token 时必须
/// 报错。旧实现把它们当成链尾直接 break，语法静默通过但没人消费。
#[test]
fn filter_chain_rejects_trailing_unregistered_syntax() {
    for bad in [
        "blur(2px) motion-enter",
        "blur(2px) state-selected",
        "blur(2px) :hovered",
        "motion-enter",
    ] {
        let (out, errors) = run(bad, &props::FILTER);
        assert!(out.is_err(), "unregistered syntax '{bad}' must be rejected");
        assert_eq!(errors.len(), 1, "'{bad}' must report exactly one error");
    }
    // 合法的链仍要逐字节通过（门禁不能靠「一律报错」取巧）。
    let (out, errors) = run("blur(2px) drop-shadow(0 4px 6px #00000080)", &props::FILTER);
    assert!(out.is_ok());
    assert!(errors.is_empty());
}

// ---------------------------------------------------------------------------
// G44 — text-shadow @token
// ---------------------------------------------------------------------------

#[test]
fn text_shadow_accepts_token_color() {
    let (out, errors) = run("0 2px 4px @accent_fill", &props::TEXT_SHADOW);
    assert!(out.is_ok());
    assert!(errors.is_empty());
    let got = out
        .unwrap()
        .get::<TextShadowToken>()
        .expect("@token color must be carried as TextShadowToken");
    assert_eq!(got.offset, Point::new(0.0, 2.0));
    assert_eq!(got.blur_sigma, 4.0);
    assert_eq!(&*got.color_token, "accent_fill");
}

#[test]
fn text_shadow_keeps_hex_color_behavior() {
    let (out, errors) = run("2px 3px 1px #00000080", &props::TEXT_SHADOW);
    assert!(out.is_ok());
    assert!(errors.is_empty());
    let got = out.unwrap().get::<TextShadow>().unwrap();
    assert_eq!(
        got,
        TextShadow {
            color: Color::rgba(0.0, 0.0, 0.0, 128.0 / 255.0),
            offset: Point::new(2.0, 3.0),
            blur_sigma: 1.0,
        }
    );
}

#[test]
fn text_shadow_accepts_transparent_and_defaults() {
    let out = run("1px 1px 0 transparent", &props::TEXT_SHADOW).0.unwrap();
    assert_eq!(
        out.get::<TextShadow>().unwrap().color,
        Color::rgba(0.0, 0.0, 0.0, 0.0)
    );
    let out = run("1px 1px 0", &props::TEXT_SHADOW).0.unwrap();
    assert_eq!(
        out.get::<TextShadow>().unwrap().color,
        Color::rgba(0.0, 0.0, 0.0, 0.5)
    );
}

#[test]
fn text_shadow_reports_bad_numbers() {
    let (out, errors) = run("nope 2px 4px #000", &props::TEXT_SHADOW);
    assert!(out.is_err());
    assert_eq!(errors.len(), 1);
}

// ---------------------------------------------------------------------------
// contract — None means "not my key"
// ---------------------------------------------------------------------------

#[test]
fn parse_filter_ext_returns_none_for_foreign_keys() {
    let input = "1";
    let mut p = test_parser("t.zstyle", input);
    let mut source = ParserInput::new(input);
    let mut parser = Parser::new(&mut source);
    let out = parse_filter_ext(&mut parser, &mut p, 1, &props::WIDTH);
    assert!(out.is_none());
    assert!(p.errors.is_empty());
}
