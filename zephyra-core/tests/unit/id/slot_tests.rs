//! 1:1 身份/缓存槽、失效范围与易变输入回读。

use std::collections::HashSet;

use crate::id::DomId;
use crate::node::{CacheInvalidation, Node, NodeCacheSlot};
use crate::property::PropertyValue;
use crate::props;

use super::{collect_ids, count_nodes, stress_element, wp_a_fixture_is_intact};

#[test]
fn every_live_node_on_one_page_has_a_unique_dom_id() {
    wp_a_fixture_is_intact();
    let tree = stress_element(130); // 130 组 × 10 叶子，与 WP-A 的 1300 叶子夹具同形
    let root = Node::from_element(&tree);
    let count = count_nodes(&root);
    assert_eq!(count, 1 + 130 + 1300);

    let mut ids = Vec::with_capacity(count);
    collect_ids(&root, &mut ids);
    let unique: HashSet<DomId> = ids.iter().copied().collect();
    assert_eq!(
        unique.len(),
        ids.len(),
        "同一页上出现重复 DomId（缓存会串台）"
    );
    assert!(ids.iter().all(|id| *id != DomId::NONE));
}

#[test]
fn each_slot_belongs_to_exactly_one_node() {
    let tree = stress_element(130);
    let mut root = Node::from_element(&tree);

    fn fill(node: &mut Node, addrs: &mut HashSet<usize>) {
        let epoch = node.epoch();
        let slot = node
            .cache_slot_mut()
            .get_or_insert_with(|| NodeCacheSlot::new(epoch));
        slot.payload = Some(Box::new(epoch));
        assert!(addrs.insert(slot as *const NodeCacheSlot as usize));
        for c in node.children_mut() {
            fill(c, addrs);
        }
    }
    let mut addrs = HashSet::new();
    fill(&mut root, &mut addrs);
    assert_eq!(addrs.len(), count_nodes(&root));
}

#[test]
fn invalidate_cache_clears_only_the_target_slots_and_rejects_stale_results() {
    let tree = stress_element(2);
    let mut root = Node::from_element(&tree);
    crate::node::clear_dirty(&mut root); // 从 Structure 起步，才能看出失效合并出的 Paint / Layout

    let root_epoch = root.epoch();
    let root_slot = root
        .cache_slot_mut()
        .get_or_insert(NodeCacheSlot::new(root_epoch));
    root_slot.payload = Some(Box::new(42u64));

    let target_epoch = root.children()[0].epoch();
    {
        let target = &mut root.children_mut()[0];
        let target_slot = target
            .cache_slot_mut()
            .get_or_insert(NodeCacheSlot::new(target_epoch));
        target_slot.payload = Some(Box::new("cached"));
        target.invalidate_cache(CacheInvalidation::Volatile);

        // 目标槽：payload 清空、世代推进、旧结果判过期。
        assert_eq!(target.epoch(), target_epoch + 1);
        let slot = target.cache_slot().expect("slot kept for reuse");
        assert!(slot.payload.is_none());
        assert_eq!(slot.epoch, target.epoch());
        assert!(!slot.is_valid_for(target_epoch), "过期结果必须被拒绝");

        // 脏级别按种类生效；再来一次 Layout 失效仍单调推进。
        assert_eq!(target.dirty(), crate::node::Dirty::Paint);
        target.invalidate_cache(CacheInvalidation::Layout);
        assert_eq!(target.epoch(), target_epoch + 2);
        assert_eq!(target.dirty(), crate::node::Dirty::Layout);
    }

    // 兄弟与祖先的槽未被波及（失效是节点级，不是全树清扫）。
    let root_slot = root.cache_slot().expect("root slot");
    assert!(root_slot.is_valid_for(root_epoch));
    assert_eq!(
        root_slot
            .payload
            .as_ref()
            .and_then(|p| p.downcast_ref::<u64>()),
        Some(&42u64)
    );
    assert!(root.children()[1].cache_slot().is_none());
}

#[test]
fn set_volatile_prop_round_trips_and_invalidates_only_on_change() {
    let tree = stress_element(1);
    let mut root = Node::from_element(&tree);
    let leaf = &mut root.children_mut()[0].children_mut()[0];

    // 易变输入写在 Local 层：写后读回、值类型不丢。
    leaf.set_volatile_prop(&props::HOVERED, PropertyValue::bool(true));
    let read_back = leaf
        .props()
        .lookup(&props::HOVERED)
        .and_then(|(v, _)| v.get::<bool>());
    assert_eq!(read_back, Some(true));

    let epoch_after_write = leaf.epoch();
    // 同值重写不算变化：世代不动、缓存不被误清。
    leaf.set_volatile_prop(&props::HOVERED, PropertyValue::bool(true));
    assert_eq!(leaf.epoch(), epoch_after_write);

    // 真变化 ⇒ 世代推进、脏级别生效、payload 清空。
    let epoch = leaf.epoch();
    let slot = leaf
        .cache_slot_mut()
        .get_or_insert(NodeCacheSlot::new(epoch));
    slot.payload = Some(Box::new(1u8));
    leaf.set_volatile_prop(&props::HOVERED, PropertyValue::bool(false));
    assert_eq!(leaf.epoch(), epoch_after_write + 1);
    assert!(leaf.cache_slot().is_some_and(|s| s.payload.is_none()));
    assert_eq!(
        leaf.props()
            .lookup(&props::HOVERED)
            .and_then(|(v, _)| v.get::<bool>()),
        Some(false)
    );
}
