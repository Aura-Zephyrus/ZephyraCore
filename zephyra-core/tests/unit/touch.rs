//! 触控语义的路由门禁。
//!
//! 判据对着官方触控指南（Windows apps · 触控交互开发人员指南）：
//!
//! - **触控是双状态的**（没有悬停）；
//! - **指针取消不是抬起**（取消不提交点击）；
//! - 静态手势（轻点 / 双击 / 长按）与「点击」并存而不同。

use super::*;
use crate::input::pointer::{PointerSource, DEFAULT_POINTER_PRESSURE, UNKNOWN_CONTACT_SIZE};
use crate::test_support::{hitbox, route, tree, two_buttons};

/// 造一个触控指针事件。
fn touch(id: u64, x: f32, y: f32, phase: PointerPhase, t: u64) -> PointerEvent {
    PointerEvent {
        id,
        x,
        y,
        phase,
        source: PointerSource::Touch,
        time_ms: t,
        pressure: DEFAULT_POINTER_PRESSURE,
        contact_width: UNKNOWN_CONTACT_SIZE,
        contact_height: UNKNOWN_CONTACT_SIZE,
    }
}

/// 造一个鼠标指针事件。
fn mouse(id: u64, x: f32, y: f32, phase: PointerPhase, t: u64) -> PointerEvent {
    PointerEvent {
        id,
        x,
        y,
        phase,
        source: PointerSource::Mouse,
        time_ms: t,
        pressure: DEFAULT_POINTER_PRESSURE,
        contact_width: UNKNOWN_CONTACT_SIZE,
        contact_height: UNKNOWN_CONTACT_SIZE,
    }
}

/// ⚠ **触控不产生悬停**。
///
/// 官方指南：「触控使用双状态模式：显示设备的触控表面要么处于触控状态（打开），
/// 要么处于非触控状态（关闭）。**没有可触发其他视觉反馈的悬停状态。**」
///
/// 症状（若触控也写悬停）：控件同时亮出 hover 与 pressed 两种外观 —— 而触屏上
/// 根本没有「悬停」这回事。
#[test]
fn touch_never_produces_hover() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();

    // 手指按下并移动到另一个按钮上。
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    route(
        &mut router,
        &node,
        touch(0, 60.0, 10.0, PointerPhase::Move, 16),
    );

    assert!(
        router.hovered().is_none(),
        "触控不该有悬停，实得 {:?}",
        router.hovered()
    );
}

/// 鼠标**仍然**产生悬停（双状态是触控特有的）。
#[test]
fn mouse_still_produces_hover() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(
        &mut router,
        &node,
        mouse(0, 10.0, 10.0, PointerPhase::Move, 0),
    );
    assert!(router.hovered().is_some(), "鼠标移动应当有悬停");
}

/// ⚠ **取消不是抬起**：取消**不**产出点击。
///
/// 官方指南把「指针取消」单列为一个事件：「在**异常失去**触控交互时发生」。
/// Windows 11 把三指 / 四指手势交给系统时，应用收到的就是取消。
///
/// 若把取消当抬起：用户手指还在屏幕上，应用却以为用户松手了 ⇒
/// **误触发一次点击**。
#[test]
fn a_cancelled_touch_does_not_click() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();

    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    let evs = route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Cancel, 16),
    );

    assert!(
        !evs.iter().any(|e| matches!(e, RoutedEvent::Click(_))),
        "取消不该产出点击：{evs:?}"
    );
    // 按下态必须被清掉 —— 否则下一次点击会被判成「抬起」。
    assert!(router.pressed().is_none(), "取消后不该还按着");
}

/// 取消要产出 `Release`（让控件把按下态清掉），但 `released` 是 `None`
/// —— 「松开了但没松在任何控件上」。
#[test]
fn cancel_releases_without_a_release_target() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    let evs = route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Cancel, 16),
    );
    let release = evs
        .iter()
        .find_map(|e| match e {
            RoutedEvent::Release { pressed, released } => Some((pressed.clone(), released.clone())),
            _ => None,
        })
        .expect("取消应产出 Release");
    assert!(
        release.1.is_none(),
        "取消没有「松在哪个控件上」：{release:?}"
    );
}

/// 触控的轻点：按下 + 抬起落在同一处 ⇒ 既有 `Click` 也有 `Tapped`。
///
/// 两者**并存**而不是替代：点击是「按下与抬起落在同一节点」，轻点还多了
/// 位移容差与时长上限两条判据。
#[test]
fn a_touch_tap_produces_both_click_and_tapped() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    let evs = route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Up, 80),
    );

    assert!(
        evs.iter().any(|e| matches!(e, RoutedEvent::Click(_))),
        "应产出 Click：{evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, RoutedEvent::Static(StaticGesture::Tapped, _))),
        "应产出轻点：{evs:?}"
    );
}

/// **两指并存**：两根手指各自登记，按下态仍是「最后那根」。
///
/// 官方指南：「不应按所用手指数来区分操作」—— 多指不该改变「谁被按下」的语义。
#[test]
fn two_fingers_are_tracked_independently() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    route(
        &mut router,
        &node,
        touch(1, 60.0, 10.0, PointerPhase::Down, 16),
    );
    assert_eq!(router.pointer_count(), 2, "两根手指都该在册");

    // 抬起第一根 ⇒ 还剩一根。
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Up, 32),
    );
    assert_eq!(router.pointer_count(), 1);
}

/// 多指的**操作增量**：两根手指分开 ⇒ 缩放比 ≠ 1。
///
/// 官方指南的操作事件**只给数据、不给形式** —— 所以这里给的是
/// `scale` / `translation`，由应用决定「这是捏合还是别的」。
#[test]
fn two_fingers_produce_a_manipulation_delta() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    route(
        &mut router,
        &node,
        touch(1, 60.0, 10.0, PointerPhase::Down, 16),
    );
    let evs = route(
        &mut router,
        &node,
        touch(1, 100.0, 10.0, PointerPhase::Move, 32),
    );

    let delta = evs
        .iter()
        .find_map(|e| match e {
            RoutedEvent::Manipulation(d) => Some(*d),
            _ => None,
        })
        .expect("多指移动应产出操作增量");
    assert!(
        delta.scale > 1.0,
        "两指分开 ⇒ 缩放比应当 > 1，实得 {}",
        delta.scale
    );
}

/// 一次**原地**点击不产出「操作结束」—— 那只是噪音。
#[test]
fn a_stationary_click_produces_no_manipulation_end() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    let evs = route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Up, 16),
    );
    assert!(
        !evs.iter()
            .any(|e| matches!(e, RoutedEvent::ManipulationEnded { .. })),
        "没动过就不该报「操作结束」：{evs:?}"
    );
}

/// 拖动过 ⇒ 抬手时产出「操作结束」+ 速度（惯性的初值）。
#[test]
fn a_drag_produces_the_inertia_velocity() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    route(
        &mut router,
        &node,
        touch(0, 40.0, 10.0, PointerPhase::Move, 16),
    );
    let evs = route(
        &mut router,
        &node,
        touch(0, 40.0, 10.0, PointerPhase::Up, 32),
    );
    let ended = evs
        .iter()
        .find_map(|e| match e {
            RoutedEvent::ManipulationEnded { velocity_x, .. } => Some(*velocity_x),
            _ => None,
        })
        .expect("拖动后抬手应产出「操作结束」");
    assert!(ended > 0.0, "右移 ⇒ 横向速度应当为正，实得 {ended}");
}

/// ⚠ **两指各按一个控件**：两个按下都必须各自收到一次抬起。
///
/// # 为什么这条重要
///
/// 按下态曾经是**一个槽**（`pressed: Option<ElementKey>`）—— 第二根手指按下
/// 会**覆盖**第一根的。而抬起时 `pressed.take()` 只取走**一个** ⇒ 第一根手指
/// 抬起时**收不到 `Release`**。
///
/// 症状：**第一个按钮卡在按下态**（一直高亮），而它的 `Release` 从此消失 ——
/// 控件永远回不到正常外观。触屏上「用两根手指同时按两个按钮」是很常见的
/// 手势（多指缩放页面时手指常常各按一处）。
#[test]
fn two_fingers_pressing_two_controls_each_get_their_release() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();

    // 第一根手指按在 a 上（a 在 0..40）。
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    // 第二根手指按在 b 上（b 在 40..80）。
    route(
        &mut router,
        &node,
        touch(1, 60.0, 10.0, PointerPhase::Down, 16),
    );

    // 第一根手指抬起：必须收到 a 的 Release。
    let evs = route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Up, 32),
    );
    let released_a = evs.iter().any(
        |e| matches!(e, RoutedEvent::Release { pressed, .. } if pressed.as_name() == Some("a")),
    );
    assert!(
        released_a,
        "第一根手指抬起应收到 a 的 Release，实得 {evs:?}"
    );

    // 第二根手指抬起：必须收到 b 的 Release。
    let evs = route(
        &mut router,
        &node,
        touch(1, 60.0, 10.0, PointerPhase::Up, 48),
    );
    let released_b = evs.iter().any(
        |e| matches!(e, RoutedEvent::Release { pressed, .. } if pressed.as_name() == Some("b")),
    );
    assert!(
        released_b,
        "第二根手指抬起应收到 b 的 Release，实得 {evs:?}"
    );
}

/// 两指各按一个控件 ⇒ **两个**节点都在按下态里。
///
/// 应用要画**两个**按下态，所以「全部按下态」这个集合不能只留一个。
#[test]
fn two_pressed_controls_are_both_reported() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();

    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    route(
        &mut router,
        &node,
        touch(1, 60.0, 10.0, PointerPhase::Down, 16),
    );

    let pressed: Vec<&str> = router.pressed_keys().filter_map(|k| k.as_name()).collect();
    assert_eq!(pressed.len(), 2, "两个控件都该在按下态里，实得 {pressed:?}");
    assert!(pressed.contains(&"a"), "{pressed:?}");
    assert!(pressed.contains(&"b"), "{pressed:?}");

    // 抬起一根 ⇒ 只剩一个。
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Up, 32),
    );
    let pressed: Vec<&str> = router.pressed_keys().filter_map(|k| k.as_name()).collect();
    assert_eq!(
        pressed,
        vec!["b"],
        "抬起 a 之后应当只剩 b，实得 {pressed:?}"
    );
}

/// A06：捕获丢失按取消语义回滚按下态，但产出**独立**事件，且绝不点击。
///
/// MCP 的 `touch cancel` 是 A19（Cancel），不是本路径 —— 本测试只证明核心
/// 收到 `CaptureLost` 时的行为。
#[test]
fn capture_lost_never_clicks() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    let evs = route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::CaptureLost, 16),
    );

    assert!(
        !evs.iter().any(|e| matches!(e, RoutedEvent::Click(_))),
        "捕获丢失不该产出点击：{evs:?}"
    );
    assert!(
        !evs.iter().any(|e| matches!(e, RoutedEvent::Static(..))),
        "捕获丢失不该产出轻点：{evs:?}"
    );
    assert!(
        !evs.iter().any(|e| matches!(e, RoutedEvent::Release { .. })),
        "捕获丢失是独立事件，不该伪装成 Release：{evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, RoutedEvent::CaptureLost { .. })),
        "应产出独立的 CaptureLost 事件：{evs:?}"
    );
    assert!(router.pressed().is_none());
    assert_eq!(router.capture_lost_count(), 1);
    assert_eq!(router.cancelled_count(), 0, "捕获丢失不能计入 cancel");
}

/// 双指同时轻点 ⇒ RightTap（路由层）。
#[test]
fn right_tap_on_two_finger_tap() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(
        &mut router,
        &node,
        touch(12, 10.0, 10.0, PointerPhase::Down, 0),
    );
    route(
        &mut router,
        &node,
        touch(13, 60.0, 10.0, PointerPhase::Down, 16),
    );
    route(
        &mut router,
        &node,
        touch(13, 60.0, 10.0, PointerPhase::Up, 80),
    );
    let evs = route(
        &mut router,
        &node,
        touch(12, 10.0, 10.0, PointerPhase::Up, 100),
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, RoutedEvent::Static(StaticGesture::RightTap, _))),
        "双指轻点应产出 RightTap：{evs:?}"
    );
    assert_eq!(router.last_gesture(), Some(StaticGesture::RightTap));
}

/// C07：4 个紧挨着的触点判为掌面 ⇒ 低置信度，Tap / Click 全部抑制。
#[test]
fn four_close_contacts_are_rejected_as_palm() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    let xs = [10.0, 11.0, 12.0, 13.0];
    for (i, x) in xs.into_iter().enumerate() {
        route(
            &mut router,
            &node,
            touch(i as u64, x, 10.0, PointerPhase::Down, i as u64 * 16),
        );
    }

    assert!(router.palm_active(), "4 点跨度 3px 必须命中掌面");
    assert_eq!(router.palm_rejected_count(), 4);
    for i in 0..4 {
        let meta = router.pointer_meta(i).expect("sidecar 应在册");
        assert!(meta.is_low_confidence(), "掌面触点应低置信度：{meta:?}");
        assert!(meta.is_primary == (i == 0));
    }

    // 抬起时不许合成点击 / 轻点。
    for (i, x) in xs.into_iter().enumerate() {
        let evs = route(
            &mut router,
            &node,
            touch(i as u64, x, 10.0, PointerPhase::Up, 100 + i as u64),
        );
        assert!(
            !evs.iter().any(|e| matches!(e, RoutedEvent::Click(_))),
            "掌面不该合成点击：{evs:?}"
        );
        assert!(
            !evs.iter().any(|e| matches!(e, RoutedEvent::Static(..))),
            "掌面不该合成轻点：{evs:?}"
        );
    }
}

/// `ManipulationEnded` 交接出可复用的 `InertiaState`（速度 px/秒）。
#[test]
fn inertia_state_after_manipulation_ended() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    route(
        &mut router,
        &node,
        touch(0, 40.0, 10.0, PointerPhase::Move, 16),
    );
    let evs = route(
        &mut router,
        &node,
        touch(0, 40.0, 10.0, PointerPhase::Up, 32),
    );

    assert!(
        evs.iter().any(|e| matches!(e, RoutedEvent::Inertia(_))),
        "应同时产出可复用惯性事件：{evs:?}"
    );
    let mut inertia = router.last_inertia().expect("抬手后应有惯性状态");
    assert!(inertia.is_active());
    assert!(inertia.velocity_x() > 0.0, "右移 ⇒ 速度为正");
    assert!(inertia.tick(1.0 / 60.0).is_some(), "惯性应能推进内容");
    // 可观测面给出的是真实交接速度，不是伪造的 (0, 0)。
    let (vx, _) = router.observability().inertia_velocity().unwrap();
    assert_eq!(vx, inertia.velocity_x());
}

/// A26：触控命中按 `responsive::touch_px` 扩到最小目标；鼠标不扩。
#[test]
fn touch_hit_uses_min_target_rect() {
    // 20×20 的小控件：视觉矩形 0..20，触控热区扩到 40×40（-10..30）。
    //
    // ⚠ 必须是**子节点**：`layout()` 会把根按 bounds 铺满（layout.rs 的
    // 「根节点最终仍由 arrange 铺满 bounds」），拿 hitbox 直接当根会得到
    // 200×200 的视觉矩形 —— 那时鼠标本来就命中，测不出热区扩展的差别。
    let node = tree(
        &crate::element::Element::new(crate::id::NodeTag::Box)
            .with_key("root")
            .with(
                &crate::props::DIRECTION,
                crate::property::PropertyValue::direction(crate::layout::Direction::Horizontal),
            )
            .with(
                &crate::props::SPACING,
                crate::property::PropertyValue::float(0.0),
            )
            .with(
                &crate::props::PADDING,
                crate::property::PropertyValue::float(0.0),
            )
            .with_children([hitbox("small", 20.0, 20.0)]),
    );
    let probe = (25.0, 25.0); // 视觉矩形外、触控热区内

    let mut touch_router = InputRouter::new();
    let evs = route(
        &mut touch_router,
        &node,
        touch(0, probe.0, probe.1, PointerPhase::Down, 0),
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, RoutedEvent::Press(k) if k.as_name() == Some("small"))),
        "触控应命中扩大的热区：{evs:?}"
    );

    let mut mouse_router = InputRouter::new();
    let evs = route(
        &mut mouse_router,
        &node,
        mouse(0, probe.0, probe.1, PointerPhase::Down, 0),
    );
    assert!(
        !evs.iter().any(|e| matches!(e, RoutedEvent::Press(_))),
        "鼠标不该被扩大热区命中：{evs:?}"
    );
}

/// Cancel（A19）与 CaptureLost（A06）分别计数，互不串台。
#[test]
fn cancel_and_capture_lost_are_counted_separately() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Cancel, 16),
    );
    assert_eq!(router.cancelled_count(), 1);
    assert_eq!(router.capture_lost_count(), 0);

    route(
        &mut router,
        &node,
        touch(1, 60.0, 10.0, PointerPhase::Down, 32),
    );
    route(
        &mut router,
        &node,
        touch(1, 60.0, 10.0, PointerPhase::CaptureLost, 48),
    );
    assert_eq!(router.cancelled_count(), 1);
    assert_eq!(router.capture_lost_count(), 1);
}

/// sidecar 的主指针 / 帧号可观测，且 `active_pointers` 来自指针表。
#[test]
fn sidecar_primary_and_frame_ids_exposed_through_router() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(
        &mut router,
        &node,
        touch(4, 10.0, 10.0, PointerPhase::Down, 0),
    );
    route(
        &mut router,
        &node,
        touch(9, 60.0, 10.0, PointerPhase::Down, 16),
    );

    assert_eq!(router.active_pointers(), 2);
    let a = router.pointer_meta(4).unwrap();
    let b = router.pointer_meta(9).unwrap();
    assert!(a.is_primary && !b.is_primary);
    assert!(a.frame_id < b.frame_id);
    assert_eq!(router.pointer_metas().count(), 2);

    route(
        &mut router,
        &node,
        touch(4, 10.0, 10.0, PointerPhase::Up, 32),
    );
    assert_eq!(router.active_pointers(), 1);
    assert!(
        router.pointer_meta(9).unwrap().is_primary,
        "主指针抬起后应递补"
    );
}

/// 可观测面里的操作与焦点是真实值，不是占位符。
#[test]
fn observability_exposes_real_manipulation_and_focus() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    assert_eq!(
        router.observability().focused_key(),
        None,
        "未接线就是 None"
    );

    router.set_focused_key(Some(crate::id::ElementKey::Name("a")));
    assert_eq!(
        router.focused_key().map(|k| k.as_name().unwrap_or("")),
        Some("a")
    );

    route(
        &mut router,
        &node,
        touch(0, 10.0, 10.0, PointerPhase::Down, 0),
    );
    route(
        &mut router,
        &node,
        touch(0, 40.0, 10.0, PointerPhase::Move, 16),
    );
    let delta = router.last_manipulation().expect("拖动应记录操作增量");
    assert!(delta.translation_x > 0.0);
    assert_eq!(router.observability().last_gesture, None, "拖动不是轻点");

    router.reset();
    assert_eq!(router.focused_key(), None);
    assert!(router.last_inertia().is_none());
    assert_eq!(router.cancelled_count(), 0, "累计计数在 reset 后仍保留初值");
}
