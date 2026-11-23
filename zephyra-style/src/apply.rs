//! 把样式表应用到树上。
//!
//! # 时机：在 diff **之后**、在 layout **之前**
//!
//! 这是硬契约。`apply` 可能写布局键（标 `Dirty::Layout`），`FrameCache`
//! 会据此决定是否重排；见 core `frame` 与本模块的历史约束。

use std::collections::HashMap;
use std::sync::Arc;
use zephyra_core::id::NodeTag;
use zephyra_core::node::Node;
use zephyra_core::property::{PropertyKey, PropertyValue};

use crate::ir::{Combinator, Selector, StyleSheet};
use crate::state::{StateFlags, StateSelector, TreeContext};

type MatchOut = Arc<[(&'static PropertyKey, PropertyValue)]>;

/// 祖先链的紧凑表示（P1 组合器匹配用）。分类名都是 `&'static str`，复制便宜。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AncestorRef {
    tag: NodeTag,
    names: Box<[&'static str]>,
}

/// 命中缓存的完整键。除了原来的 `(tag, 分类名)`，还包含 P1 的伪状态位、
/// 树位置与祖先链——否则 `:hover` 规则会被普通规则的缓存结果污染。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MatchKey {
    names: Box<[&'static str]>,
    states: u16,
    index: usize,
    count: usize,
    ancestors: Box<[AncestorRef]>,
}

/// 从节点属性读出当前激活的伪状态位。
///
/// `CHECKED` 没有独立键；按 zstyle 既有语义用 `SELECTED` 代替（与控件层一致）。
fn active_states(node: &Node) -> StateFlags {
    use zephyra_core::props;

    fn is_true(node: &Node, key: &'static PropertyKey) -> bool {
        node.props()
            .lookup(key)
            .and_then(|(v, _)| v.get::<bool>())
            .unwrap_or(false)
    }

    let mut out = StateFlags::EMPTY;
    if is_true(node, &props::FOCUSED) {
        out.insert(StateFlags::FOCUSED);
    }
    if is_true(node, &props::FOCUSABLE) {
        out.insert(StateFlags::FOCUSABLE);
    }
    if is_true(node, &props::ACTIVATABLE) {
        out.insert(StateFlags::ACTIVATABLE);
    }
    if is_true(node, &props::SELECTED) {
        out.insert(StateFlags::SELECTED);
        out.insert(StateFlags::CHECKED);
    }
    if is_true(node, &props::DISABLED) {
        out.insert(StateFlags::DISABLED);
    }
    if is_true(node, &props::HOVERED) {
        out.insert(StateFlags::HOVERED);
    }
    if is_true(node, &props::PRESSED) {
        out.insert(StateFlags::PRESSED);
    }
    out
}

/// 组合器链匹配：链按「外层 → 内层」存放，当前节点对应链尾。
fn chain_matches(chain: &[(Combinator, Selector)], ancestors: &[AncestorRef]) -> bool {
    let mut at = ancestors.len();
    for (combinator, selector) in chain.iter().rev() {
        match combinator {
            Combinator::Child => {
                if at == 0 {
                    return false;
                }
                at -= 1;
                let a = &ancestors[at];
                if !selector.matches(a.tag, &a.names) {
                    return false;
                }
            }
            Combinator::Descendant => {
                let found = (0..at).rev().find(|&j| {
                    let a = &ancestors[j];
                    selector.matches(a.tag, &a.names)
                });
                match found {
                    Some(j) => at = j,
                    None => return false,
                }
            }
        }
    }
    true
}

/// 命中缓存：`(tag, 分类名)` → 命中的声明。
///
/// # 为什么分两层
///
/// 缓存的键必须**拥有**分类名（`Box<[&'static str]>`），但**查找不能分配**。
/// `HashMap` 的借用查找要求 `K: Borrow<Q>` 且 `Q` 能从 `&K` 借出 —— 组合键
/// `(NodeTag, Vec<..>)` 做不到（`Borrow` 不给元组实现，而自引用的借用键在
/// Rust 里也造不出来）。
///
/// 所以拆成「`NodeTag` → 该标签下的分类名表」两层：
/// 外层 `HashMap<NodeTag, _>` 的键是 `Copy` 枚举（查找零分配），
/// 内层是一张**短表**，线性扫 —— 同一标签下的分类名组合通常只有几个
/// （`nav-item selected` / `nav-item` / …），比一次堆分配便宜得多。
///
/// # 旧实现错在哪
///
/// 旧实现是 `HashMap<(NodeTag, Vec<&'static str>), _>`，查找前先
/// `s.names.clone()` —— 于是**每节点每次分配**。实测（gallery，release，
/// 稳态）这一处独占每帧 390 次分配中的约 88 次。
type MatchCache = HashMap<NodeTag, Vec<(MatchKey, MatchOut)>>;

impl StyleSheet {
    /// 把整份样式表应用到这棵子树。
    pub fn apply_all(&self, root: &mut Node) {
        self.apply_to(root);
    }

    /// 应用到一个节点及其全部后代（无匹配缓存）。
    pub fn apply_to(&self, node: &mut Node) {
        let mut s = Scratch {
            names: Vec::new(),
            want: Vec::new(),
        };
        self.apply_to_inner(node, &mut s, None, &[], 0, 1);
    }

    fn apply_to_inner(
        &self,
        node: &mut Node,
        s: &mut Scratch,
        mut cache: Option<&mut MatchCache>,
        ancestors: &[AncestorRef],
        index: usize,
        count: usize,
    ) {
        apply_node(self, node, s, cache.as_deref_mut(), ancestors, index, count);
        let mut below = ancestors.to_vec();
        below.push(AncestorRef {
            tag: node.tag(),
            names: node.style_names().into(),
        });
        let count = node.children().len();
        for (i, child) in node.children_mut().iter_mut().enumerate() {
            self.apply_to_inner(child, s, cache.as_deref_mut(), &below, i, count);
        }
    }

    /// 原有两参数入口：无状态、无树上下文（仅供既有测试使用）。
    #[cfg(test)]
    fn match_decls(
        &self,
        tag: NodeTag,
        names: &[&'static str],
    ) -> Vec<(&'static PropertyKey, PropertyValue)> {
        self.match_decls_with(tag, names, StateFlags::EMPTY, TreeContext::NONE, &[])
    }

    /// P1: 带伪状态、结构化位置与祖先链的匹配。
    fn match_decls_with(
        &self,
        tag: NodeTag,
        names: &[&'static str],
        active: StateFlags,
        ctx: TreeContext,
        ancestors: &[AncestorRef],
    ) -> Vec<(&'static PropertyKey, PropertyValue)> {
        let mut want: Vec<(&'static PropertyKey, PropertyValue)> = Vec::new();
        for rule in self.rules() {
            if rule.is_empty() {
                continue;
            }
            let stateful = StateSelector {
                base: rule.selector.clone(),
                require: rule.require,
                exclude: rule.exclude,
                structural: rule.structural.clone(),
            };
            if !stateful.matches(tag, names, active, ctx) {
                continue;
            }
            if !chain_matches(&rule.chain, ancestors) {
                continue;
            }
            for decl in &rule.declarations {
                match want.iter_mut().find(|(k, _)| std::ptr::eq(*k, decl.key)) {
                    Some(slot) => slot.1 = decl.value.clone(),
                    None => want.push((decl.key, decl.value.clone())),
                }
            }
        }
        want
    }
}

/// 让样式表能装进 [`zephyra_core::frame::FrameCache::set_styler`]。
pub struct SheetStyler {
    pub sheet: Arc<StyleSheet>,
    cache: MatchCache,
}

impl SheetStyler {
    pub fn new(sheet: Arc<StyleSheet>) -> Self {
        Self {
            sheet,
            cache: HashMap::new(),
        }
    }
}

impl From<Arc<StyleSheet>> for SheetStyler {
    fn from(sheet: Arc<StyleSheet>) -> Self {
        Self::new(sheet)
    }
}

impl std::ops::Deref for SheetStyler {
    type Target = StyleSheet;
    fn deref(&self) -> &Self::Target {
        &self.sheet
    }
}

impl zephyra_core::styler::Styler for SheetStyler {
    fn apply(&mut self, root: &mut Node) {
        let mut s = Scratch {
            names: Vec::new(),
            want: Vec::new(),
        };
        self.sheet
            .apply_to_inner(root, &mut s, Some(&mut self.cache), &[], 0, 1);
    }
}

/// 跨节点复用的暂存缓冲。
struct Scratch {
    names: Vec<&'static str>,
    want: Vec<(&'static PropertyKey, PropertyValue)>,
}

fn apply_node(
    sheet: &StyleSheet,
    node: &mut Node,
    s: &mut Scratch,
    cache: Option<&mut MatchCache>,
    ancestors: &[AncestorRef],
    index: usize,
    count: usize,
) {
    let tag = node.tag();
    s.names.clear();
    s.names.extend(node.style_names().iter().copied());
    let active = active_states(node);
    let ctx = TreeContext { index, count };

    if let Some(cache) = cache {
        // 外层按 `NodeTag` 哈希，内层线性扫完整键。键包含 P1 的状态位与树位置，
        // 所以 `:hover` / `:first-child` 规则不会与普通规则共用命中结果。
        let key = MatchKey {
            names: s.names.as_slice().into(),
            states: active.bits(),
            index,
            count,
            ancestors: ancestors.into(),
        };
        let bucket = cache.entry(tag).or_default();
        let hit = bucket.iter().position(|(k, _)| *k == key);
        let decls = match hit {
            Some(i) => bucket[i].1.clone(),
            None => {
                let out: MatchOut = Arc::from(
                    sheet
                        .match_decls_with(tag, &s.names, active, ctx, ancestors)
                        .into_boxed_slice(),
                );
                bucket.push((key, out.clone()));
                out
            }
        };
        for (key, value) in decls.iter() {
            // ⚠ 借用版：`PropertyValue::Filter` 持一个 `Vec<Filter>`，
            // 按值版在调用点就要克隆它 —— 那是一次堆分配，而 `apply` 每帧
            // 都把同一条规则再写一遍。
            node.set_styled_prop_ref(key, value);
        }
        node.retain_styled_props(|key| decls.iter().any(|(k, _)| std::ptr::eq(*k, key)));
    } else {
        s.want.clear();
        s.want
            .extend(sheet.match_decls_with(tag, &s.names, active, ctx, ancestors));
        for (key, value) in &s.want {
            node.set_styled_prop(key, value.clone());
        }
        node.retain_styled_props(|key| s.want.iter().any(|(k, _)| std::ptr::eq(*k, key)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zephyra_core::core::Color;
    use zephyra_core::diff::diff;
    use zephyra_core::element::Element;
    use zephyra_core::props;
    use zephyra_core::styler::Styler;

    use crate::ir::{Declaration, Selector, StyleRule};

    const RED: Color = Color::rgb(1.0, 0.0, 0.0);
    const BLUE: Color = Color::rgb(0.0, 0.0, 1.0);

    fn bg(selector: Selector, color: Color, order: u32) -> StyleRule {
        StyleRule::new(
            selector,
            vec![Declaration {
                key: &props::BACKGROUND,
                value: PropertyValue::color(color),
            }],
            order,
        )
    }

    fn bg_of(node: &Node) -> Option<Color> {
        node.props()
            .lookup(&props::BACKGROUND)
            .and_then(|(v, _)| v.get::<Color>())
    }

    #[test]
    fn match_decls_skips_non_matching_rules_and_keeps_the_matching_one() {
        let sheet = StyleSheet::from_rules(vec![
            StyleRule::new(Selector::named("a"), Vec::new(), 0),
            bg(Selector::tag(NodeTag::Box), Color::rgb(0.0, 1.0, 0.0), 1),
            bg(Selector::named("other"), BLUE, 2),
            bg(Selector::named("danger"), RED, 3),
        ]);

        let got = sheet.match_decls(NodeTag::Control, &["danger"]);
        assert_eq!(got.len(), 1, "只有最后一条命中");
        assert!(std::ptr::eq(got[0].0, &props::BACKGROUND));
        assert_eq!(got[0].1.get::<Color>(), Some(RED));

        let none = sheet.match_decls(NodeTag::Image, &[]);
        assert!(none.is_empty(), "类型与分类名都不符时一条都不该命中");
    }

    #[test]
    fn match_decls_upserts_repeated_keys_and_keeps_distinct_ones() {
        let sheet = StyleSheet::from_rules(vec![StyleRule::new(
            Selector::named("danger"),
            vec![
                Declaration {
                    key: &props::BACKGROUND,
                    value: PropertyValue::color(RED),
                },
                Declaration {
                    key: &props::WIDTH,
                    value: PropertyValue::float(10.0),
                },
                Declaration {
                    key: &props::BACKGROUND,
                    value: PropertyValue::color(BLUE),
                },
            ],
            0,
        )]);

        let got = sheet.match_decls(NodeTag::Control, &["danger"]);
        assert_eq!(got.len(), 2, "同一个键只占一个槽");
        let bg = got
            .iter()
            .find(|(k, _)| std::ptr::eq(*k, &props::BACKGROUND))
            .unwrap();
        assert_eq!(bg.1.get::<Color>(), Some(BLUE), "后写的覆盖先写的");
        let width = got
            .iter()
            .find(|(k, _)| std::ptr::eq(*k, &props::WIDTH))
            .unwrap();
        assert_eq!(width.1.get::<f32>(), Some(10.0));
    }

    #[test]
    fn cached_styler_hits_the_cache_and_follows_class_changes() {
        let sheet = StyleSheet::from_rules(vec![
            bg(Selector::named("danger"), RED, 0),
            bg(Selector::named("calm"), BLUE, 1),
        ]);
        // From<Arc<StyleSheet>> 与 Deref 都要可用。
        let mut styler = SheetStyler::from(Arc::new(sheet));
        assert_eq!(styler.rules().len(), 2);

        let mut node = Node::from_element(&Element::new(NodeTag::Control).style("danger"));
        styler.apply(&mut node); // miss：填缓存
        assert_eq!(bg_of(&node), Some(RED));
        styler.apply(&mut node); // hit：复用缓存
        assert_eq!(bg_of(&node), Some(RED));

        // 分类名变了 ⇒ 新键，必须重新匹配并把旧值拆掉。
        diff(&mut node, &Element::new(NodeTag::Control).style("calm"));
        styler.apply(&mut node);
        assert_eq!(bg_of(&node), Some(BLUE));
    }
}
