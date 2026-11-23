//! tooltip 与声明式 hover 状态的纯逻辑门禁（不需要窗口 / GPU）。

use std::cell::RefCell;
use std::time::Duration;

use crate::context::Context;
use crate::element::Element;
use crate::frame::RenderFrame;
use crate::id::{ElementKey, NodeTag};
use crate::node::Node;
use crate::paint::{Command, DisplayList, Layer};
use crate::property::{PropertyKey, PropertyValue};
use crate::props;
use crate::text::NullEngine;
use crate::theme::Theme;
use crate::tooltip::{self, TOOLTIP_PROPERTY_NAME};

/// 应用自己声明的同名属性键（身份靠地址，与本 crate 的 `TOOLTIP` 不同）。
static APP_TOOLTIP: PropertyKey =
    PropertyKey::new(TOOLTIP_PROPERTY_NAME, PropertyValue::StaticStr(""));

fn engine() -> RefCell<NullEngine> {
    RefCell::new(NullEngine { char_width: 0.5 })
}

fn button(tooltip: Option<&'static str>) -> Element {
    let mut el = Element::new(NodeTag::Control)
        .with_key("btn")
        .with(&props::WIDTH, PropertyValue::float(40.0))
        .with(&props::HEIGHT, PropertyValue::float(20.0));
    if let Some(text) = tooltip {
        el = el.with(&APP_TOOLTIP, PropertyValue::StaticStr(text));
    }
    el
}

#[test]
fn tooltip_is_read_by_name_from_an_app_owned_key() {
    let element = button(Some("拍照"));
    let node = Node::from_element(&element);
    assert_eq!(tooltip::tooltip_text(&node), Some("拍照"));
    assert!(
        !std::ptr::eq(&APP_TOOLTIP, &tooltip::TOOLTIP),
        "两个键确实是两个不同的 static —— 证明读取靠的是名字而不是地址"
    );
}

#[test]
fn empty_and_missing_tooltip_are_ignored() {
    let missing = Node::from_element(&button(None));
    assert!(tooltip::tooltip_text(&missing).is_none());
    let empty = Node::from_element(&button(Some("")));
    assert!(tooltip::tooltip_text(&empty).is_none());
}

#[test]
fn append_emits_popup_quad_and_text() {
    let theme = Theme::dark();
    let engine = engine();
    let ctx = Context::with_engine(&theme, &engine);
    let node = Node::from_element(&button(Some("Save")));
    let target = tooltip::target_for(&node).expect("带 tooltip 的节点应能解析出目标");
    let mut list = DisplayList::new();

    tooltip::append(&mut list, &target, ctx, (200.0, 100.0));

    assert_eq!(list.len(), 2, "气泡 = 1 个 Quad + 1 个 Text");
    let layers: Vec<_> = list.iter().map(|item| item.key.layer).collect();
    assert!(layers.iter().all(|l| *l == Layer::Popup));
    assert!(list
        .iter()
        .any(|i| matches!(i.command, Command::Quad { .. })));
    assert!(list
        .iter()
        .any(|i| matches!(i.command, Command::Text { .. })));
    // Popup 的排序键必须压在内容之后。
    let popup_z = list.iter().map(|i| i.key.z).max().unwrap();
    assert!(popup_z > 0);
}

#[test]
fn render_frame_shows_tooltip_after_delay_and_hides_on_pointer_out() {
    let theme = Theme::dark();
    let engine = engine();
    let ctx = Context::with_engine(&theme, &engine);
    let element = button(Some("Save"));
    let mut cache = RenderFrame::new();
    // 测试里用零延迟，避免依赖墙上时钟；延迟本身的计时由下面那条断言覆盖。
    cache.set_tooltip_delay(Duration::ZERO);
    cache.set_hovered(Some(ElementKey::Name("btn")));

    let outcome = cache.frame(&element, ctx, (200.0, 100.0));
    assert!(matches!(
        outcome,
        crate::frame::FrameOutcome::Updated { .. }
    ));
    assert!(cache.tooltip_visible(), "延迟到点后 tooltip 应可见");
    assert!(
        cache.list().iter().any(|i| i.key.layer == Layer::Popup),
        "气泡命令必须进入本帧 DisplayList"
    );

    // 指针移出：下一帧必须把气泡撤掉。
    cache.set_hovered(None);
    cache.frame(&element, ctx, (200.0, 100.0));
    assert!(!cache.tooltip_visible());
    assert!(
        cache.list().iter().all(|i| i.key.layer != Layer::Popup),
        "pointer-out 后不该再有浮层气泡"
    );
}

#[test]
fn tooltip_wake_at_is_pending_only_for_hovered_elements_with_tooltip() {
    let mut cache = RenderFrame::new();
    assert!(cache.tooltip_wake_at().is_none(), "没有悬停时不请求唤醒");

    cache.set_hovered(Some(ElementKey::Name("other")));
    assert!(
        cache.tooltip_wake_at().is_none(),
        "悬停元素没有 tooltip 时不该空转"
    );
}

#[test]
fn tooltip_pending_requests_a_wakeup_and_due_state_clears_it() {
    let theme = Theme::dark();
    let engine = engine();
    let ctx = Context::with_engine(&theme, &engine);
    let element = button(Some("Save"));
    let mut cache = RenderFrame::new();
    // 很长的延迟：第一帧后仍在等，必须请求一次精确唤醒。
    cache.set_tooltip_delay(Duration::from_secs(3600));
    cache.set_hovered(Some(ElementKey::Name("btn")));
    cache.frame(&element, ctx, (200.0, 100.0));

    assert!(!cache.tooltip_visible());
    assert!(!cache.tooltip_due());
    assert!(cache.tooltip_wake_at().is_some(), "等待期间应请求一次唤醒");

    // 把延迟改成零，模拟「到点」；下一帧显示气泡后不再请求唤醒。
    cache.set_tooltip_delay(Duration::ZERO);
    cache.frame(&element, ctx, (200.0, 100.0));
    assert!(cache.tooltip_visible());
    assert!(!cache.tooltip_due());
    assert!(cache.tooltip_wake_at().is_none());

    cache.set_hovered(None);
    assert!(!cache.tooltip_due());
}

/// 记录 `Styler::apply` 当时看到的分类名：验证 hover 类在样式注入**之前**就位。
struct RecordingStyler(std::rc::Rc<std::cell::RefCell<Vec<Vec<&'static str>>>>);

impl crate::styler::Styler for RecordingStyler {
    fn apply(&mut self, root: &mut Node) {
        fn walk(node: &Node, seen: &mut Vec<Vec<&'static str>>) {
            if node.key().is_some() {
                seen.push(node.style_names().to_vec());
            }
            for child in node.children() {
                walk(child, seen);
            }
        }
        let mut seen = self.0.borrow_mut();
        seen.clear();
        walk(root, &mut seen);
    }
}

#[test]
fn hover_class_is_visible_to_the_styler_in_the_same_frame() {
    let theme = Theme::dark();
    let engine = engine();
    let ctx = Context::with_engine(&theme, &engine);
    let element = button(None);
    let mut cache = RenderFrame::new();
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    cache.set_styler(Box::new(RecordingStyler(seen.clone())));
    cache.set_hovered(Some(ElementKey::Name("btn")));

    cache.frame(&element, ctx, (200.0, 100.0));

    assert!(seen
        .borrow()
        .iter()
        .any(|names| names.contains(&crate::frame::HOVERED_CLASS)));
}

#[test]
fn hovered_element_gets_declarative_hover_class() {
    let theme = Theme::dark();
    let engine = engine();
    let ctx = Context::with_engine(&theme, &engine);
    let element = button(None);
    let mut cache = RenderFrame::new();
    cache.set_hovered(Some(ElementKey::Name("btn")));

    cache.frame(&element, ctx, (200.0, 100.0));

    let node = cache.node().expect("首帧应建树");
    let target = node.find(&ElementKey::Name("btn")).expect("按钮应存在");
    assert!(
        target.style_names().contains(&crate::frame::HOVERED_CLASS),
        "命中测试选中的元素应自动带 hovered 分类名"
    );
}
