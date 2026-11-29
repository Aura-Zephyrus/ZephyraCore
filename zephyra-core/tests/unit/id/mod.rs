//! WP-B：`DomId` / 缓存槽 / diff 身份的回归测试。
//!
//! 所有输入都是确定性的：身份由显式根 id + 结构路径派生；1300 叶子的规模树
//! 与 WP-A 的 `tree_1300.zypui` 夹具同形，并校验该夹具的 FNV-1a64 指纹未被改动。
//! 本模块对 crate 私有字段不作假设，只用公开 API。

mod diff_identity_tests;
mod dom_id_tests;
mod parity_tests;
mod slot_tests;

use std::fmt::Write as _;

use crate::context::Context;
use crate::core::Rect;
use crate::element::Element;
use crate::id::{DomId, NodeTag};
use crate::node::Node;
use crate::paint::DisplayList;
use crate::property::PropertyValue;
use crate::props;
use crate::theme::Theme;
use crate::{layout, paint};

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn leaf(index: usize) -> Element {
    let tag = [
        NodeTag::Box,
        NodeTag::Text,
        NodeTag::Image,
        NodeTag::Control,
    ][index % 4];
    let mut el = Element::new(tag)
        .style(leak(format!("c{}", index % 97)))
        .with_key(leak(format!("n{index}")))
        .with(&props::WIDTH, PropertyValue::float(9.0))
        .with(&props::HEIGHT, PropertyValue::float(7.0))
        .with(
            &props::BACKGROUND,
            PropertyValue::color(crate::core::Color::rgb(0.2, 0.3, 0.4)),
        );
    if index.is_multiple_of(11) {
        el = el.with(&props::HOVERED, PropertyValue::bool(true));
    }
    if index.is_multiple_of(17) {
        el = el.with(&props::FOCUSED, PropertyValue::bool(true));
    }
    el
}

/// `groups` × 10 叶子的确定性树，根有显式 `DomId::root(1)`，于是所有后代身份
/// 都从结构路径派生（跨帧重建完全一致）。
pub(crate) fn stress_element(groups: usize) -> Element {
    let groups: Vec<Element> = (0..groups)
        .map(|g| {
            let children: Vec<Element> = (0..10).map(|j| leaf(g * 10 + j)).collect();
            Element::new(NodeTag::Box)
                .style(leak("group".to_string()))
                .with_children(children)
        })
        .collect();
    Element::new(NodeTag::Box)
        .style(leak("root".to_string()))
        .with_key("tree-root")
        .with_dom_id(DomId::root(1))
        .with_children(groups)
}

/// WP-A 夹具仍在、字节未变；规模测试用的是它的同形树。
pub(crate) fn wp_a_fixture_is_intact() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../zephyra-perf/fixtures/lazy_cache/tree_1300.zypui");
    let bytes = std::fs::read(&path)
        .unwrap_or_else(|e| panic!("missing WP-A fixture {}: {e}", path.display()));
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in &bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    assert_eq!(
        format!("{h:016x}"),
        "f3d9bdfce1cfd76b",
        "WP-A tree_1300.zypui hash drifted"
    );
}

pub(crate) fn count_nodes(node: &Node) -> usize {
    1 + node.children().iter().map(count_nodes).sum::<usize>()
}

pub(crate) fn collect_ids(node: &Node, out: &mut Vec<DomId>) {
    out.push(node.dom_id());
    for c in node.children() {
        collect_ids(c, out);
    }
}

/// 逐字段快照：**排除** cache_slot / epoch（它们正是缓存路径允许不同的地方），
/// 其余身份、结构、属性、脏标记与几何全部逐项比较。
pub(crate) fn field_snapshot(node: &Node, out: &mut String) {
    let _ = writeln!(
        out,
        "tag={:?}|dom_id={:?}|key={:?}|styles={:?}|props={:?}|dirty={:?}|moved={}|rect={:?}|subtree_layout={}",
        node.tag(),
        node.dom_id(),
        node.key(),
        node.style_names(),
        node.props(),
        node.dirty(),
        node.moved(),
        node.rect(),
        node.subtree_needs_layout(),
    );
    for c in node.children() {
        field_snapshot(c, out);
    }
}

pub(crate) fn laid_out_display_list(node: &mut Node) -> DisplayList {
    let theme = Theme::dark();
    let ctx = Context::new(&theme).with_icons(crate::icon::builtin());
    layout::layout(node, Rect::new(0.0, 0.0, 400.0, 400.0), ctx);
    let mut list = DisplayList::new();
    paint::render(node, ctx, &mut list);
    list
}
