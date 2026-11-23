//! 本文件由 `zephyra::zephyra-base::zephyra-winit-input::src::pointer.rs` 的 `#[cfg(test)] mod tests` 抽出 —— 测试代码与生产代码分离。
//!
//! 模块路径不变（生产文件里仍用 `#[path = ...]` 声明），所以 `use super::*`
//! 与对父模块私有项的访问照旧。

use super::*;

#[test]
fn touch_phases_map_to_the_core_vocabulary() {
    let t = PointerTranslator::new();
    let ev = t.touch(winit::event::TouchPhase::Started, 7, 10.0, 20.0);
    assert_eq!(ev.phase, PointerPhase::Down);
    assert_eq!(ev.id, 7, "多点触控靠 id 区分手指");
    assert_eq!(ev.source, PointerSource::Touch);
    assert_eq!((ev.x, ev.y), (10.0, 20.0));

    assert_eq!(
        t.touch(winit::event::TouchPhase::Moved, 7, 10.0, 20.0)
            .phase,
        PointerPhase::Move
    );
    assert_eq!(
        t.touch(winit::event::TouchPhase::Ended, 7, 10.0, 20.0)
            .phase,
        PointerPhase::Up
    );
    // ⚠ 取消 ≠ 抬起。
    assert_eq!(
        t.touch(winit::event::TouchPhase::Cancelled, 7, 10.0, 20.0)
            .phase,
        PointerPhase::Cancel
    );
}

#[test]
fn the_clock_is_monotonic_and_never_goes_backwards() {
    let t = PointerTranslator::new();
    let a = t.now_ms();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let b = t.now_ms();
    assert!(b >= a, "单调时钟不能倒退：{a} → {b}");
}

#[test]
fn mouse_events_carry_the_mouse_source_and_id_zero() {
    let t = PointerTranslator::new();
    assert_eq!(t.mouse_move(1.0, 2.0).source, PointerSource::Mouse);
    assert_eq!(t.mouse_move(1.0, 2.0).id, 0);
    assert_eq!(t.mouse_button(true, 1.0, 2.0).phase, PointerPhase::Down);
    assert_eq!(t.mouse_button(false, 1.0, 2.0).phase, PointerPhase::Up);
}

/// 压力 / 接触几何穿过 winit → core 的转换后必须原样可读（真实值不被抹平，
/// 缺省值不被伪造）。这正是 ViewStage 笔宽 / 掌面拒绝所依赖的数据。
#[test]
fn touch_pressure_and_contact_round_trip_through_translation() {
    let t = PointerTranslator::new();

    // winit 0.30 在 Windows 的 WM_POINTER 路径上给的就是 Force::Normalized。
    let force = Some(winit::event::Force::Normalized(0.25));
    let ev = t.touch_with_details(
        winit::event::TouchPhase::Started,
        7,
        10.0,
        20.0,
        PointerTranslator::pressure_from_force(force),
        0.0,
        0.0,
    );
    assert_eq!(ev.pressure, 0.25, "真实压力必须原样传进 core");
    assert_eq!(ev.source, PointerSource::Touch);
    // winit 0.30 不提供接触几何 ⇒ 恒为 0.0，掌面拒绝走多点 id 回退。
    assert_eq!((ev.contact_width, ev.contact_height), (0.0, 0.0));

    // Force::None（旧 WM_TOUCH / 注入路径）→ 文档化的默认压力，不伪造测量值。
    let ev = t.touch(winit::event::TouchPhase::Started, 7, 10.0, 20.0);
    assert_eq!(ev.pressure, DEFAULT_POINTER_PRESSURE);
    assert_eq!(
        PointerTranslator::pressure_from_force(None),
        DEFAULT_POINTER_PRESSURE
    );

    // 越界压力被钳到 0.0..=1.0。
    let ev = t.touch_with_details(winit::event::TouchPhase::Moved, 7, 0.0, 0.0, 2.0, 0.0, 0.0);
    assert_eq!(ev.pressure, 1.0);
    let ev = t.touch_with_details(winit::event::TouchPhase::Moved, 7, 0.0, 0.0, -1.0, 0.0, 0.0);
    assert_eq!(ev.pressure, 0.0);

    // 鼠标恒为 0.5 / 0.0。
    let m = t.mouse_move(1.0, 2.0);
    assert_eq!(m.pressure, DEFAULT_POINTER_PRESSURE);
    assert_eq!((m.contact_width, m.contact_height), (0.0, 0.0));
}
