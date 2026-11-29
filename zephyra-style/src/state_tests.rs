//! Representation tests for pseudo-state selectors and motion (`state_tests`).
//!
//! Wired by the integrator with `#[cfg(test)] mod state_tests;` in
//! `zephyra-style/src/lib.rs`. Pure data/matching tests — no parser, no tree,
//! no renderer.

use zephyra_core::id::NodeTag;

use crate::anim::{Easing, ENTER_MS, MS_167, STEPS};
use crate::ir::Selector;
use crate::state::{
    all_state_names, canonical_state_name, state_from_name, structural_from_name, EasingName,
    MotionIterations, MotionPreset, MotionSpec, Nth, StateFlags, StateSelector, StructuralState,
    TreeContext,
};

#[test]
fn state_flags_are_distinct_bits_and_support_set_operations() {
    let focused = StateFlags::FOCUSED;
    let disabled = StateFlags::DISABLED;
    assert_ne!(focused.bits(), disabled.bits());
    assert_eq!(focused.count(), 1);
    assert_eq!((focused | disabled).count(), 2);
    assert!((focused | disabled).contains(focused));
    assert!(!focused.contains(disabled));
    assert!(focused.intersects(focused));
    assert!(!focused.intersects(disabled));

    let mut set = StateFlags::EMPTY;
    assert!(set.is_empty());
    set.insert(focused);
    set.insert(disabled);
    assert_eq!(set, focused | disabled);
    set.remove(focused);
    assert_eq!(set, disabled);

    // Unknown bits are truncated to the understood mask.
    assert_eq!(
        StateFlags::from_bits_truncate(0xFFFF).bits(),
        StateFlags::ALL.bits()
    );
}

#[test]
fn state_name_lookup_is_alias_consistent_and_fails_loudly() {
    assert_eq!(state_from_name("focused"), Some(StateFlags::FOCUSED));
    assert_eq!(state_from_name("focus"), Some(StateFlags::FOCUSED));
    assert_eq!(state_from_name("hover"), Some(StateFlags::HOVERED));
    assert_eq!(state_from_name("hovered"), Some(StateFlags::HOVERED));
    assert_eq!(state_from_name("active"), Some(StateFlags::PRESSED));
    assert_eq!(state_from_name("pressed"), Some(StateFlags::PRESSED));
    assert_eq!(state_from_name("disabled"), Some(StateFlags::DISABLED));
    assert_eq!(state_from_name("selected"), Some(StateFlags::SELECTED));
    assert_eq!(state_from_name("checked"), Some(StateFlags::CHECKED));
    assert_eq!(state_from_name("focusable"), Some(StateFlags::FOCUSABLE));
    assert_eq!(
        state_from_name("activatable"),
        Some(StateFlags::ACTIVATABLE)
    );
    assert_eq!(state_from_name("wiggle"), None);

    // Every advertised name must actually resolve (no dead hints).
    for name in all_state_names() {
        assert!(state_from_name(name).is_some(), "dead hint: {name}");
    }
    assert_eq!(canonical_state_name(StateFlags::FOCUSED), Some("focused"));
    assert_eq!(canonical_state_name(StateFlags::HOVERED), Some("hover"));
    assert_eq!(canonical_state_name(StateFlags::EMPTY), None);
}

#[test]
fn nth_matches_odd_even_literals_and_an_plus_b() {
    assert!(Nth::Odd.matches(1));
    assert!(!Nth::Odd.matches(2));
    assert!(Nth::Even.matches(2));
    assert!(!Nth::Even.matches(3));
    assert!(Nth::Index(3).matches(3));
    assert!(!Nth::Index(3).matches(2));
    assert!(Nth::AnPlusB(2, 1).matches(1));
    assert!(Nth::AnPlusB(2, 1).matches(3));
    assert!(!Nth::AnPlusB(2, 1).matches(2));
    assert!(Nth::AnPlusB(-1, 3).matches(3));
    assert!(Nth::AnPlusB(-1, 3).matches(2));
    assert!(!Nth::AnPlusB(-1, 3).matches(4));
}

#[test]
fn structural_states_use_tree_context() {
    let first = TreeContext { index: 0, count: 3 };
    let middle = TreeContext { index: 1, count: 3 };
    let last = TreeContext { index: 2, count: 3 };
    let only = TreeContext { index: 0, count: 1 };

    assert!(first.matches_structural(&StructuralState::FirstChild));
    assert!(last.matches_structural(&StructuralState::LastChild));
    assert!(only.matches_structural(&StructuralState::OnlyChild));
    assert!(!middle.matches_structural(&StructuralState::FirstChild));
    assert!(!middle.matches_structural(&StructuralState::LastChild));
    assert!(!first.matches_structural(&StructuralState::OnlyChild));

    assert!(middle.matches_structural(&StructuralState::NthChild(Nth::Index(2))));
    assert!(last.matches_structural(&StructuralState::NthLastChild(Nth::Index(1))));
    assert_eq!(first.position(), 1);

    assert_eq!(
        structural_from_name("first-child"),
        Some(StructuralState::FirstChild)
    );
    assert_eq!(
        structural_from_name("only-child"),
        Some(StructuralState::OnlyChild)
    );
    assert_eq!(
        structural_from_name("nth-child"),
        None,
        "function form handled by the parser"
    );
}

#[test]
fn state_selector_matches_base_tag_names_states_and_structure() {
    let base = Selector {
        tag: Some(NodeTag::Control),
        names: vec!["button"],
    };
    let mut rule = StateSelector::new(base.clone());
    rule.require = StateFlags::FOCUSED;
    rule.exclude = StateFlags::DISABLED;
    rule.structural = vec![StructuralState::FirstChild];

    let ctx = TreeContext { index: 0, count: 2 };
    assert!(rule.matches(
        NodeTag::Control,
        &["button"],
        StateFlags::FOCUSED | StateFlags::HOVERED,
        ctx
    ));
    assert!(
        !rule.matches(NodeTag::Control, &["button"], StateFlags::HOVERED, ctx),
        "required bit missing"
    );
    assert!(
        !rule.matches(
            NodeTag::Control,
            &["button"],
            StateFlags::FOCUSED | StateFlags::DISABLED,
            ctx
        ),
        "excluded bit present"
    );
    assert!(
        !rule.matches(NodeTag::Control, &["other"], StateFlags::FOCUSED, ctx),
        "class name mismatch"
    );
    assert!(
        !rule.matches(NodeTag::Box, &["button"], StateFlags::FOCUSED, ctx),
        "type mismatch"
    );
    assert!(
        !rule.matches(
            NodeTag::Control,
            &["button"],
            StateFlags::FOCUSED,
            TreeContext { index: 1, count: 2 }
        ),
        "structural mismatch"
    );

    // A state-free rule matches via the simple overload.
    let plain = StateSelector::new(base);
    assert!(plain.matches_simple(NodeTag::Control, &["button"], StateFlags::EMPTY));
}

#[test]
fn state_selector_specificity_counts_classes_and_states() {
    let base = Selector {
        tag: Some(NodeTag::Control),
        names: vec!["button", "primary"],
    };
    let mut rule = StateSelector::new(base);
    assert_eq!(rule.specificity(), 2, "base specificity is class count");
    rule.require = StateFlags::FOCUSED | StateFlags::HOVERED;
    rule.exclude = StateFlags::DISABLED;
    rule.structural = vec![StructuralState::FirstChild];
    assert_eq!(
        rule.specificity(),
        6,
        "2 classes + 2 required + 1 excluded + 1 structural"
    );
}

#[test]
fn state_selector_not_class_exclusion_uses_borrowed_matcher() {
    let base = Selector {
        tag: Some(NodeTag::Control),
        names: vec!["button"],
    };
    let rule = StateSelector::new(base.clone()).with_excluded_names(vec!["danger", "muted"]);
    let ctx = TreeContext::NONE;

    assert!(rule.matches(NodeTag::Control, &["button"], StateFlags::EMPTY, ctx));
    assert!(
        !rule.matches(
            NodeTag::Control,
            &["button", "danger"],
            StateFlags::EMPTY,
            ctx
        ),
        "任一排除名出现即不命中"
    );
    assert!(!rule.matches(
        NodeTag::Control,
        &["button", "muted"],
        StateFlags::EMPTY,
        ctx
    ));
    assert_eq!(rule.specificity(), 3, ":not(.x) 按分类名权重计");

    // 借用版全语义；旧四参数入口不带排除名，行为保持不变。
    assert!(!StateSelector::matches_ref_with_names(
        &base,
        StateFlags::EMPTY,
        StateFlags::EMPTY,
        &[],
        &["danger"],
        NodeTag::Control,
        &["button", "danger"],
        StateFlags::EMPTY,
        ctx,
    ));
    assert!(StateSelector::matches_ref(
        &base,
        StateFlags::EMPTY,
        StateFlags::EMPTY,
        &[],
        NodeTag::Control,
        &["button", "danger"],
        StateFlags::EMPTY,
        ctx,
    ));
}

#[test]
fn motion_presets_carry_official_defaults() {
    assert_eq!(MotionPreset::from_name("enter"), Some(MotionPreset::Enter));
    assert_eq!(MotionPreset::from_name("exit"), Some(MotionPreset::Exit));
    assert_eq!(MotionPreset::from_name("fade"), None);
    assert_eq!(MotionPreset::Enter.default_duration_ms(), ENTER_MS);
    assert_eq!(MotionPreset::Exit.default_duration_ms(), MS_167);
    assert_eq!(MotionPreset::Enter.default_easing(), Easing::Direct);
    assert_eq!(MotionPreset::Exit.default_easing(), Easing::SoftExit);
}

#[test]
fn easing_keywords_map_onto_official_tiers() {
    assert_eq!(EasingName::from_name("linear"), Some(EasingName::Linear));
    assert_eq!(EasingName::from_name("ease-out"), Some(EasingName::EaseOut));
    assert_eq!(EasingName::from_name("ease"), Some(EasingName::Ease));
    assert_eq!(EasingName::from_name("ease-in"), Some(EasingName::EaseIn));
    assert_eq!(
        EasingName::from_name("ease-in-out"),
        Some(EasingName::EaseInOut)
    );
    assert_eq!(EasingName::from_name("bounce"), None);
    assert_eq!(EasingName::Linear.to_anim(), Easing::Linear);
    assert_eq!(EasingName::EaseOut.to_anim(), Easing::Direct);
    assert_eq!(EasingName::EaseIn.to_anim(), Easing::SoftExit);
    assert_eq!(EasingName::ALL.len(), 5);
}

#[test]
fn motion_spec_resolves_effective_values_and_step_classes() {
    let bare = MotionSpec {
        preset: Some(MotionPreset::Enter),
        ..MotionSpec::default()
    };
    assert_eq!(bare.effective_duration_ms(), ENTER_MS);
    assert_eq!(bare.effective_easing(), Easing::Direct);
    assert_eq!(
        bare.step_class(),
        None,
        "no explicit step: driver owns .enter-N"
    );

    let tuned = MotionSpec {
        preset: Some(MotionPreset::Enter),
        step: Some(3),
        duration_ms: Some(240.0),
        easing: Some(EasingName::EaseOut),
        delay_ms: Some(100.0),
        iterations: MotionIterations::Infinite,
    };
    assert_eq!(tuned.step_class().as_deref(), Some("enter-3"));
    assert_eq!(tuned.effective_duration_ms(), 240.0);
    assert_eq!(tuned.effective_easing(), Easing::Direct); // ease-out ≈ Direct tier

    // Invalid override falls back to the official default, never to NaN.
    let bad_duration = MotionSpec {
        duration_ms: Some(f32::NAN),
        ..MotionSpec::default()
    };
    assert_eq!(bad_duration.effective_duration_ms(), ENTER_MS);

    // Step out of the quantized range yields no class.
    let bad_step = MotionSpec {
        preset: Some(MotionPreset::Exit),
        step: Some(STEPS + 1),
        ..MotionSpec::default()
    };
    assert_eq!(bad_step.step_class(), None);

    assert_eq!(MotionIterations::default(), MotionIterations::Count(1));
}
