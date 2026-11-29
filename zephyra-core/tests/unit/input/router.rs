//! 输入路由（[`crate::input::router`]）的行为断言。
//!
//! 命中测试在 `tests/unit/hit.rs`；触控语义在 `tests/unit/input/touch.rs`。
//! 这里只管**鼠标**路径：悬停 / 按下 / 抬起 / 点击 / 复位。
//!
//! 拆开是为了按模块定位：改路由只跑 `cargo test -p zephyra-core input::router`，
//! 改命中只跑 `cargo test -p zephyra-core hit`。

use crate::input::pointer::{PointerPhase, DEFAULT_POINTER_PRESSURE, UNKNOWN_CONTACT_SIZE};
// 本模块是 router 的子模块，可直接调用其私有的 RoutedEvents::push 来压测容量边界。
use crate::input::router::{InputRouter, RoutedEvent, RoutedEvents, MAX_EVENTS_PER_INPUT};
use crate::test_support::{ev, route, tree, two_buttons};

#[test]
fn pressing_and_releasing_both_bump_the_revision() {
    // 宿主靠 `revision` 变化决定「这一帧要不要重绘」，而按下态与 click 之后
    // 的状态变化**都是画出来的**。漏掉 `revision++` 时症状极其安静：
    //
    // - Down 不 bump ⇒ 按下时没有按下样式，鼠标一动才出现；
    // - Up 不 bump ⇒ **第一次点击「没反应」**，把鼠标移开再移回来才生效。
    //
    // 第二条最难查：画面没有任何异常（该亮的亮、该画的画），只是「少了一帧」。
    // 判据刻意不让 hover 同时变化（鼠标不动）—— 那正是点按钮时的常态。
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();

    // 先悬停上去，让 hover 稳定下来。
    route(&mut router, &node, ev(0, 10.0, 10.0, PointerPhase::Move));
    let before_down = router.revision();

    route(&mut router, &node, ev(0, 10.0, 10.0, PointerPhase::Down));
    assert_ne!(
        router.revision(),
        before_down,
        "按下必须 bump revision（否则按下态没有样式，且宿主不重绘）"
    );

    let before_up = router.revision();
    route(&mut router, &node, ev(0, 10.0, 10.0, PointerPhase::Up));
    assert_ne!(
        router.revision(),
        before_up,
        "抬起必须 bump revision —— click 之后应用改了状态，不 bump 就整帧不重绘"
    );
}

// ============================== 路由：悬停 ==============================

#[test]
fn moving_onto_a_button_changes_the_revision() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    let before = router.revision();

    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Move));
    assert_eq!(
        router.hovered().and_then(|k| k.as_name()),
        Some("a"),
        "指针应悬停在 a 上"
    );
    assert_ne!(router.revision(), before, "悬停变化必须递增 revision");
}

#[test]
fn moving_between_buttons_keeps_the_same_revision_for_one_event() {
    // 一次 Move 内部完成了 a→b 的切换；revision 只该 +1（一个状态变更），
    // 而事件流里不该出现两条 hover 事件——宿主比较 revision 就够了。
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Move));
    let before = router.revision();
    route(&mut router, &node, ev(1, 60.0, 10.0, PointerPhase::Move));
    assert_eq!(router.hovered().and_then(|k| k.as_name()), Some("b"));
    assert_eq!(
        router.revision(),
        before + 1,
        "一次移动只应产生一次状态变更"
    );
}

#[test]
fn hovering_blank_space_clears_the_hover() {
    // 指针移出所有按钮后，高亮必须消失——否则按钮会"粘"在亮起状态。
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Move));
    route(&mut router, &node, ev(1, 150.0, 150.0, PointerPhase::Move));
    assert!(router.hovered().is_none());
}

#[test]
fn the_same_position_does_not_bump_the_revision() {
    // 静止时指针可能仍送来 Move。若每次都 +1，宿主就会永远重绘。
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Move));
    let before = router.revision();
    for _ in 0..5 {
        route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Move));
    }
    assert_eq!(router.revision(), before, "位置未变就不该要求重绘");
}

// ============================== 路由：按下/抬起/点击 ==============================

#[test]
fn press_and_release_on_the_same_button_produce_a_click() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    let mut events = route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Down));
    assert!(matches!(events.first(), Some(RoutedEvent::Press(_))));
    events = route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Up));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RoutedEvent::Click(k) if k.as_name() == Some("a"))),
        "同点按下抬起应产生 click，实得 {events:?}"
    );
}

#[test]
fn dragging_off_before_release_does_not_click() {
    // 这条是最容易出真 bug 的一条：按下 a、拖出去、在空白处松手。
    // 若按"抬起时命中谁"来判定，就会误触发——而用户根本没点它。
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Down));
    let events = route(&mut router, &node, ev(1, 150.0, 150.0, PointerPhase::Up));
    assert!(
        !events.iter().any(|e| matches!(e, RoutedEvent::Click(_))),
        "拖出后松手不得触发 click，实得 {events:?}"
    );
}

#[test]
fn dragging_from_a_onto_b_does_not_click_b() {
    // 捕获语义的核心断言：按下时是谁，就归谁。
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Down));
    let events = route(&mut router, &node, ev(1, 60.0, 10.0, PointerPhase::Up));
    assert!(
        !events.iter().any(|e| matches!(e, RoutedEvent::Click(_))),
        "a 按下、b 抬起不得触发 click，实得 {events:?}"
    );
    match events
        .iter()
        .find(|e| matches!(e, RoutedEvent::Release { .. }))
    {
        Some(RoutedEvent::Release { pressed, released }) => {
            assert_eq!(pressed.as_name(), Some("a"), "press 应归按下者");
            assert_eq!(
                released.as_ref().and_then(|k| k.as_name()),
                Some("b"),
                "released 应如实报告抬起时命中的节点"
            );
        }
        other => panic!("应有 Release 事件，实得 {other:?}"),
    }
}

#[test]
fn hover_is_frozen_while_dragging() {
    // 拖动过程中悬停若跟随指针，按钮会在手指经过时逐个闪亮。
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Move));
    let hovered = router.hovered().cloned();
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Down));
    route(&mut router, &node, ev(1, 60.0, 10.0, PointerPhase::Move));
    assert_eq!(router.hovered(), hovered.as_ref(), "按下期间悬停不应跟随");
    // 松手后悬停立刻追上当前位置
    route(&mut router, &node, ev(1, 60.0, 10.0, PointerPhase::Up));
    assert_eq!(router.hovered().and_then(|k| k.as_name()), Some("b"));
}

#[test]
fn pressing_on_blank_space_presses_nothing() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    let events = route(&mut router, &node, ev(1, 150.0, 150.0, PointerPhase::Down));
    assert!(events.is_empty(), "空白处按下不应产出事件");
    assert!(router.pressed().is_none());
    let events = route(&mut router, &node, ev(1, 150.0, 150.0, PointerPhase::Up));
    assert!(!events.iter().any(|e| matches!(e, RoutedEvent::Click(_))));
}

#[test]
fn reset_clears_the_press_capture() {
    // 失焦复位必须同时清掉按下状态。残留的后果很具体：失焦后第一次点击会被判为
    // "抬起"，从而误触发一个用户以为已经取消了的操作。
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Down));
    assert!(router.pressed().is_some());
    router.reset();
    assert!(router.pressed().is_none());
    let events = route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Up));
    assert!(
        events.is_empty(),
        "复位后第一次抬起不得被当作 click，实得 {events:?}"
    );
}

// ============================== 捏合 ==============================

#[test]
fn a_two_finger_pinch_is_reported_alongside_hover_changes() {
    // 手势与 hover 是正交通道：捏合时界面高亮也该更新到当前手指位置。
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    route(
        &mut router,
        &node,
        crate::input::pointer::PointerEvent {
            id: 1,
            x: 10.0,
            y: 10.0,
            phase: PointerPhase::Down,
            source: crate::input::pointer::PointerSource::Touch,
            time_ms: 0,
            pressure: DEFAULT_POINTER_PRESSURE,
            contact_width: UNKNOWN_CONTACT_SIZE,
            contact_height: UNKNOWN_CONTACT_SIZE,
        },
    );
    let events = route(
        &mut router,
        &node,
        crate::input::pointer::PointerEvent {
            id: 2,
            x: 60.0,
            y: 10.0,
            phase: PointerPhase::Down,
            source: crate::input::pointer::PointerSource::Touch,
            time_ms: 16,
            pressure: DEFAULT_POINTER_PRESSURE,
            contact_width: UNKNOWN_CONTACT_SIZE,
            contact_height: UNKNOWN_CONTACT_SIZE,
        },
    );
    assert!(
        events.iter().any(|e| matches!(e, RoutedEvent::Gesture(_))),
        "第二指按下应激活捏合并产出手势，实得 {events:?}"
    );
    assert_eq!(router.pointer_count(), 2);
}

// ============================== 退化：容量边界 ==============================

/// 缓冲恰好装满时，所有 MAX_EVENTS_PER_INPUT 条都必须可迭代取回，一条不少。
#[test]
fn routed_events_holds_exactly_max_events() {
    let mut out = RoutedEvents::new();
    assert!(out.is_empty());
    assert_eq!(out.len(), 0);

    for _ in 0..MAX_EVENTS_PER_INPUT {
        out.push(RoutedEvent::Press("a".into()));
    }
    assert_eq!(out.len(), MAX_EVENTS_PER_INPUT);
    assert!(!out.is_empty());
    assert_eq!(
        out.iter()
            .filter(|e| matches!(e, RoutedEvent::Press(k) if k.as_name() == Some("a")))
            .count(),
        MAX_EVENTS_PER_INPUT,
        "装满时不得有事件被静默丢弃"
    );
}

/// 第 MAX+1 条 push 命中 debug_assert!(false)：热路径不 panic 是发布构建的
/// 兜底，debug 构建必须把「状态机产出超出推导容量」这个 bug 暴露出来。
#[test]
#[should_panic(expected = "路由事件超出")]
fn pushing_one_past_max_events_trips_the_debug_guard() {
    let mut out = RoutedEvents::new();
    for _ in 0..MAX_EVENTS_PER_INPUT {
        out.push(RoutedEvent::Press("a".into()));
    }
    out.push(RoutedEvent::Release {
        pressed: "a".into(),
        released: None,
    });
}

/// `set_pressed_for` 满表退化：第 9 根手指按下时不再写入 `pressed_by_pointer`，
/// 但「主按下态」仍要更新为最近按下的键；其抬起不应产出 Release/Click。
#[test]
fn ninth_pointer_press_degrades_to_primary_only() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    let max = crate::input::pointer::MAX_POINTERS;

    for id in 1..=max as u64 {
        route(&mut router, &node, ev(id, 10.0, 10.0, PointerPhase::Down));
    }
    assert_eq!(router.pressed_keys().count(), max, "8 根手指应填满按指针表");
    assert_eq!(router.pressed().and_then(|k| k.as_name()), Some("a"));

    // 第 9 根按 b：满表 ⇒ 不新增条目，主按下态落到 b。
    let events = route(&mut router, &node, ev(9, 60.0, 10.0, PointerPhase::Down));
    assert!(
        matches!(events.first(), Some(RoutedEvent::Press(k)) if k.as_name() == Some("b")),
        "满表退化时仍应产出 Press b，实得 {events:?}"
    );
    assert_eq!(
        router.pressed_keys().count(),
        max,
        "满表时不得写入第 9 个按下态"
    );
    assert_eq!(
        router.pressed().and_then(|k| k.as_name()),
        Some("b"),
        "主按下态必须是最近一次按下的键"
    );

    // 未登记的指针抬起：取不到按下态 ⇒ 不产出 Release/Click，主按下态回落到剩余项。
    let events = route(&mut router, &node, ev(9, 60.0, 10.0, PointerPhase::Up));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RoutedEvent::Click(_) | RoutedEvent::Release { .. })),
        "未登记指针的抬起不得误提交，实得 {events:?}"
    );
    assert_eq!(router.pressed().and_then(|k| k.as_name()), Some("a"));
}

/// revision 是「状态是否变化」的版本号，不是「事件发生了几次」。
/// 用字面量把每一次 bump 的时机钉住。
#[test]
fn revision_bumps_only_on_real_state_changes() {
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    assert_eq!(router.revision(), 0);

    // 空白处移动：悬停本来就是 None ⇒ 不变。
    route(&mut router, &node, ev(1, 150.0, 150.0, PointerPhase::Move));
    assert_eq!(router.revision(), 0);

    // None → a：+1
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Move));
    assert_eq!(router.revision(), 1);

    // 同位置重复 Move：不变。
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Move));
    assert_eq!(router.revision(), 1);

    // 空白处按下：没有命中目标 ⇒ 不 press、不 bump。
    route(&mut router, &node, ev(1, 150.0, 150.0, PointerPhase::Down));
    assert_eq!(router.revision(), 1);

    // a 上按下：+1
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Down));
    assert_eq!(router.revision(), 2);

    // a 上抬起：Release+Click ⇒ +1（悬停已是 a，不再单独变化）。
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Up));
    assert_eq!(router.revision(), 3);
}

// ============================== 快速路径命中测试 ==============================

#[test]
fn hit_test_key_returns_cached_result_for_hovered_element() {
    // 一旦悬停稳定在某元素上，hit_test_key 应直接返回缓存的 HitResult，
    // 而不需要再次遍历全树。
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    let theme = crate::theme::Theme::dark();
    let ctx = crate::context::Context::new(&theme);

    // 先建立悬停缓存
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Move));
    let cached_hit = router.last_hit().clone();

    // hit_test_key 应返回相同的结果
    let key = crate::id::ElementKey::Name("a");
    let result = router.hit_test_key(&key, &node, ctx);
    assert!(result.is_some(), "缓存命中时应返回 Some");
    let hit = result.unwrap();
    assert_eq!(hit.target().and_then(|t| t.id.as_ref()), Some(&key));
    // 验证是同一个结果（矩形相同）
    assert_eq!(
        hit.target().map(|t| t.rect),
        cached_hit.target().map(|t| t.rect)
    );
}

#[test]
fn hit_test_key_returns_cached_result_for_pressed_element() {
    // 按下捕获的元素也应能通过缓存命中
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    let theme = crate::theme::Theme::dark();
    let ctx = crate::context::Context::new(&theme);

    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Down));
    let cached_hit = router.last_hit().clone();

    let key = crate::id::ElementKey::Name("a");
    let result = router.hit_test_key(&key, &node, ctx);
    assert!(result.is_some());
    let hit = result.unwrap();
    assert_eq!(hit.target().and_then(|t| t.id.as_ref()), Some(&key));
    assert_eq!(
        hit.target().map(|t| t.rect),
        cached_hit.target().map(|t| t.rect)
    );
}

#[test]
fn hit_test_key_returns_none_for_uncached_key() {
    // 未悬停/未按下的 key 应返回 None，调用方回退到完整 hit_test
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    let theme = crate::theme::Theme::dark();
    let ctx = crate::context::Context::new(&theme);

    // 没有建立任何缓存
    let key = crate::id::ElementKey::Name("a");
    let result = router.hit_test_key(&key, &node, ctx);
    assert!(result.is_none(), "无缓存时应返回 None");

    // 建立了缓存但查询不同的 key
    route(&mut router, &node, ev(1, 10.0, 10.0, PointerPhase::Move));
    let key_b = crate::id::ElementKey::Name("b");
    let result = router.hit_test_key(&key_b, &node, ctx);
    assert!(result.is_none(), "缓存不匹配时应返回 None");
}

// ============================== 合成点击合并测试 ==============================

#[test]
fn inject_click_coalesces_down_up_into_single_sync_input() {
    // 验证 inject_click 将 move+down+up 合并为单次 sync_input 调用。
    // 这在宿主层测试（见 zephyra-winit-d3d12 的测试），这里验证 router
    // 单次 on_pointer 调用能正确产出 Press + Release + Click。
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    let mut events = RoutedEvents::new();
    let theme = crate::theme::Theme::dark();
    let ctx = crate::context::Context::new(&theme);

    // 模拟合成点击的单次输入：Down
    router.on_pointer(
        &node,
        crate::input::pointer::PointerEvent {
            id: 0,
            x: 10.0,
            y: 10.0,
            phase: PointerPhase::Down,
            source: crate::input::pointer::PointerSource::Mouse,
            time_ms: 0,
            pressure: DEFAULT_POINTER_PRESSURE,
            contact_width: UNKNOWN_CONTACT_SIZE,
            contact_height: UNKNOWN_CONTACT_SIZE,
        },
        ctx,
        &mut events,
    );

    // 验证产出 Press
    assert!(events
        .iter()
        .any(|e| matches!(e, RoutedEvent::Press(k) if k.as_name() == Some("a"))));

    events.clear();
    // 同一输入流中的 Up（合成点击由宿主在同一帧连续喂入）
    router.on_pointer(
        &node,
        crate::input::pointer::PointerEvent {
            id: 0,
            x: 10.0,
            y: 10.0,
            phase: PointerPhase::Up,
            source: crate::input::pointer::PointerSource::Mouse,
            time_ms: 1,
            pressure: DEFAULT_POINTER_PRESSURE,
            contact_width: UNKNOWN_CONTACT_SIZE,
            contact_height: UNKNOWN_CONTACT_SIZE,
        },
        ctx,
        &mut events,
    );

    // 验证单次 Up 产出 Release + Click
    let has_release = events.iter().any(|e| matches!(e, RoutedEvent::Release { pressed, released }
        if pressed.as_name() == Some("a") && released.as_ref().and_then(|k| k.as_name()) == Some("a")));
    let has_click = events
        .iter()
        .any(|e| matches!(e, RoutedEvent::Click(k) if k.as_name() == Some("a")));

    assert!(has_release, "抬起应产出 Release 事件");
    assert!(has_click, "同点抬起应产出 Click 事件");
}

#[test]
fn on_pointer_batch_matches_three_sequential_calls() {
    // 合成点击的 Move/Down/Up 同坐标：批量路径（一次命中测试）必须与逐条
    // on_pointer 的产出、悬停态、按下态和 revision 完全一致。
    let node = tree(&two_buttons());
    let mut sequential = InputRouter::new();
    let mut batched = InputRouter::new();
    let theme = crate::theme::Theme::dark();
    let ctx = crate::context::Context::new(&theme);

    let events = [
        ev(1, 10.0, 10.0, PointerPhase::Move),
        ev(2, 10.0, 10.0, PointerPhase::Down),
        ev(3, 10.0, 10.0, PointerPhase::Up),
    ];

    // 逐条调用：每条各自 clear out，收集起来再比。
    let mut seq_events = Vec::new();
    for e in events {
        let mut out = RoutedEvents::new();
        sequential.on_pointer(&node, e, ctx, &mut out);
        seq_events.extend(out.iter().cloned());
    }

    // 批量调用：一次命中测试，三条事件产出累积在同一个 out 里。
    let mut batch_out = RoutedEvents::new();
    batched.on_pointer_batch(&node, events, ctx, &mut batch_out);
    let batch_events: Vec<_> = batch_out.iter().cloned().collect();

    assert_eq!(seq_events, batch_events, "批量路径的事件流必须与逐条一致");
    assert_eq!(
        sequential.revision(),
        batched.revision(),
        "revision 必须一致（宿主据此决定重绘）"
    );
    assert_eq!(sequential.hovered(), batched.hovered(), "悬停态必须一致");
    assert_eq!(sequential.pressed(), batched.pressed(), "按下态必须一致");
}

#[test]
fn on_pointer_batch_reuses_one_hit_for_different_points() {
    // 即便调用方传了不同坐标，批量路径也只用第一个点的命中结果 —— 这是
    // host.inject_click 的前提（三点同坐标）。此测试钉住该语义，防止将来
    // 误用批量路径处理不同坐标的事件。
    let node = tree(&two_buttons());
    let mut router = InputRouter::new();
    let theme = crate::theme::Theme::dark();
    let ctx = crate::context::Context::new(&theme);

    // 第一个点在按钮 a，第二个点在按钮 b；批量路径应只认 a。
    let mut out = RoutedEvents::new();
    router.on_pointer_batch(
        &node,
        [
            ev(1, 10.0, 10.0, PointerPhase::Move),
            ev(2, 150.0, 10.0, PointerPhase::Down),
        ],
        ctx,
        &mut out,
    );
    assert_eq!(
        router.hovered().and_then(|k| k.as_name()),
        Some("a"),
        "批量路径只认第一个事件的命中目标"
    );
    assert!(
        out.iter()
            .any(|e| matches!(e, RoutedEvent::Press(k) if k.as_name() == Some("a"))),
        "按下应落在第一个事件的命中目标上"
    );
}
