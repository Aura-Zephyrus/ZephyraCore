//! Parser tests for extended selectors (`state_selector_tests`).
//!
//! Wired by the integrator with `#[cfg(test)] mod state_selector_tests;` in
//! `zstyle-compile/src/lib.rs`. Every test is pure syntax/AST — no core state,
//! no renderer.

use cssparser::{Parser, ParserInput};
use zephyra_core::id::NodeTag;
use zephyra_style::state::{
    EasingName, MotionIterations, MotionPreset, MotionSpec, Nth, StateFlags, StructuralState,
};

use crate::selector_ext::{
    apply_motion_declaration, parse_at_rule_prelude, parse_duration_str, parse_easing_str,
    parse_iterations_str, parse_motion_preset_str, parse_nth_str, parse_selector_ast,
    AtRulePrelude, Combinator, ComplexSelector, MediaFeature, MediaValue, PseudoClass, SelectorAst,
    SelectorError, SelectorErrorKind,
};

fn parse(src: &str) -> Result<SelectorAst, SelectorError> {
    let mut source = ParserInput::new(src);
    let mut input = Parser::new(&mut source);
    parse_selector_ast(&mut input)
}

fn parse_ok(src: &str) -> SelectorAst {
    parse(src).unwrap_or_else(|e| panic!("expected '{src}' to parse, got {e:?}"))
}

fn parse_bad(src: &str) -> SelectorErrorKind {
    parse(src)
        .expect_err(&format!("expected '{src}' to fail"))
        .kind
}

fn parse_single(src: &str) -> ComplexSelector {
    let ast = parse_ok(src);
    assert_eq!(ast.list.len(), 1, "expected a single selector");
    ast.list.into_iter().next().unwrap()
}

// ---------------------------------------------------------------------------
// Selector forms
// ---------------------------------------------------------------------------

#[test]
fn parses_type_class_and_pseudo_state_forms() {
    let cases: &[(&str, Option<NodeTag>, &[&str], StateFlags)] = &[
        (
            "control.button:focused",
            Some(NodeTag::Control),
            &["button"],
            StateFlags::FOCUSED,
        ),
        (
            "box.card:hover",
            Some(NodeTag::Box),
            &["card"],
            StateFlags::HOVERED,
        ),
        (
            "control:disabled",
            Some(NodeTag::Control),
            &[],
            StateFlags::DISABLED,
        ),
        (".item:selected", None, &["item"], StateFlags::SELECTED),
        (
            "text.field:checked",
            Some(NodeTag::Text),
            &["field"],
            StateFlags::CHECKED,
        ),
        (
            "control.key:active",
            Some(NodeTag::Control),
            &["key"],
            StateFlags::PRESSED,
        ),
        (
            "control:focusable",
            Some(NodeTag::Control),
            &[],
            StateFlags::FOCUSABLE,
        ),
        (
            "control:activatable",
            Some(NodeTag::Control),
            &[],
            StateFlags::ACTIVATABLE,
        ),
    ];
    for (src, tag, names, flags) in cases {
        let c = parse_single(src);
        assert_eq!(c.head.tag, *tag, "{src}: tag");
        assert_eq!(c.head.names, *names, "{src}: classes");
        assert!(c.tail.is_empty(), "{src}: no combinators");
        assert_eq!(c.head.required_states(), *flags, "{src}: state bits");
    }
}

#[test]
fn accepts_css_aliases_for_focus_hover_and_active() {
    for (alias, canonical) in [
        (":focus", ":focused"),
        (":hover", ":hovered"),
        (":active", ":pressed"),
    ] {
        let a = parse_single(alias);
        let b = parse_single(canonical);
        assert_eq!(
            a.head.required_states(),
            b.head.required_states(),
            "{alias} and {canonical} must be the same bit"
        );
    }
}

#[test]
fn multiple_pseudo_states_on_one_compound_accumulate_bits() {
    let c = parse_single("control.button:focused:hover:disabled");
    assert_eq!(
        c.head.required_states(),
        StateFlags::FOCUSED | StateFlags::HOVERED | StateFlags::DISABLED
    );
    assert_eq!(c.head.pseudo.len(), 3);
}

#[test]
fn parses_descendant_and_child_combinators_with_structure() {
    let c = parse_single("box.card > text.title");
    assert_eq!(c.head.tag, Some(NodeTag::Box));
    assert_eq!(c.head.names, vec!["card"]);
    assert_eq!(c.tail.len(), 1);
    assert_eq!(c.tail[0].0, Combinator::Child);
    assert_eq!(c.tail[0].1.tag, Some(NodeTag::Text));
    assert_eq!(c.tail[0].1.names, vec!["title"]);

    let d = parse_single("box.card text");
    assert_eq!(d.tail.len(), 1);
    assert_eq!(d.tail[0].0, Combinator::Descendant);
    assert_eq!(d.tail[0].1.tag, Some(NodeTag::Text));
    assert!(d.tail[0].1.names.is_empty());

    // `A > B > C` keeps both child links in order.
    let chain = parse_single("box.a > control.b > text.c");
    assert_eq!(chain.tail.len(), 2);
    assert!(chain.tail.iter().all(|(k, _)| *k == Combinator::Child));
    assert_eq!(chain.tail[1].1.names, vec!["c"]);
}

#[test]
fn parses_mixed_combinator_chain() {
    let c = parse_single("box.a text.b > control.c");
    assert_eq!(
        c.tail.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
        vec![Combinator::Descendant, Combinator::Child]
    );
}

#[test]
fn parses_comma_grouped_selector_list() {
    let ast = parse_ok(".a, box.b:hover");
    assert_eq!(ast.list.len(), 2);
    assert_eq!(ast.list[0].head.names, vec!["a"]);
    assert_eq!(ast.list[1].head.required_states(), StateFlags::HOVERED);
}

// ---------------------------------------------------------------------------
// Pseudo-functions and structural states
// ---------------------------------------------------------------------------

#[test]
fn parses_not_is_and_where_functions() {
    let c = parse_single("control:not(:disabled)");
    assert_eq!(c.head.excluded_states(), StateFlags::DISABLED);
    assert_eq!(c.head.pseudo, vec![PseudoClass::Not(parse_ok(":disabled"))]);

    let is_ast = parse_single(":is(.a, .b)");
    assert_eq!(is_ast.head.pseudo.len(), 1);
    assert!(matches!(is_ast.head.pseudo[0], PseudoClass::Is(_)));

    let where_ast = parse_single(":where(box > text)");
    assert!(matches!(where_ast.head.pseudo[0], PseudoClass::Where(_)));
}

#[test]
fn parses_nth_child_and_other_structural_pseudos() {
    let c = parse_single("box:first-child");
    assert_eq!(
        c.head.structural_states(),
        vec![StructuralState::FirstChild]
    );

    let nth = parse_single("box:nth-child(2n+1)");
    assert_eq!(
        nth.head.structural_states(),
        vec![StructuralState::NthChild(Nth::AnPlusB(2, 1))]
    );

    let last = parse_single("box:nth-last-child(3)");
    assert_eq!(
        last.head.structural_states(),
        vec![StructuralState::NthLastChild(Nth::Index(3))]
    );
}

#[test]
fn parse_nth_str_handles_odd_even_literals_and_an_plus_b() {
    assert_eq!(parse_nth_str("odd").unwrap(), Nth::Odd);
    assert_eq!(parse_nth_str("even").unwrap(), Nth::Even);
    assert_eq!(parse_nth_str("3").unwrap(), Nth::Index(3));
    assert_eq!(parse_nth_str("n").unwrap(), Nth::AnPlusB(1, 0));
    assert_eq!(parse_nth_str("2n").unwrap(), Nth::AnPlusB(2, 0));
    assert_eq!(parse_nth_str("2n+1").unwrap(), Nth::AnPlusB(2, 1));
    assert_eq!(parse_nth_str("-n+3").unwrap(), Nth::AnPlusB(-1, 3));
    assert!(matches!(
        parse_nth_str("nonsense").unwrap_err().kind,
        SelectorErrorKind::BadNthExpression(_)
    ));
}

// ---------------------------------------------------------------------------
// Invalid selector syntax
// ---------------------------------------------------------------------------

#[test]
fn rejects_unknown_pseudo_class_and_pseudo_element() {
    assert!(matches!(
        parse_bad("box:wiggle"),
        SelectorErrorKind::UnknownPseudoClass(_)
    ));
    assert!(matches!(
        parse_bad("box::before"),
        SelectorErrorKind::PseudoElementNotSupported(_)
    ));
    assert!(matches!(
        parse_bad("box:not(:nope)"),
        SelectorErrorKind::UnknownPseudoClass(_)
    ));
}

#[test]
fn rejects_unknown_tag_and_bad_class_name() {
    assert!(matches!(
        parse_bad("widget.button"),
        SelectorErrorKind::UnknownTag(_)
    ));
    assert!(matches!(
        parse_bad("box."),
        SelectorErrorKind::BadClassName(_) | SelectorErrorKind::TokenError(_)
    ));
}

#[test]
fn rejects_sibling_combinator_and_missing_combinator() {
    assert!(matches!(
        parse_bad("box.a + text.b"),
        SelectorErrorKind::UnsupportedCombinator('+')
    ));
    assert!(matches!(
        parse_bad("box.a ~ text.b"),
        SelectorErrorKind::UnsupportedCombinator('~')
    ));
    assert!(matches!(
        parse_bad("boxtext"),
        SelectorErrorKind::UnknownTag(_)
    ));
}

// ---------------------------------------------------------------------------
// @media prelude
// ---------------------------------------------------------------------------

#[test]
fn parses_media_prelude_features_and_types() {
    let mut source = ParserInput::new("screen and (min-width: 600px) and (orientation: portrait)");
    let mut input = Parser::new(&mut source);
    let prelude = parse_at_rule_prelude("media", &mut input).unwrap();
    match prelude {
        AtRulePrelude::Media(q) => {
            assert_eq!(q.media_type.as_deref(), Some("screen"));
            assert_eq!(q.conditions.len(), 2);
            assert_eq!(q.conditions[0].feature, MediaFeature::MinWidth);
            assert_eq!(q.conditions[0].value, MediaValue::Length(600.0));
            assert_eq!(q.conditions[1].feature, MediaFeature::Orientation);
            assert_eq!(
                q.conditions[1].value,
                MediaValue::Keyword("portrait".to_string())
            );
        }
        other => panic!("expected a media prelude, got {other:?}"),
    }
}

#[test]
fn other_at_rules_are_reported_but_consumed() {
    let mut source = ParserInput::new("(min-width: 1px)");
    let mut input = Parser::new(&mut source);
    assert_eq!(
        parse_at_rule_prelude("supports", &mut input).unwrap(),
        AtRulePrelude::Other("supports".to_string())
    );
    let mut source = ParserInput::new("(bogus: 1px)");
    let mut input = Parser::new(&mut source);
    assert!(matches!(
        parse_at_rule_prelude("media", &mut input).unwrap_err().kind,
        SelectorErrorKind::UnknownMediaFeature(_)
    ));
}

// ---------------------------------------------------------------------------
// Native motion syntax
// ---------------------------------------------------------------------------

#[test]
fn parses_motion_presets_and_quantized_steps() {
    let enter = parse_motion_preset_str("enter").unwrap();
    assert_eq!(enter.preset, Some(MotionPreset::Enter));
    assert_eq!(
        enter.step, None,
        "bare preset leaves .enter-N to the driver"
    );
    assert_eq!(enter.step_class(), None);

    let stepped = parse_motion_preset_str("enter-3").unwrap();
    assert_eq!(stepped.step, Some(3));
    assert_eq!(stepped.step_class().as_deref(), Some("enter-3"));

    let exit = parse_motion_preset_str("exit-8").unwrap();
    assert_eq!(exit.preset, Some(MotionPreset::Exit));
    assert_eq!(exit.step_class().as_deref(), Some("exit-8"));
}

#[test]
fn rejects_unknown_motion_presets_and_out_of_range_steps() {
    assert!(matches!(
        parse_motion_preset_str("fade").unwrap_err().kind,
        SelectorErrorKind::UnknownMotionPreset(_)
    ));
    assert!(matches!(
        parse_motion_preset_str("enter-0").unwrap_err().kind,
        SelectorErrorKind::BadMotionStep(_)
    ));
    assert!(matches!(
        parse_motion_preset_str("enter-9").unwrap_err().kind,
        SelectorErrorKind::BadMotionStep(_)
    ));
}

#[test]
fn parses_motion_durations_easings_and_iterations() {
    assert_eq!(parse_duration_str("240ms").unwrap(), 240.0);
    assert_eq!(parse_duration_str("1.5s").unwrap(), 1500.0);
    assert_eq!(parse_duration_str("0ms").unwrap(), 0.0);
    assert!(matches!(
        parse_duration_str("240").unwrap_err().kind,
        SelectorErrorKind::BadTimeValue(_)
    ));
    assert!(matches!(
        parse_duration_str("-5ms").unwrap_err().kind,
        SelectorErrorKind::BadTimeValue(_)
    ));

    assert_eq!(parse_easing_str("ease-out").unwrap(), EasingName::EaseOut);
    assert!(matches!(
        parse_easing_str("bounce").unwrap_err().kind,
        SelectorErrorKind::UnknownEasing(_)
    ));

    assert_eq!(
        parse_iterations_str("infinite").unwrap(),
        MotionIterations::Infinite
    );
    assert_eq!(
        parse_iterations_str("3").unwrap(),
        MotionIterations::Count(3)
    );
    assert!(matches!(
        parse_iterations_str("0").unwrap_err().kind,
        SelectorErrorKind::BadIterationCount(_)
    ));
}

#[test]
fn motion_declarations_fold_into_one_spec() {
    let mut spec = MotionSpec::default();
    apply_motion_declaration(&mut spec, "motion", "enter-2").unwrap();
    apply_motion_declaration(&mut spec, "motion-duration", "240ms").unwrap();
    apply_motion_declaration(&mut spec, "motion-easing", "ease-out").unwrap();
    apply_motion_declaration(&mut spec, "motion-delay", "100ms").unwrap();
    apply_motion_declaration(&mut spec, "motion-iterations", "infinite").unwrap();

    assert_eq!(spec.step_class().as_deref(), Some("enter-2"));
    assert_eq!(spec.effective_duration_ms(), 240.0);
    assert_eq!(spec.delay_ms, Some(100.0));
    assert_eq!(spec.iterations, MotionIterations::Infinite);
    assert_eq!(spec.effective_easing(), EasingName::EaseOut.to_anim());
}
