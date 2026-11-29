// 本文件由 pointer.rs 的 #[cfg(test)] mod tests 抽出 —— 测试代码与生产代码分离。
// 模块路径不变（src 里的声明用 #[path] 指过来），所以 use super::* 与私有可见性都照旧。

use super::*;

/// 模块头把大小从 32 字节改为 40 字节 —— 这里锁住这个承诺，防止后续加字段
/// 时文档与实现漂移（这是按值传递的热路径类型）。
#[test]
fn pointer_event_size_matches_documented_budget() {
    assert_eq!(std::mem::size_of::<PointerEvent>(), 40);
}

#[test]
fn down_move_up_lifecycle() {
    let mut t = PointerTable::new();
    assert_eq!(t.len(), 0);
    t.down(1, 10.0, 20.0);
    t.down(2, 30.0, 40.0);
    assert_eq!(t.len(), 2);
    assert_eq!(t.position_of(1), Some((10.0, 20.0)));
    assert!(t.move_pointer(2, 31.0, 41.0));
    assert_eq!(t.position_of(2), Some((31.0, 41.0)));
    // 未知 ID 的 Move 被忽略
    assert!(!t.move_pointer(9, 0.0, 0.0));
    assert!(t.up(1));
    assert_eq!(t.len(), 1);
    // 重复 Up：已不存在
    assert!(!t.up(1));
}

#[test]
fn duplicate_down_overwrites_in_place() {
    let mut t = PointerTable::new();
    t.down(1, 1.0, 1.0);
    t.down(2, 2.0, 2.0);
    // 缺 Up 的重复 Down：原位覆盖，不新增
    t.down(1, 5.0, 5.0);
    assert_eq!(t.len(), 2);
    assert_eq!(t.position_of(1), Some((5.0, 5.0)));
}

#[test]
fn nth_is_slot_ordered_and_deterministic() {
    let mut t = PointerTable::new();
    t.down(7, 0.0, 0.0);
    t.down(3, 1.0, 1.0);
    assert_eq!(t.nth(0).map(|(id, ..)| id), Some(7));
    assert_eq!(t.nth(1).map(|(id, ..)| id), Some(3));
    assert!(t.nth(2).is_none());
}

/// 第 9 个**新** ID 在满表时必须被忽略：既不能占用槽位，也不能把 count 加到 9
/// （count 是 u8，越界写更会破坏后续 len() 语义）。
#[test]
fn ninth_distinct_down_is_ignored_when_table_is_full() {
    let mut t = PointerTable::new();
    for id in 0..MAX_POINTERS as u64 {
        t.down(id, id as f32, 0.0);
    }
    assert_eq!(t.len(), MAX_POINTERS);

    t.down(99, 99.0, 99.0);
    assert_eq!(t.len(), MAX_POINTERS, "表满时新指针必须被忽略");
    assert_eq!(t.position_of(99), None, "第 9 个 down 不得占用槽位");
    for id in 0..MAX_POINTERS as u64 {
        assert_eq!(
            t.position_of(id),
            Some((id as f32, 0.0)),
            "已有槽位不得被挤掉"
        );
    }
    assert!(t.nth(MAX_POINTERS).is_none());
}

/// 即使表满，重复 ID 的 down 也必须走「先查同 ID」的原位覆盖路径，不能被当成
/// 新指针忽略掉（缺 Up 的重复 Down 是真实存在的外设行为）。
#[test]
fn duplicate_down_when_full_overwrites_in_place() {
    let mut t = PointerTable::new();
    for id in 0..MAX_POINTERS as u64 {
        t.down(id, id as f32, 0.0);
    }
    t.down(3, 300.0, 300.0);

    assert_eq!(t.len(), MAX_POINTERS, "覆盖不得改变活跃数量");
    assert_eq!(
        t.position_of(3),
        Some((300.0, 300.0)),
        "重复 ID 必须原位覆盖"
    );
    assert_eq!(t.nth(3), Some((3, 300.0, 300.0)), "槽位顺序不得变动");
    assert_eq!(t.position_of(0), Some((0.0, 0.0)));
}

/// 40 字节是热路径承诺：所有新信息（主指针 / 帧号 / 历史 / 掌面标志）都必须
/// 放进 sidecar，不能回头加字段。
#[test]
fn pointer_event_remains_40_bytes_with_pointer_meta_sidecar() {
    assert_eq!(std::mem::size_of::<PointerEvent>(), 40);
}

/// 捕获丢失是**终态**变体，与取消不是同一个相位（G1 A06）。
#[test]
fn capture_lost_is_a_distinct_terminal_phase() {
    assert_ne!(PointerPhase::CaptureLost, PointerPhase::Cancel);
    assert_ne!(PointerPhase::CaptureLost, PointerPhase::Up);
}

/// sidecar：第一根是主指针，后续 Down 各自拿到递增的 `frame_id` 且不是主。
#[test]
fn pointer_meta_sidecar_tracks_primary_and_frame_ids() {
    let mut m = PointerMetaStore::new();
    let f0 = m.down(1, PointerSource::Touch);
    let f1 = m.down(2, PointerSource::Touch);
    let f2 = m.down(3, PointerSource::Mouse);

    assert_eq!((f0, f1, f2), (1, 2, 3));
    assert_eq!(m.primary_id(), Some(1));
    let a = m.get(1).unwrap();
    assert!(a.is_primary);
    assert_eq!(a.frame_id, f0);
    assert!(a.is_touch());
    let b = m.get(2).unwrap();
    assert!(!b.is_primary);
    assert_eq!(b.frame_id, f1);
    assert!(!m.get(3).unwrap().is_touch(), "鼠标不是触摸接触点");
}

/// 主指针抬起后，`frame_id` 最早的剩余指针递补为主。
#[test]
fn pointer_meta_promotes_earliest_survivor_to_primary() {
    let mut m = PointerMetaStore::new();
    m.down(7, PointerSource::Touch);
    m.down(9, PointerSource::Touch);
    m.down(11, PointerSource::Touch);
    assert_eq!(m.primary_id(), Some(7));

    m.remove(7);
    assert_eq!(m.primary_id(), Some(9));
    assert!(m.get(9).unwrap().is_primary);
    assert!(!m.get(11).unwrap().is_primary);
}

/// `history_count` 随 Move/Up 累加，sidecar 不进 `PointerEvent`。
#[test]
fn pointer_meta_counts_history_per_pointer() {
    let mut m = PointerMetaStore::new();
    m.down(4, PointerSource::Touch);
    assert_eq!(m.get(4).unwrap().history_count, 1);
    m.note_event(4);
    m.note_event(4);
    assert_eq!(m.get(4).unwrap().history_count, 3);
    m.note_event(99); // 未知 id 不影响别人
    assert_eq!(m.get(4).unwrap().history_count, 3);
}

/// 掌面启发式（store 层）：4 个紧挨着的触摸点 ⇒ 低置信度并锁存。
#[test]
fn four_close_touch_contacts_are_low_confidence() {
    let mut m = PointerMetaStore::new();
    let mut table = PointerTable::new();
    for (i, x) in [300.0, 301.0, 302.0, 303.0].into_iter().enumerate() {
        m.down(i as u64, PointerSource::Touch);
        table.down(i as u64, x, 400.0);
    }
    assert!(!m.palm_active());
    assert!(m.apply_palm(&table), "4 点跨度 3px 必须命中掌面");
    assert_eq!(m.active_touch_count(), 4);
    assert!(m.iter().all(|p| p.is_low_confidence()));

    // 抬起后仍锁存 —— 最后一次 Up 不能被当成点击。
    for i in 0..4 {
        table.up(i);
        m.remove(i);
    }
    assert!(m.palm_active(), "锁存要持续到下一轮 Down");
    m.down(50, PointerSource::Touch);
    assert!(!m.palm_active(), "新一轮按下才解除锁存");
}

/// 4 个**分散**的触摸点不是掌面（真正的多指操作）。
#[test]
fn four_spread_touch_contacts_are_not_low_confidence() {
    let mut m = PointerMetaStore::new();
    let mut table = PointerTable::new();
    for (i, x) in [10.0, 110.0, 210.0, 310.0].into_iter().enumerate() {
        m.down(i as u64, PointerSource::Touch);
        table.down(i as u64, x, 400.0);
    }
    assert!(!m.apply_palm(&table));
    assert!(m.iter().all(|p| !p.is_low_confidence()));
}
