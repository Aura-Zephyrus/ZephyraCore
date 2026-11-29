//! 缓存路径 vs 全量重建：逐字段 / 逐命令 parity。

use crate::context::Context;
use crate::core::Color;
use crate::diff::diff;
use crate::element::Element;
use crate::frame::{FrameOutcome, RenderFrame};
use crate::id::{DomId, NodeTag};
use crate::node::{clear_dirty, recompute_layout_descendants, Node, NodeCacheSlot};
use crate::paint::DisplayList;
use crate::property::PropertyValue;
use crate::props;
use crate::theme::Theme;

use super::{field_snapshot, laid_out_display_list, stress_element, wp_a_fixture_is_intact};

/// Test-local string leak: element keys must be `'static`, and the whole test
/// module already uses this pattern (see `super::leak`).
fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// A deterministic 130-leaf page whose per-frame volatile input is
/// `ANIMATION_PROGRESS`; `BACKGROUND` is the painted proxy derived from that
/// phase, so a frozen animation input produces a visibly frozen DisplayList.
fn animation_page(phase: f32) -> Element {
    let groups: Vec<Element> = (0..13)
        .map(|g| {
            let children: Vec<Element> = (0..10)
                .map(|j| {
                    let i = g * 10 + j;
                    let mut leaf = Element::new(NodeTag::Box)
                        .with_key(leak(format!("anim-n{i}")))
                        .with(&props::WIDTH, PropertyValue::float(9.0))
                        .with(&props::HEIGHT, PropertyValue::float(7.0));
                    if i % 7 == 0 {
                        leaf = leaf
                            .with(&props::ANIMATION_PROGRESS, PropertyValue::float(phase))
                            .with(
                                &props::BACKGROUND,
                                PropertyValue::color(Color::rgb(phase, 1.0 - phase, 0.25)),
                            );
                    } else {
                        leaf = leaf.with(
                            &props::BACKGROUND,
                            PropertyValue::color(Color::rgb(0.2, 0.3, 0.4)),
                        );
                    }
                    leaf
                })
                .collect();
            Element::new(NodeTag::Box)
                .with_key(leak(format!("anim-g{g}")))
                .with_children(children)
        })
        .collect();
    Element::new(NodeTag::Box)
        .with_key("anim-root")
        .with_dom_id(DomId::root(31))
        .with_children(groups)
}

fn seed_all_caches(node: &mut Node) {
    let epoch = node.epoch();
    let slot = node
        .cache_slot_mut()
        .get_or_insert_with(|| NodeCacheSlot::new(epoch));
    slot.payload = Some(Box::new(epoch));
    for c in node.children_mut() {
        seed_all_caches(c);
    }
}

#[test]
fn cached_and_uncached_trees_are_field_identical_over_60_frames() {
    let tree = stress_element(13); // 130 叶子：60 帧 × 两路仍可承受
    let mut cached = Node::from_element(&tree);
    let mut uncached = Node::from_element(&tree);
    seed_all_caches(&mut cached);

    for frame in 0..60u32 {
        // 缓存路径：diff + `set_volatile_prop`（带失效）。
        let _ = diff(&mut cached, &tree);
        // 全量路径：同一个保留树、同一串易变输入，但直接写 Local 层（无失效）。
        let value = frame % 3 == 0;
        for (root, cached_path) in [(&mut cached, true), (&mut uncached, false)] {
            let group = &mut root.children_mut()[frame as usize % 13];
            let leaf = &mut group.children_mut()[frame as usize % 10];
            if cached_path {
                leaf.set_volatile_prop(&props::PRESSED, PropertyValue::bool(value));
            } else {
                let _ = leaf
                    .props_mut()
                    .set_local(&props::PRESSED, PropertyValue::bool(value));
            }
        }
        // 两条路径都走同样的帧末清脏生命周期，快照只比较真实状态字段
        // （cache_slot / epoch 是缓存路径允许不同的地方，按契约排除）。
        for root in [&mut cached, &mut uncached] {
            recompute_layout_descendants(root);
            crate::node::clear_dirty(root);
        }
        let mut a = String::new();
        let mut b = String::new();
        field_snapshot(&cached, &mut a);
        field_snapshot(&uncached, &mut b);
        assert_eq!(a, b, "frame {frame}: 缓存路径与全量求值逐字段不等");
    }
}

#[test]
fn noop_frame_display_list_is_byte_identical_to_a_fresh_tree() {
    wp_a_fixture_is_intact();
    let tree = stress_element(130); // WP-A 同形 1300 叶子，放大到真实规模
    let mut cached = Node::from_element(&tree);

    let first = laid_out_display_list(&mut cached);
    let stats = diff(&mut cached, &tree);
    assert!(stats.is_noop(), "重复同一棵声明树必须是 no-op 帧");
    let second = laid_out_display_list(&mut cached);
    assert!(diff(&mut cached, &tree).is_noop(), "第二个 no-op 帧");
    let third = laid_out_display_list(&mut cached);

    let mut fresh = Node::from_element(&tree);
    let uncached = laid_out_display_list(&mut fresh);

    assert_eq!(first, second, "no-op 帧改变了 DisplayList");
    assert_eq!(second, third, "连续两个 no-op 帧的 DisplayList 不一致");
    assert_eq!(second, uncached, "缓存树与全量重建树的 DisplayList 不一致");
    let quads = first.iter().count();
    assert!(quads > 1000, "规模太小，parity 断言没有意义: {quads}");
}

/// #8: a real ANIMATION-progress oracle over 60 frames. The retained tree is
/// driven through `diff` (the volatile-input path that invalidates animation
/// caches); the oracle builds a fresh tree from the same declaration and repaints
/// it from scratch. Both DisplayLists must be byte-identical every single frame.
#[test]
fn animation_progress_cached_vs_full_repaint_is_byte_exact_over_60_frames() {
    let theme = Theme::dark();
    let ctx = Context::new(&theme).with_icons(crate::icon::builtin());
    let mut pipeline = RenderFrame::new();
    let mut changed_frames = 0usize;
    let mut previous: Option<DisplayList> = None;

    for frame in 0..60u32 {
        let phase = (frame + 1) as f32 / 60.0;
        let outcome = pipeline.frame(&animation_page(phase), ctx, (400.0, 400.0));
        let list = match outcome {
            FrameOutcome::Updated { list, .. } => list.clone(),
            FrameOutcome::Unchanged => {
                panic!("frame {frame}: animation phase changed but the pipeline reported Unchanged")
            }
        };
        // The cached/incremental list the pipeline produced must be byte-identical
        // to a brand-new full repaint of the very same retained tree, every frame.
        let mut full = DisplayList::new();
        crate::paint::render(pipeline.node().expect("retained tree"), ctx, &mut full);
        assert_eq!(
            format!("{list:?}"),
            format!("{full:?}"),
            "frame {frame}: ANIMATION_PROGRESS cached path diverged from full repaint"
        );
        if previous.as_ref().is_some_and(|p| p != &list) {
            changed_frames += 1;
        }
        previous = Some(list);
    }
    assert!(
        changed_frames > 0,
        "ANIMATION_PROGRESS must actually repaint; otherwise the oracle is vacuous"
    );
}

/// #8: the same 60 animation frames pushed through the full `RenderFrame`
/// pipeline with its hard debug paint oracle enabled. Every `Updated` frame is
/// internally compared against a brand-new full serial repaint (`frame.rs`
/// `debug_paint_oracle`); a cached-but-stale list panics there. A post-diff hook
/// reads `ANIMATION_PROGRESS` and writes the painted colour — the documented
/// animation integration point — so the volatile input really drives the frame.
#[test]
fn animation_progress_full_pipeline_60_frames_passes_full_repaint_oracle() {
    let theme = Theme::dark();
    let ctx = Context::new(&theme).with_icons(crate::icon::builtin());
    let mut pipeline = RenderFrame::new();
    pipeline.set_debug_paint_oracle(true);
    pipeline.set_post_diff(Box::new(|node: &mut Node| {
        fn apply(node: &mut Node) {
            let progress = node
                .props()
                .lookup(&props::ANIMATION_PROGRESS)
                .and_then(|(v, _)| v.get::<f32>())
                .unwrap_or(0.0);
            if progress != 0.0 {
                node.props_mut().set_local(
                    &props::BACKGROUND,
                    PropertyValue::color(Color::rgb(progress, 1.0 - progress, 0.25)),
                );
            }
            for child in node.children_mut() {
                apply(child);
            }
        }
        apply(node);
    }));

    for frame in 0..60u32 {
        let phase = (frame + 1) as f32 / 60.0;
        let outcome = pipeline.frame(&animation_page(phase), ctx, (400.0, 400.0));
        assert!(
            matches!(outcome, FrameOutcome::Updated { .. }),
            "frame {frame}: animation phase changed but the pipeline reported Unchanged"
        );
    }
}

/// A page with (`states == true`) hover / press / focus flags and a scroll offset
/// on the root; its counterpart with a different root id and no state. Switching
/// pages replaces the whole retained tree, so this is a genuine A→B→A trip.
fn state_page(id: u64, key: &'static str, states: bool) -> Element {
    let children: Vec<Element> = (0..4)
        .map(|i| {
            let mut leaf = Element::new(NodeTag::Control)
                .with_key(leak(format!("{key}-leaf-{i}")))
                .with(&props::WIDTH, PropertyValue::float(12.0))
                .with(&props::HEIGHT, PropertyValue::float(10.0))
                .with(
                    &props::BACKGROUND,
                    PropertyValue::color(Color::rgb(0.1, 0.2, 0.3)),
                );
            if states {
                leaf = leaf
                    .with(&props::HOVERED, PropertyValue::bool(i == 0))
                    .with(&props::PRESSED, PropertyValue::bool(i == 1))
                    .with(&props::FOCUSED, PropertyValue::bool(i == 2));
            }
            leaf
        })
        .collect();
    let mut root = Element::new(NodeTag::Box)
        .with_key(key)
        .with_dom_id(DomId::root(id))
        .with_children(children);
    if states {
        root = root.with(&props::SCROLL_OFFSET_Y, PropertyValue::float(18.0));
    }
    root
}

/// #8: hover / press / focus / scroll must survive a page switch and come back
/// byte-identical when the original page is re-diffed (A→B→A).
#[test]
fn retained_hover_press_focus_and_scroll_survive_a_to_b_to_a() {
    let a = state_page(41, "page-a", true);
    let b = state_page(42, "page-b", false);

    let mut node = Node::from_element(&a);
    let first = laid_out_display_list(&mut node);
    clear_dirty(&mut node);

    let _ = diff(&mut node, &b);
    let middle = laid_out_display_list(&mut node);
    assert_ne!(
        format!("{first:?}"),
        format!("{middle:?}"),
        "page B must be visibly different from page A"
    );
    clear_dirty(&mut node);

    let _ = diff(&mut node, &a);
    let back = laid_out_display_list(&mut node);
    clear_dirty(&mut node);

    let mut fresh = Node::from_element(&a);
    let expected = laid_out_display_list(&mut fresh);
    clear_dirty(&mut fresh);

    assert_eq!(
        format!("{back:?}"),
        format!("{expected:?}"),
        "A→B→A must restore A's painted state exactly"
    );
    assert_eq!(
        format!("{back:?}"),
        format!("{first:?}"),
        "A→B→A must be byte-identical to the first A frame"
    );

    let mut retained = String::new();
    let mut fresh_snapshot = String::new();
    field_snapshot(&node, &mut retained);
    field_snapshot(&fresh, &mut fresh_snapshot);
    assert_eq!(retained, fresh_snapshot, "retained state fields diverged");
}

/// #8: the public `baked_style_profile()` is deliberately **live in every
/// build mode, debug included** — see its docs on `Node`. The old `None`-in-debug
/// gate made `apply`'s baked shortcut unreachable in debug parity runs: both
/// sides degraded to full matching, so the comparison was vacuous. The full
/// oracle is `apply_all` / `match_decls_full`; this test asserts the baked
/// accessor really exposes the stored profile, and that revision filtering
/// still rejects stale profiles (so the gate is not a tautology).
#[test]
fn baked_profile_debug_oracle_exposes_stored_declarations() {
    use crate::layout::plan::BakedStyleProfile;

    let declarations = vec![
        (&props::WIDTH, PropertyValue::float(12.0)),
        (
            &props::BACKGROUND,
            PropertyValue::color(Color::rgb(0.4, 0.5, 0.6)),
        ),
    ];
    let profile = BakedStyleProfile::new(51, declarations.clone());
    let mut node = Node::from_element(&Element::new(NodeTag::Box));
    node.set_baked(51, Some(profile), None);

    let oracle = node
        .baked_style_profile_oracle()
        .expect("oracle must expose the stored baked profile");
    assert!(oracle.is_valid_for(51));
    assert_eq!(
        format!("{:?}", oracle.declarations),
        format!("{declarations:?}")
    );

    // Intended contract: the production accessor must be live in debug too.
    let public = node
        .baked_style_profile()
        .expect("baked shortcut must be live in debug; a None gate makes parity tautological");
    assert!(
        std::ptr::eq(public, oracle),
        "public accessor and oracle must expose the same stored profile"
    );
    assert_eq!(
        format!("{:?}", public.declarations()),
        format!("{declarations:?}")
    );

    // Real gate: a stale revision must still invalidate the baked shortcut.
    node.set_baked(
        52,
        Some(BakedStyleProfile::new(51, declarations.clone())),
        None,
    );
    assert!(
        node.baked_style_profile().is_none(),
        "a profile from an older revision must not be served"
    );
}
