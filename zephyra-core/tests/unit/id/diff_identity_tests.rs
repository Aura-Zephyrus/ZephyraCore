//! diff 身份语义：复制、重排保活、不匹配则换节点并丢缓存。

use crate::diff::diff;
use crate::element::Element;
use crate::id::{DomId, NodeTag};
use crate::node::{Node, NodeCacheSlot};

use super::{collect_ids, stress_element};

fn seed_slot(node: &mut Node, tag: u64) {
    let epoch = node.epoch();
    let slot = node
        .cache_slot_mut()
        .get_or_insert_with(|| NodeCacheSlot::new(epoch));
    slot.payload = Some(Box::new(tag));
}

fn slot_tag(node: &Node) -> Option<u64> {
    node.cache_slot()
        .and_then(|s| s.payload.as_ref())
        .and_then(|p| p.downcast_ref::<u64>())
        .copied()
}

#[test]
fn noop_frames_keep_ids_and_cache_payloads() {
    let tree = stress_element(2);
    let mut root = Node::from_element(&tree);
    let mut ids = Vec::new();
    collect_ids(&root, &mut ids);

    fn seed(node: &mut Node) {
        seed_slot(node, 7);
        for c in node.children_mut() {
            seed(c);
        }
    }
    seed(&mut root);

    let before = diff(&mut root, &tree);
    let after = diff(&mut root, &tree);
    assert!(before.is_noop() && after.is_noop());

    let mut again = Vec::new();
    collect_ids(&root, &mut again);
    assert_eq!(ids, again, "no-op 帧不得重分配身份");
    fn assert_cached(node: &Node) {
        assert_eq!(slot_tag(node), Some(7));
        for c in node.children() {
            assert_cached(c);
        }
    }
    assert_cached(&root);
}

#[test]
fn default_elements_keep_their_fresh_ids_across_noop_frames() {
    // 没有显式身份的老构造路径：Node 发单调身份，diff 见到 NONE 就沿用旧身份。
    let tree = Element::new(NodeTag::Box)
        .with_key("root")
        .with_children([Element::new(NodeTag::Box).with_key("a")]);
    let mut root = Node::from_element(&tree);
    let before = (root.dom_id(), root.children()[0].dom_id());
    assert!(diff(&mut root, &tree).is_noop());
    assert!(diff(&mut root, &tree).is_noop());
    let after = (root.dom_id(), root.children()[0].dom_id());
    assert_eq!(before, after);
    assert!(before.0 != before.1);
}

#[test]
fn identity_mismatch_replaces_node_and_drops_its_cache() {
    let first = stress_element(2);
    let mut root = Node::from_element(&first);
    seed_slot(&mut root, 11);
    seed_slot(&mut root.children_mut()[0], 12);
    let old_root_id = root.dom_id();
    let old_child_id = root.children()[1].dom_id();

    // 同 key / 同 tag，只换 DomId：语义上是另一个 DOM，不能就地复用。
    let mut second = stress_element(2);
    second.set_dom_id(DomId::root(2));
    let stats = diff(&mut root, &second);
    assert_eq!(stats.inserted, 1);
    assert_eq!(stats.removed, 1);

    assert_ne!(root.dom_id(), old_root_id);
    assert_eq!(root.dom_id(), DomId::root(2));
    assert_ne!(root.children()[1].dom_id(), old_child_id);
    assert!(root.cache_slot().and_then(|s| s.payload.as_ref()).is_none());
    assert!(root.children()[0].cache_slot().is_none());
}

#[test]
fn explicit_child_id_change_only_invalidates_that_subtree() {
    let base = DomId::root(3);
    let sibling = Element::new(NodeTag::Box)
        .with_key("sibling")
        .with_dom_id(base.child(1));
    let target = Element::new(NodeTag::Box)
        .with_key("target")
        .with_dom_id(base.child(0));
    let tree = Element::new(NodeTag::Box)
        .with_key("root")
        .with_dom_id(base)
        .with_children([target, sibling.clone()]);
    let mut root = Node::from_element(&tree);
    seed_slot(&mut root.children_mut()[0], 1);
    seed_slot(&mut root.children_mut()[1], 2);
    let sibling_id = root.children()[1].dom_id();

    // 给替换后的目标一个全新身份（`For` track_key 变了的效果）。
    let changed_target = Element::new(NodeTag::Box)
        .with_key("target")
        .with_dom_id(DomId::root(4).child(0));
    let next = Element::new(NodeTag::Box)
        .with_key("root")
        .with_dom_id(base)
        .with_children([changed_target, sibling]);

    let stats = diff(&mut root, &next);
    assert_eq!(stats.inserted, 1);
    assert!(root.children()[0].cache_slot().is_none());
    assert_ne!(root.children()[0].dom_id(), base.child(0));
    assert_eq!(root.children()[1].dom_id(), sibling_id);
    assert_eq!(slot_tag(&root.children()[1]), Some(2));
}

#[test]
fn reorder_by_explicit_dom_id_preserves_caches() {
    let base = DomId::root(5);
    let a = Element::new(NodeTag::Box).with_dom_id(base.child(0));
    let b = Element::new(NodeTag::Box).with_dom_id(base.child(1));
    let tree = Element::new(NodeTag::Box)
        .with_dom_id(base)
        .with_children([a.clone(), b.clone()]);
    let mut root = Node::from_element(&tree);
    seed_slot(&mut root.children_mut()[0], 100);
    seed_slot(&mut root.children_mut()[1], 200);
    let id_a = root.children()[0].dom_id();
    let id_b = root.children()[1].dom_id();

    let swapped = Element::new(NodeTag::Box)
        .with_dom_id(base)
        .with_children([b, a]);
    let stats = diff(&mut root, &swapped);
    assert_eq!(stats.inserted, 0);
    assert_eq!(stats.removed, 0);
    assert_eq!(root.children()[0].dom_id(), id_b);
    assert_eq!(root.children()[1].dom_id(), id_a);
    assert_eq!(slot_tag(&root.children()[0]), Some(200));
    assert_eq!(slot_tag(&root.children()[1]), Some(100));
}
