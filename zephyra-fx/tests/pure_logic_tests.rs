//! 纯逻辑门禁：不需要窗口、GPU、事件循环。
//!
//! 覆盖两个此前完全没有测试的纯状态机：
//! - `AtlasUploadState`：图集 revision 比对 + 上传标记；
//! - `StageTimes::sum`：分段耗时的累加语义（cache 已包含那五段，不能重复加）。
//!
//! 断言一律用字面量，不拿被测函数的返回值当判据。

use zephyra_fx::cpu_only::StageTimes;
use zephyra_fx::AtlasUploadState;

// ============================== AtlasUploadState ==============================

#[test]
fn atlas_upload_new_forces_first_upload_for_every_real_revision() {
    let state = AtlasUploadState::new();
    // new() 的 uploaded = u64::MAX 是"从未上传"哨兵：任何真实 revision 都必须触发首帧上传。
    assert_eq!(state.changed(0), Some(0));
    assert_eq!(state.changed(1), Some(1));
    assert_eq!(state.changed(u64::MAX - 1), Some(u64::MAX - 1));
    // u64::MAX 本身与哨兵同值，按实现契约视作"已上传"（不应上传）。
    assert_eq!(state.changed(u64::MAX), None);
}

#[test]
fn atlas_upload_default_matches_new() {
    let a = AtlasUploadState::default();
    let b = AtlasUploadState::new();
    // 两者行为必须一致：Default 不能落回"已上传 0"的初值。
    assert_eq!(a.changed(0), b.changed(0));
    assert_eq!(a.changed(7), b.changed(7));
}

#[test]
fn atlas_upload_changed_returns_revision_only_when_it_differs() {
    let mut state = AtlasUploadState::new();
    assert_eq!(state.changed(42), Some(42), "未上传时必须返回 revision");

    state.mark(42);
    assert_eq!(state.changed(42), None, "同 revision 不重复上传");
    assert_eq!(state.changed(41), Some(41), "倒退的 revision 也算变化");
    assert_eq!(state.changed(43), Some(43), "前进的 revision 也算变化");
}

#[test]
fn atlas_upload_mark_then_reset_forces_reupload() {
    let mut state = AtlasUploadState::new();
    state.mark(9);
    assert_eq!(state.changed(9), None);

    state.reset();
    assert_eq!(state.changed(9), Some(9), "设备重建后必须重新上传");
    // reset 回到 u64::MAX 哨兵：与 new() 行为一致，u64::MAX 自身视作已上传。
    assert_eq!(state.changed(u64::MAX), None);
}

#[test]
fn atlas_upload_mark_overwrites_previous_revision() {
    let mut state = AtlasUploadState::new();
    state.mark(1);
    state.mark(2);
    assert_eq!(state.changed(1), Some(1));
    assert_eq!(state.changed(2), None);
}

// ============================== StageTimes::sum ==============================

#[test]
fn stage_times_sum_adds_only_view_cache_expand() {
    // cache_us 已经包含 diff/style/scan/layout/paint，不能再加一遍。
    // 这里故意给那五段巨大值：若实现写成"全字段相加"，断言必然失败。
    let t = StageTimes {
        view_us: 10,
        diff_us: 1_000,
        style_us: 2_000,
        scan_us: 3_000,
        layout_us: 4_000,
        paint_us: 5_000,
        cache_us: 20,
        expand_us: 30,
        total_us: 0,
    };
    assert_eq!(t.sum(), 60, "10 + 20 + 30 = 60；五段是包含关系");
}

#[test]
fn stage_times_sum_default_is_zero() {
    assert_eq!(StageTimes::default().sum(), 0);
}

#[test]
fn stage_times_sum_ignores_total_us_field() {
    // total_us 是外部写入的汇总缓存，sum() 必须只按三段重算，
    // 否则把上一帧的 total 也算进去会指数增长。
    let t = StageTimes {
        view_us: 1,
        cache_us: 2,
        expand_us: 3,
        total_us: 999,
        ..Default::default()
    };
    assert_eq!(t.sum(), 6);
}
