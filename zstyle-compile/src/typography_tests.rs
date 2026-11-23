//! WP1 typography parser tests (English names, per the work-package contract).
//!
//! Wired by the integrator with one line in `lib.rs`:
//!
//! ```text
//! #[cfg(test)]
//! #[path = "typography_tests.rs"]
//! mod typography_tests;
//! ```
//!
//! The `value_ext_typography` module must be declared `pub(crate)` in
//! `value.rs` so these tests can name the value types it produces.

use std::sync::Arc;

use cssparser::{Parser, ParserInput};
use zephyra_core::core::Color;
use zephyra_core::property::PropertyValue;
use zephyra_core::text::{TextAlign, TextDecoration};

use crate::parse;
use crate::value::value_ext_typography as typography;
use crate::ParseResult;

/// Parse a stylesheet that must be error-free.
fn ok(css: &str) -> ParseResult {
    let result = parse("typography.zstyle", css);
    assert!(
        result.is_ok(),
        "expected zero errors, got {}:\n{}",
        result.errors.len(),
        result
            .errors
            .iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    );
    result
}

/// Parse a stylesheet that must produce at least one diagnostic.
fn bad(css: &str) -> String {
    let result = parse("typography.zstyle", css);
    assert!(!result.is_ok(), "expected an error, but it parsed: {css}");
    result
        .errors
        .iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The value of the first declaration in a one-rule stylesheet.
fn first_value(css: &str) -> PropertyValue {
    ok(css).sheet.rules()[0].declarations[0].value.clone()
}

/// The value of a named declaration (key identity is by `name()` here).
fn value_for(css: &str, key_name: &str) -> PropertyValue {
    ok(css).sheet.rules()[0]
        .declarations
        .iter()
        .find(|d| d.key.name() == key_name)
        .unwrap_or_else(|| panic!("missing declaration for {key_name}"))
        .value
        .clone()
}

/// Build a standalone `FontFamily` from a value string, for structured asserts.
fn family(css: &str) -> typography::FontFamily {
    let mut input = ParserInput::new(css);
    let mut parser = Parser::new(&mut input);
    typography::FontFamily::parse(&mut parser)
        .unwrap_or_else(|| panic!("FontFamily::parse failed for {css:?}"))
}

// ===========================================================================
//  G01 — font-family
// ===========================================================================

#[test]
fn font_family_accepts_quoted_names_with_commas_and_generic_fallback() {
    let css = "/* leading comma inside a quoted name is one name */";
    assert_eq!(
        family("\"Segoe UI, Regular\", Arial, sans-serif")
            .names
            .len(),
        2
    );

    let parsed = family("\"Segoe UI\", Arial, sans-serif");
    assert_eq!(
        parsed.names,
        vec!["Segoe UI".to_string(), "Arial".to_string()]
    );
    assert_eq!(parsed.generic, Some(typography::GenericFamily::SansSerif));
    assert_eq!(parsed.primary_name(), Some("Segoe UI"));
    assert_eq!(
        parsed.to_css_string(),
        "\"Segoe UI\", \"Arial\", sans-serif"
    );

    // Core consumes the primary name as a plain string (no quotes, no list).
    let stored = first_value("text { font-family: \"Segoe UI\", Arial, sans-serif; }");
    assert_eq!(stored.get::<Arc<str>>().as_deref(), Some("Segoe UI"));
    let _ = css;
}

#[test]
fn font_family_accepts_a_single_unquoted_name() {
    let parsed = family("Consolas");
    assert_eq!(parsed.names, vec!["Consolas".to_string()]);
    assert_eq!(parsed.generic, None);

    let stored = first_value("text { font-family: Consolas; }");
    assert_eq!(stored.get::<Arc<str>>().as_deref(), Some("Consolas"));
}

#[test]
fn font_family_generic_only_falls_back_to_the_generic_keyword() {
    let parsed = family("monospace");
    assert!(parsed.names.is_empty());
    assert_eq!(parsed.generic, Some(typography::GenericFamily::Monospace));
    assert_eq!(parsed.primary_name(), Some("monospace"));

    let stored = first_value("text { font-family: monospace; }");
    assert_eq!(stored.get::<Arc<str>>().as_deref(), Some("monospace"));
}

#[test]
fn font_family_none_stores_an_empty_string() {
    let stored = first_value("text { font-family: none; }");
    assert_eq!(stored.get::<Arc<str>>().as_deref(), Some(""));
}

#[test]
fn font_family_rejects_an_unquoted_multiword_name() {
    let err = bad("text { font-family: Segoe UI; }");
    assert!(!err.is_empty(), "bare `Segoe UI` must be quoted: {err}");
}

#[test]
fn font_family_rejects_a_non_name_token() {
    let err = bad("text { font-family: 12px; }");
    assert!(!err.is_empty(), "numbers are not font names: {err}");
}

// ===========================================================================
//  G02 — font-weight
// ===========================================================================

#[test]
fn font_weight_maps_all_keyword_aliases_to_numbers() {
    for (css, want) in [
        ("normal", 400.0),
        ("bold", 700.0),
        ("bolder", 700.0),
        ("lighter", 300.0),
    ] {
        let stored = first_value(&format!("text {{ font-weight: {css}; }}"));
        assert_eq!(stored.get::<f32>(), Some(want), "font-weight {css}");
    }
}

#[test]
fn font_weight_accepts_numeric_values_in_the_css_range() {
    for value in [1.0, 100.0, 400.0, 700.0, 900.0, 1000.0] {
        let stored = first_value(&format!("text {{ font-weight: {value}; }}"));
        assert_eq!(stored.get::<f32>(), Some(value), "font-weight {value}");
    }
    let stored = first_value("text { font-weight: 700px; }");
    assert_eq!(stored.get::<f32>(), Some(700.0));
}

#[test]
fn font_weight_rejects_out_of_range_and_unknown_values() {
    for value in ["0", "1001", "-100", "extra-bold", "#ff0000"] {
        let err = bad(&format!("text {{ font-weight: {value}; }}"));
        assert!(!err.is_empty(), "font-weight {value} must fail: {err}");
    }
}

// ===========================================================================
//  G03 / font-stretch / G13 — new font keys
// ===========================================================================

#[test]
fn font_style_parses_all_three_keywords() {
    for (css, want) in [
        ("normal", typography::FontStyle::Normal),
        ("italic", typography::FontStyle::Italic),
        ("oblique", typography::FontStyle::Oblique),
    ] {
        let stored = first_value(&format!("text {{ font-style: {css}; }}"));
        assert_eq!(
            stored.get::<typography::FontStyle>(),
            Some(want),
            "font-style {css}"
        );
    }
}

#[test]
fn font_style_rejects_unknown_keywords() {
    let err = bad("text { font-style: oblique 14deg; }");
    assert!(!err.is_empty(), "angle is not in the WP1 vocabulary: {err}");
    let err = bad("text { font-style: slanted; }");
    assert!(!err.is_empty(), "unknown keyword must fail: {err}");
}

#[test]
fn font_stretch_parses_keywords_and_percentages() {
    for (css, want) in [
        ("normal", typography::FontStretch::Normal),
        ("condensed", typography::FontStretch::Condensed),
        ("ultra-expanded", typography::FontStretch::UltraExpanded),
        ("85%", typography::FontStretch::Percentage(85)),
    ] {
        let stored = first_value(&format!("text {{ font-stretch: {css}; }}"));
        assert_eq!(
            stored.get::<typography::FontStretch>(),
            Some(want),
            "font-stretch {css}"
        );
    }
}

#[test]
fn font_stretch_rejects_bad_keywords_and_percentages() {
    for value in ["semi-condenced", "300%", "1.5"] {
        let err = bad(&format!("text {{ font-stretch: {value}; }}"));
        assert!(!err.is_empty(), "font-stretch {value} must fail: {err}");
    }
}

#[test]
fn font_optical_sizing_maps_on_off_and_auto_to_bool() {
    for (css, want) in [("on", true), ("auto", true), ("off", false)] {
        let stored = first_value(&format!("text {{ font-optical-sizing: {css}; }}"));
        assert_eq!(
            stored.get::<bool>(),
            Some(want),
            "font-optical-sizing {css}"
        );
    }
    assert!(!bad("text { font-optical-sizing: maybe; }").is_empty());
}

#[test]
fn font_size_adjust_parses_numbers_and_percentages() {
    let stored = first_value("text { font-size-adjust: 0.5; }");
    assert_eq!(stored.get::<f32>(), Some(0.5));
    let stored = first_value("text { font-size-adjust: 50%; }");
    assert_eq!(stored.get::<f32>(), Some(0.5));
    assert!(!bad("text { font-size-adjust: -1; }").is_empty());
}

// ===========================================================================
//  G04 / G05 — aliases to existing structured keys
// ===========================================================================

#[test]
fn font_variation_settings_alias_parses_axis_pairs() {
    let stored = first_value("text { font-variation-settings: wght=700 wdth=85; }");
    assert_eq!(
        stored.get::<Vec<([u8; 4], f32)>>(),
        Some(vec![(*b"wght", 700.0), (*b"wdth", 85.0)])
    );

    // The canonical spelling produces exactly the same value and key.
    let canonical = first_value("text { text-variations: wght=700 wdth=85; }");
    assert_eq!(stored, canonical);
}

#[test]
fn font_feature_settings_alias_accepts_on_off_and_unquoted_tags() {
    let stored = first_value("text { font-feature-settings: tnum=1, ss01 on, liga off; }");
    assert_eq!(
        stored.get::<Vec<(u32, u32)>>(),
        Some(vec![
            (u32::from_be_bytes(*b"tnum"), 1),
            (u32::from_be_bytes(*b"ss01"), 1),
            (u32::from_be_bytes(*b"liga"), 0),
        ])
    );
}

#[test]
fn font_feature_settings_alias_accepts_quoted_tags() {
    let stored = first_value("text { font-feature-settings: \"tnum\" 1; }");
    assert_eq!(
        stored.get::<Vec<(u32, u32)>>(),
        Some(vec![(u32::from_be_bytes(*b"tnum"), 1)])
    );
}

#[test]
fn variation_and_feature_aliases_reject_malformed_tags() {
    assert!(!bad("text { font-variation-settings: wght; }").is_empty());
    assert!(!bad("text { font-variation-settings: toolong=1; }").is_empty());
    assert!(!bad("text { font-feature-settings: tnum=maybe; }").is_empty());
}

// ===========================================================================
//  CSS aliases for existing numeric keys
// ===========================================================================

#[test]
fn line_height_alias_accepts_normal_number_length_and_percentage() {
    let stored = first_value("text { line-height: normal; }");
    assert!(stored.get::<f32>().map(f32::is_nan).unwrap_or(false));

    for (css, want) in [("1.5", 1.5), ("24px", 24.0), ("150%", 1.5)] {
        let stored = first_value(&format!("text {{ line-height: {css}; }}"));
        assert_eq!(stored.get::<f32>(), Some(want), "line-height {css}");
    }
    assert!(!bad("text { line-height: loose; }").is_empty());
}

#[test]
fn letter_spacing_and_word_spacing_aliases_accept_normal_and_lengths() {
    for prop in ["letter-spacing", "word-spacing"] {
        let stored = first_value(&format!("text {{ {prop}: normal; }}"));
        assert!(
            stored.get::<f32>().map(f32::is_nan).unwrap_or(false),
            "{prop}: normal"
        );
        let stored = first_value(&format!("text {{ {prop}: 2px; }}"));
        assert_eq!(stored.get::<f32>(), Some(2.0), "{prop}: 2px");
        let stored = first_value(&format!("text {{ {prop}: -1px; }}"));
        assert_eq!(stored.get::<f32>(), Some(-1.0), "{prop}: -1px");
        assert!(!bad(&format!("text {{ {prop}: wide; }}")).is_empty());
    }
}

// ===========================================================================
//  G06–G11 — structured / numeric renderer-pending keys
// ===========================================================================

#[test]
fn text_transform_parses_all_four_keywords() {
    for (css, want) in [
        ("none", typography::TextTransform::None),
        ("capitalize", typography::TextTransform::Capitalize),
        ("uppercase", typography::TextTransform::Uppercase),
        ("lowercase", typography::TextTransform::Lowercase),
    ] {
        let stored = first_value(&format!("text {{ text-transform: {css}; }}"));
        assert_eq!(
            stored.get::<typography::TextTransform>(),
            Some(want),
            "text-transform {css}"
        );
    }
    assert!(!bad("text { text-transform: titlecase; }").is_empty());
}

#[test]
fn white_space_parses_all_supported_modes() {
    for (css, want) in [
        ("normal", typography::WhiteSpace::Normal),
        ("nowrap", typography::WhiteSpace::Nowrap),
        ("pre", typography::WhiteSpace::Pre),
        ("pre-wrap", typography::WhiteSpace::PreWrap),
        ("pre-line", typography::WhiteSpace::PreLine),
        ("break-spaces", typography::WhiteSpace::BreakSpaces),
    ] {
        let stored = first_value(&format!("text {{ white-space: {css}; }}"));
        assert_eq!(
            stored.get::<typography::WhiteSpace>(),
            Some(want),
            "white-space {css}"
        );
    }
    assert!(!bad("text { white-space: collapse; }").is_empty());
}

#[test]
fn text_indent_parses_positive_negative_and_percentage_lengths() {
    for (css, want) in [("24px", 24.0), ("-8px", -8.0), ("5%", 0.05)] {
        let stored = first_value(&format!("text {{ text-indent: {css}; }}"));
        assert_eq!(stored.get::<f32>(), Some(want), "text-indent {css}");
    }
    assert!(!bad("text { text-indent: hanging; }").is_empty());
}

#[test]
fn text_stroke_parses_length_and_hex_color() {
    let stored = first_value("text { text-stroke: 1px #ff000080; }");
    assert_eq!(
        stored.get::<typography::TextStroke>(),
        Some(typography::TextStroke {
            width: 1.0,
            color: typography::ColorOrToken::Color(Color::rgba(1.0, 0.0, 0.0, 128.0 / 255.0)),
        })
    );
}

#[test]
fn text_stroke_accepts_theme_token_color_and_none() {
    let stored = first_value("text { text-stroke: 2px @accent_fill; }");
    assert_eq!(
        stored.get::<typography::TextStroke>(),
        Some(typography::TextStroke {
            width: 2.0,
            color: typography::ColorOrToken::Token("accent_fill".to_string()),
        })
    );
    let stored = first_value("text { text-stroke: none; }");
    assert_eq!(
        stored.get::<typography::TextStroke>(),
        Some(typography::TextStroke {
            width: 0.0,
            color: typography::ColorOrToken::transparent(),
        })
    );
}

#[test]
fn text_stroke_rejects_bad_width_and_color() {
    assert!(!bad("text { text-stroke: -1px #000; }").is_empty());
    assert!(!bad("text { text-stroke: 1px red; }").is_empty());
    assert!(!bad("text { text-stroke: thick #000; }").is_empty());
}

#[test]
fn text_emphasis_parses_style_mark_and_color_in_any_order() {
    let want = Some(typography::TextEmphasis {
        enabled: true,
        style: Some(typography::EmphasisStyle::Filled),
        mark: Some(typography::EmphasisMark::Circle),
        color: typography::ColorOrToken::Token("accent_fill".to_string()),
    });
    let stored = first_value("text { text-emphasis: filled circle @accent_fill; }");
    assert_eq!(stored.get::<typography::TextEmphasis>(), want);
    let stored = first_value("text { text-emphasis: @accent_fill circle filled; }");
    assert_eq!(stored.get::<typography::TextEmphasis>(), want);
}

#[test]
fn text_emphasis_parses_none_and_rejects_unknown_keywords() {
    let stored = first_value("text { text-emphasis: none; }");
    assert_eq!(
        stored.get::<typography::TextEmphasis>(),
        Some(typography::TextEmphasis::none())
    );
    assert!(!bad("text { text-emphasis: sparkle circle; }").is_empty());
}

#[test]
fn tab_size_parses_integer_length_and_normal() {
    let stored = first_value("text { tab-size: 4; }");
    assert_eq!(stored.get::<f32>(), Some(4.0));
    let stored = first_value("text { tab-size: 8px; }");
    assert_eq!(stored.get::<f32>(), Some(8.0));
    let stored = first_value("text { tab-size: normal; }");
    assert!(stored.get::<f32>().map(f32::is_nan).unwrap_or(false));
    assert!(!bad("text { tab-size: -2; }").is_empty());
}

// ===========================================================================
//  G12 / text-align-last
// ===========================================================================

#[test]
fn text_decoration_line_accepts_css_line_through_and_multiple_lines() {
    let stored = first_value("text { text-decoration-line: underline line-through; }");
    assert_eq!(
        stored.get::<TextDecoration>(),
        Some(TextDecoration {
            underline: true,
            strikethrough: true,
            ..Default::default()
        })
    );
    // Canonical zstyle spelling is unchanged.
    let stored = first_value("text { text-decoration: underline strikethrough; }");
    assert_eq!(
        stored.get::<TextDecoration>(),
        Some(TextDecoration {
            underline: true,
            strikethrough: true,
            ..Default::default()
        })
    );
    assert!(!bad("text { text-decoration-line: blink; }").is_empty());
}

#[test]
fn text_decoration_color_accepts_hex_token_and_transparent() {
    let stored = first_value("text { text-decoration-color: #ff000080; }");
    assert_eq!(
        stored.get::<Color>(),
        Some(Color::rgba(1.0, 0.0, 0.0, 128.0 / 255.0))
    );
    let stored = first_value("text { text-decoration-color: @accent_fill; }");
    assert_eq!(stored.resource_key(), Some("accent_fill"));
    let stored = first_value("text { text-decoration-color: transparent; }");
    assert_eq!(stored.get::<Color>(), Some(Color::rgba(0.0, 0.0, 0.0, 0.0)));
    assert!(!bad("text { text-decoration-color: red; }").is_empty());
}

#[test]
fn text_align_last_parses_keywords_and_auto() {
    for (css, want) in [
        ("auto", None),
        ("left", Some(TextAlign::Left)),
        ("center", Some(TextAlign::Center)),
        ("right", Some(TextAlign::Right)),
        ("justify", Some(TextAlign::Justify)),
    ] {
        let stored = first_value(&format!("text {{ text-align-last: {css}; }}"));
        assert_eq!(
            stored.get::<Option<TextAlign>>(),
            Some(want),
            "text-align-last {css}"
        );
    }
    assert!(!bad("text { text-align-last: start; }").is_empty());
}

// ===========================================================================
//  Contract-level checks
// ===========================================================================

#[test]
fn typography_keywords_remain_key_scoped() {
    // The same word is not legal on an unrelated numeric property.
    assert!(!bad("box { width: bold; }").is_empty());
    assert!(!bad("box { padding: uppercase; }").is_empty());
}

#[test]
fn typography_values_survive_multiple_declarations_in_one_rule() {
    let result = ok(concat!(
        "text { ",
        "font-family: \"Segoe UI\", sans-serif; ",
        "font-weight: bold; ",
        "text-transform: uppercase; ",
        "text-stroke: 1px @accent_fill; ",
        "}"
    ));
    let decls = &result.sheet.rules()[0].declarations;
    assert_eq!(decls.len(), 4, "every new declaration must survive");
    assert_eq!(decls[0].key.name(), "Font.Family");
    assert_eq!(decls[1].key.name(), "Font.Weight");
    assert_eq!(decls[2].key.name(), "Text.Transform");
    assert_eq!(decls[3].key.name(), "Text.Stroke");
}

#[test]
fn aliases_point_at_the_canonical_keys() {
    assert_eq!(
        value_for(
            "text { font-variation-settings: wght=700; }",
            "Text.Variations"
        ),
        value_for("text { text-variations: wght=700; }", "Text.Variations")
    );
    assert_eq!(
        value_for("text { font-feature-settings: tnum=1; }", "Font.Features"),
        value_for("text { font-features: tnum=1; }", "Font.Features")
    );
}
