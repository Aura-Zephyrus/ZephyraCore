//! WP-D: DOM-bound cache / reverse-graph / retained-view unit tests.

use super::*;
use crate::ir::{fnv1a64, node_dom_id, page_dom_id, structural_path, KIND_EL};
use zephyra_core::element::Element;
use zephyra_core::id::NodeTag;
use zephyra_core::node::CacheInvalidation;
use zephyra_core::property::PropertyValue;
use zephyra_core::props;

fn tree() -> Node {
    let ids = [
        page_dom_id("p"),
        node_dom_id("p", structural_path(0, 0, KIND_EL), 0, 0, 0),
        node_dom_id("p", structural_path(0, 1, KIND_EL), 0, 0, 0),
    ];
    let root = Element::new(NodeTag::Box)
        .with_dom_id(ids[0])
        .with_children(vec![
            Element::new(NodeTag::Text).with_dom_id(ids[1]),
            Element::new(NodeTag::Text).with_dom_id(ids[2]),
        ]);
    Node::from_element(&root)
}

#[test]
fn dom_ids_are_unique_per_page_path_and_instance() {
    let a = page_dom_id("a");
    let b = page_dom_id("b");
    assert_ne!(a, b);
    let c0 = node_dom_id("a", structural_path(0, 0, KIND_EL), 0, 0, 0);
    let c1 = node_dom_id("a", structural_path(0, 1, KIND_EL), 0, 0, 0);
    assert_ne!(c0, c1);
    let i0 = node_dom_id("a", structural_path(0, 0, KIND_EL), 0, 1, 0);
    let i1 = node_dom_id("a", structural_path(0, 0, KIND_EL), 0, 2, 0);
    assert_ne!(i0, i1, "两个同名组件实例不得碰撞");
    let v0 = node_dom_id("a", structural_path(0, 0, KIND_EL), 7, 0, 0);
    let v1 = node_dom_id("a", structural_path(0, 0, KIND_EL), 8, 0, 0);
    assert_ne!(v0, v1, "For 的 track_key/index 变体不得碰撞");
    assert_eq!(fnv1a64(b"abc"), fnv1a64(b"abc"));
}

#[test]
fn retained_view_collects_every_node_in_dfs_order() {
    let mut root = tree();
    let view = RetainedView::new(&mut root);
    assert_eq!(view.len(), 3, "root + 两个子节点");
    assert!(view.slot(0).is_some());
    assert!(view.slot(2).is_some());
    assert!(view.slot(3).is_none());
    drop(view);

    let mut view = RetainedView::new(&mut root);
    let mut filled = 0;
    while let Some(slot) = view.next_slot() {
        slot.get_or_insert_with(|| zephyra_core::node::NodeCacheSlot::new(1));
        filled += 1;
    }
    assert_eq!(filled, 3);
}

#[test]
fn cache_validity_checks_dom_id_epoch_and_both_generations() {
    let id = page_dom_id("p");
    let arc = Arc::new(Element::new(NodeTag::Box));
    let cache = ZypuiNodeCache::new(id, 5, 11, 22, 33, arc, vec!["x"], CachePolicy::Stable);
    assert!(cache.is_valid_for(id, 5, 11, 22, 33));
    assert!(!cache.is_valid_for(id, 6, 11, 22, 33), "epoch 不符");
    assert!(!cache.is_valid_for(id, 5, 12, 22, 33), "模板代次不符");
    assert!(!cache.is_valid_for(id, 5, 11, 23, 33), "样式代次不符");
    assert!(!cache.is_valid_for(id, 5, 11, 22, 34), "结构签名不符");
    assert!(
        !cache.is_valid_for(page_dom_id("q"), 5, 11, 22, 33),
        "DOM 不符"
    );
}

#[test]
fn cache_policy_reports_cacheability_and_volatile_keys() {
    assert!(CachePolicy::Stable.can_cache());
    assert!(!CachePolicy::Uncacheable.can_cache());
    let volatile = CachePolicy::Volatile(vec![&props::HOVERED]);
    assert!(volatile.can_cache());
    assert!(volatile.tracks(&props::HOVERED));
    assert!(!volatile.tracks(&props::FOCUSED));
}

#[test]
fn reverse_graph_invalidates_only_dependent_slots() {
    let mut root = tree();
    let ids = [
        root.dom_id(),
        root.children()[0].dom_id(),
        root.children()[1].dom_id(),
    ];
    let arc = Arc::new(Element::new(NodeTag::Box));
    let epoch = root.epoch();
    for (i, &id) in ids.iter().enumerate() {
        let slot = match i {
            0 => root.zypui_cache_slot_mut(),
            1 => root.children_mut()[0].zypui_cache_slot_mut(),
            _ => root.children_mut()[1].zypui_cache_slot_mut(),
        };
        *slot = Some(zephyra_core::node::NodeCacheSlot {
            epoch,
            payload: Some(Box::new(ZypuiNodeCache::new(
                id,
                epoch,
                1,
                1,
                1,
                arc.clone(),
                if i == 1 { vec!["a"] } else { vec!["b"] },
                CachePolicy::Stable,
            ))),
        });
    }

    let mut graph = BindingReverseGraph::new();
    graph.add("a", ids[1]);
    graph.add("b", ids[2]);
    assert_eq!(graph.dependent_count("a"), 1);
    assert_eq!(graph.edge_count(), 2);

    let cleared = graph.invalidate_dependents("a", &mut root);
    assert_eq!(cleared, 1, "只清 a 依赖的那个节点");
    assert!(root.children()[0]
        .zypui_cache_slot()
        .unwrap()
        .payload
        .is_none());
    assert!(root.children()[1]
        .zypui_cache_slot()
        .unwrap()
        .payload
        .is_some());

    // replace 先清旧边再加入新边，避免结构变化留下幽灵依赖。
    graph.replace(ids[1], &["b"]);
    assert_eq!(graph.dependent_count("a"), 0);
    assert_eq!(graph.dependent_count("b"), 2);
    graph.remove(ids[2]);
    assert_eq!(graph.dependent_count("b"), 1);
}

#[test]
fn invalidation_bumps_epoch_and_clears_only_zypui_slot() {
    let mut root = tree();
    let id = root.dom_id();
    let arc = Arc::new(Element::new(NodeTag::Box));
    *root.zypui_cache_slot_mut() = Some(zephyra_core::node::NodeCacheSlot {
        epoch: root.epoch(),
        payload: Some(Box::new(ZypuiNodeCache::new(
            id,
            root.epoch(),
            1,
            1,
            1,
            arc.clone(),
            vec![],
            CachePolicy::Stable,
        ))),
    });
    let epoch = root.epoch();
    root.invalidate_cache(CacheInvalidation::Volatile);
    assert_eq!(root.epoch(), epoch + 1);
    assert!(root.zypui_cache_slot().unwrap().payload.is_none());
    assert_eq!(root.zypui_cache_slot().unwrap().epoch, root.epoch());
}

fn describe(el: &zephyra_core::element::Element) -> String {
    let mut out = format!("{:?}|{:?}|{:?}", el.tag(), el.key(), el.style_names());
    for child in el.child_elements() {
        out.push('|');
        out.push_str(&describe(child));
    }
    out
}

struct FixedHost;

impl crate::Host for FixedHost {
    fn binding(&self, name: &str) -> Option<crate::Val> {
        (name == "x").then(|| crate::Val::F(1.0))
    }
    fn tr(&self, key: &'static str) -> &'static str {
        key
    }
    fn hovers(&self, _key: &str) -> bool {
        false
    }
    fn holds(&self, _key: &str) -> bool {
        false
    }
}

fn page_raw() -> crate::RawUi {
    crate::RawUi {
        components: vec![crate::Component {
            name: "C",
            params: vec![],
            body: vec![crate::ir::Node::El(crate::ir::ElementNode {
                tag: NodeTag::Text,
                key: None,
                classes: vec![],
                attrs: vec![("text", crate::Expr::Binding("x"))],
                children: vec![],
            })],
        }],
        pages: vec![crate::Page {
            name: "p",
            root: vec![crate::ir::Node::Use(crate::ir::UseNode {
                comp: "C",
                key: None,
                class_extra: vec![],
                args: vec![],
                children: vec![],
            })],
        }],
    }
}

#[test]
fn runtime_reports_cache_hit_miss_and_generation_invalidation() {
    let mut rt = crate::UiRuntime::new(page_raw()).expect("runtime");
    let host = FixedHost;
    let mut it = crate::Interner::new();
    let a = rt.resolve_page("p", &host, &mut it).expect("first");
    assert_eq!(rt.cache_stats().misses, 1);
    assert_eq!(rt.cache_stats().hits, 0);
    assert_eq!(rt.cache_stats().entries, 1);
    let b = rt.resolve_page("p", &host, &mut it).expect("second");
    assert_eq!(rt.cache_stats().hits, 1);
    assert_eq!(rt.cache_stats().misses, 1);
    assert_eq!(describe(&a), describe(&b), "hot hit 结果一致");

    rt.bump_template_gen();
    let c = rt
        .resolve_page("p", &host, &mut it)
        .expect("after template reload");
    assert_eq!(rt.cache_stats().misses, 2, "模板代次不符必须重建");
    assert_eq!(describe(&c), describe(&a));

    rt.bump_sheet_gen();
    let _ = rt
        .resolve_page("p", &host, &mut it)
        .expect("after style reload");
    assert_eq!(rt.cache_stats().misses, 3, "样式代次不符必须重建");
}

#[test]
fn page_switch_never_reuses_another_pages_slot() {
    let mut raw = page_raw();
    raw.pages.push(crate::Page {
        name: "q",
        root: vec![crate::ir::Node::Use(crate::ir::UseNode {
            comp: "C",
            key: None,
            class_extra: vec![],
            args: vec![],
            children: vec![],
        })],
    });
    let mut rt = crate::UiRuntime::new(raw).expect("runtime");
    let host = FixedHost;
    let mut it = crate::Interner::new();
    let _ = rt.resolve_page("p", &host, &mut it).expect("p1");
    assert_eq!(rt.cache_stats().misses, 1);
    let _ = rt.resolve_page("q", &host, &mut it).expect("q1");
    assert_eq!(
        rt.cache_stats().misses,
        2,
        "首次切页必然 miss：不借用其它页的槽"
    );
    let _ = rt.resolve_page("p", &host, &mut it).expect("p2");
    let _ = rt.resolve_page("q", &host, &mut it).expect("q2");
    assert_eq!(rt.cache_stats().misses, 2);
    assert_eq!(rt.cache_stats().hits, 2, "各页只命中自己的槽");
}

#[test]
fn retained_view_reuses_slot_after_warm_write() {
    let mut rt = crate::UiRuntime::new(page_raw()).expect("runtime");
    let host = FixedHost;
    let mut it = crate::Interner::new();
    let mut root = tree();
    let first = rt
        .resolve_page_retained("p", &host, &mut it, &mut root)
        .expect("cold");
    let second = rt
        .resolve_page_retained("p", &host, &mut it, &mut root)
        .expect("warm");
    assert_eq!(describe(&first), describe(&second));
    assert!(rt.cache_stats().hits >= 1, "retained 槽必须命中");
}

#[test]
fn volatile_property_change_updates_last_value_without_touching_stable_tree() {
    let cache = ZypuiNodeCache::new(
        page_dom_id("p"),
        1,
        1,
        1,
        1,
        Arc::new(Element::new(NodeTag::Box)),
        vec![],
        CachePolicy::Volatile(vec![&props::HOVERED]),
    );
    let mut cache = cache;
    assert!(cache.volatile_last.is_empty());
    cache
        .volatile_last
        .push((&props::HOVERED, PropertyValue::bool(true)));
    assert_eq!(cache.volatile_last.len(), 1);
    assert!(cache.stable_element.tag() == NodeTag::Box);
}
