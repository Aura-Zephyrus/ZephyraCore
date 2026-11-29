//! 身份分配：确定性、单调后备、For / 组件实例不碰撞。

use crate::id::DomId;

#[test]
fn explicit_tree_ids_are_deterministic_and_fresh_ids_are_monotonic() {
    let root = DomId::root(7);
    // 同一结构路径两次构造必须得到同一个 u64（跨帧稳定的前提）。
    assert_eq!(root, DomId::root(7));
    assert_eq!(root.child(3), DomId::root(7).child(3));
    assert_eq!(root.child(0).child(1), DomId::root(7).child(0).child(1));
    // 不同页 / 路径当然不同；未分配永不等于任何已发身份。
    assert_ne!(root, DomId::root(8));
    assert_ne!(root.child(0), root.child(1));
    assert!(DomId::NONE.is_none());
    assert_ne!(DomId::NONE, root);
    assert!(root.as_u64() != 0);

    // 后备身份：进程内单调、非零、与显式树身份空间隔离。
    let a = DomId::fresh();
    let b = DomId::fresh();
    assert_ne!(a, b);
    assert!(a.as_u64() != 0 && b.as_u64() != 0);
    assert_ne!(a, root);
}

#[test]
fn for_track_key_index_and_component_inst_key_never_collide() {
    let site = DomId::root(11).child(2);
    let track_a = site.for_branch(0x5A17, 0);
    let track_b = site.for_branch(0x5A18, 0);
    let index_b = site.for_branch(0x5A17, 1);
    let inst_a = site.component(0x5A17);
    let inst_b = site.component(0x5A18);
    let elem = site.element(0x5A17);

    // track_key 变、同索引 ⇒ 必须换身份（缓存随之失效）。
    assert_ne!(track_a, track_b);
    // 同 track_key、索引变 ⇒ 必须换身份。
    assert_ne!(track_a, index_b);
    // variant 与 inst_key 是两个不同的概念字段，不能互换碰撞。
    assert_ne!(track_a, inst_a);
    assert_ne!(inst_a, inst_b);
    assert_ne!(inst_a, elem);
    assert_ne!(elem, site);
    assert_ne!(track_a, site);

    // 确定性：同输入重复构造仍同身份。
    assert_eq!(track_a, site.for_branch(0x5A17, 0));
    assert_eq!(inst_b, site.component(0x5A18));
}

#[test]
fn derived_ids_never_equal_the_unassigned_sentinel() {
    let mut id = DomId::root(0);
    for i in 0..64 {
        id = id.child(i);
        assert!(!id.is_none());
        assert!(!id.for_branch(i as u64, i).is_none());
        assert!(!id.component(i as u64).is_none());
    }
}
