//! 增量样式应用的纯逻辑（R2）。
//!
//! [`crate::frame::RenderFrame`] 每帧都把声明树对账成保留树，然后调用
//! `Styler::apply(root)`。对 1300+ 节点的页面，即使只有一个节点换了分类名，
//! 那一次调用仍会逐节点做规则匹配 —— 实测翻页帧的 `stage_style` 峰值
//! 约 29 ms。本模块把「哪些子树这一帧真的需要重新匹配」算出来，调用方据此
//! 把干净子树暂时换成廉价占位节点，`apply` 结束后原样挂回。
//!
//! # 判据：样式结果是输入的函数
//!
//! 样式匹配只取决于 `(tag, 分类名, 伪状态位, 兄弟位置, 祖先链)`。这些输入
//! 没变的节点，其 `Styled` 层属性必然与上一帧相同 —— 跳过匹配是安全的。
//! 此外，任何被 diff / apply / 外部钩子标脏的节点一律重新匹配（保守）。
//!
//! # 为什么用「占位节点」而不是给 `Styler` 加接口
//!
//! `Styler` 是 core 之外的实现（`zephyra-style` / 宿主的热重载包装），core
//! 不能要求它认识「脏子树」这个概念。占位替换只用到稳定的 `apply(&mut Node)`
//! 契约：节点的 key 是 `None`，测试可据此统计「真正被访问的业务节点」。
//! 占位节点保留兄弟位置与祖先链，所以 `:first-child` / 组合器选择器仍得到
//! 正确的 `index` / `count` / `ancestors`。
//!
//! # 与 P1 节点匹配缓存的关系（WP-C）
//!
//! 样式匹配结果现在挂在 `Node.cache_slot` 的 payload 上（`zephyra_style::apply::MatchCache`），
//! 由 `DomId` + 样式代次 + [`crate::node::Node::epoch`] 三重约束。占位节点也有自己的
//! 槽：它只在 `apply` 期间存在，随摘下的子树一起被丢弃，因此永远不会把命中结果
//! 写回真实 DOM；真实节点挂回时其原有槽原样保留。本模块不解释 payload，只读
//! [`crate::node::Node::dirty`] 与样式输入指纹。

use crate::id::NodeTag;
use crate::node::{Dirty, Node};

/// 一个节点本帧的样式输入指纹。
///
/// 指纹相等 ⇒ 规则匹配的输入逐项相等 ⇒ `Styled` 层无需重写。
/// 字符串用静态字节内容做 FNV-1a，避免指针地址在不同构建间不稳定。
#[derive(Clone, Copy, PartialEq, Eq)]
struct StyleSig {
    tag: u8,
    names: u64,
    states: u16,
    index: u32,
    count: u32,
    /// 祖先链的紧凑折叠；包含每一层的 tag/names/states/位置。
    ancestors: u64,
    /// 动画输入的位型（progress 的 f32 位型 XOR play-state 位）。
    /// 相位一变指纹就变，干净子树不得被剪掉。
    anim_bits: u64,
}

fn fnv(bytes: impl Iterator<Item = u8>, seed: u64) -> u64 {
    let mut h = seed;
    for b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn names_hash(names: &[&'static str]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &name in names {
        h = fnv(name.as_bytes().iter().copied(), h);
        h ^= 0xff;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// 伪状态指纹。位号与 `zephyra-style` 的 `StateFlags` 不必一致 ——
/// 只要求「任一相关属性变化 ⇒ 指纹变化」，相等性比较全在本模块内完成。
fn state_bits(node: &Node) -> u16 {
    use crate::props;

    fn yes(node: &Node, key: &'static crate::property::PropertyKey) -> bool {
        node.props()
            .lookup(key)
            .and_then(|(v, _)| v.get::<bool>())
            .unwrap_or(false)
    }

    let mut bits = 0u16;
    if yes(node, &props::FOCUSED) {
        bits |= 1 << 0;
    }
    if yes(node, &props::FOCUSABLE) {
        bits |= 1 << 1;
    }
    if yes(node, &props::ACTIVATABLE) {
        bits |= 1 << 2;
    }
    if yes(node, &props::SELECTED) {
        bits |= 1 << 3;
        // zstyle 的 `checked` 是 `selected` 的同义位。
        bits |= 1 << 4;
    }
    if yes(node, &props::DISABLED) {
        bits |= 1 << 5;
    }
    if yes(node, &props::HOVERED) {
        bits |= 1 << 6;
    }
    // C09: the touch contact visual (`:contact` in zephyra-style) is an alias
    // of this bit — no second column is needed. A contact node toggles
    // `props::PRESSED` while its pointer id is live, so this fingerprint is what
    // makes the incremental styler re-match it even when the node is not dirty.
    if yes(node, &props::PRESSED) {
        bits |= 1 << 7;
    }
    bits
}

/// 动画输入的位指纹。取 progress 的精确位型（不是量化档位），再 XOR 一个
/// play-state 位：暂停/恢复也算相位突变，不能命中上一帧的样式决策。
fn anim_bits(node: &Node) -> u64 {
    use crate::props;

    let progress = node
        .props()
        .lookup(&props::ANIMATION_PROGRESS)
        .and_then(|(v, _)| v.get::<f32>())
        .unwrap_or(0.0);
    let playing = node
        .props()
        .lookup(&props::ANIMATION_PLAY_STATE)
        .and_then(|(v, _)| v.get::<bool>())
        .unwrap_or(true);
    (progress.to_bits() as u64) ^ u64::from(playing)
}

impl StyleSig {
    fn new(node: &Node, index: usize, count: usize, ancestors: u64) -> Self {
        Self {
            tag: node.tag() as u8,
            names: names_hash(node.style_names()),
            states: state_bits(node),
            index: index as u32,
            count: count as u32,
            ancestors,
            anim_bits: anim_bits(node),
        }
    }

    /// 传给子节点作为祖先链的一部分。
    fn chain(&self) -> u64 {
        let mut h = self.ancestors;
        h = h.wrapping_mul(0x0000_0100_0000_01b3) ^ (self.tag as u64);
        h = h.wrapping_mul(0x0000_0100_0000_01b3) ^ self.names;
        h = h.wrapping_mul(0x0000_0100_0000_01b3) ^ self.states as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3) ^ self.index as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3) ^ self.count as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3) ^ self.anim_bits;
        h
    }
}

/// 每帧重算的暂存缓冲（跨帧复用容量，稳态零分配）。
#[derive(Default)]
struct Scratch {
    sigs: Vec<StyleSig>,
    need: Vec<bool>,
    subtree_need: Vec<bool>,
    subtree_len: Vec<usize>,
}

impl Scratch {
    fn clear(&mut self) {
        self.sigs.clear();
        self.need.clear();
        self.subtree_need.clear();
        self.subtree_len.clear();
    }

    /// 深度优先遍历，写四个平行数组；下标即 DFS 序号。
    fn walk(
        node: &Node,
        index: usize,
        count: usize,
        parent_chain: u64,
        prev: &[StyleSig],
        force: bool,
        out: &mut Self,
    ) -> bool {
        let idx = out.sigs.len();
        let sig = StyleSig::new(node, index, count, parent_chain);
        out.sigs.push(sig);
        out.need.push(false);
        out.subtree_need.push(false);
        out.subtree_len.push(1);

        let child_count = node.children().len();
        let chain = sig.chain();
        let mut any = false;
        for (i, child) in node.children().iter().enumerate() {
            let child_idx = out.subtree_len.len();
            any |= Self::walk(child, i, child_count, chain, prev, force, out);
            out.subtree_len[idx] += out.subtree_len[child_idx];
        }

        // 新节点（下标越界）/ 指纹变化 / 任何来源标脏，都要重新匹配。
        let self_need =
            force || idx >= prev.len() || prev[idx] != sig || node.dirty() != Dirty::None;
        out.need[idx] = self_need;
        any |= self_need;
        out.subtree_need[idx] = any;
        any
    }
}

/// 跨帧的样式输入缓存。
#[derive(Default)]
pub(super) struct StyleCache {
    /// 上一次**真正应用过**的样式输入指纹（DFS 序）。
    prev: Vec<StyleSig>,
    scratch: Scratch,
}

impl StyleCache {
    /// 计算本帧的增量判据。`force` 为真时所有节点都要重新匹配。
    pub(super) fn analyze(&mut self, root: &Node, force: bool) {
        self.scratch.clear();
        Scratch::walk(root, 0, 1, 0, &self.prev, force, &mut self.scratch);
    }

    /// 应用成功后把本帧指纹提交为「上一次」。
    pub(super) fn commit(&mut self) {
        std::mem::swap(&mut self.prev, &mut self.scratch.sigs);
    }

    fn scratch(&self) -> &Scratch {
        &self.scratch
    }
}

/// 被临时摘下的子树（连同它的 DFS 路径，用于原样挂回）。
pub(super) struct Detached {
    path: Box<[usize]>,
    node: Node,
}

fn placeholder() -> Node {
    // 廉价、无 key、无分类名的 Box：规则集里针对 Box 的通用声明可能在它身上
    // 命中，但那只是几写入，随后整个占位节点被丢弃。
    Node::from_element(&crate::element::Element::new(NodeTag::Box))
}

fn prune(
    node: &mut Node,
    scratch: &Scratch,
    cursor: &mut usize,
    path: &mut Vec<usize>,
    out: &mut Vec<Detached>,
) {
    *cursor += 1;
    let child_count = node.children().len();
    for i in 0..child_count {
        path.push(i);
        let child_at = *cursor;
        if !scratch.subtree_need[child_at] {
            // 整棵子树干净：摘下并跳过其全部 DFS 槽位。
            *cursor += scratch.subtree_len[child_at];
            let taken = std::mem::replace(&mut node.children_mut()[i], placeholder());
            out.push(Detached {
                path: path.clone().into_boxed_slice(),
                node: taken,
            });
        } else {
            prune(&mut node.children_mut()[i], scratch, cursor, path, out);
        }
        path.pop();
    }
}

/// 只把需要重新匹配的节点交给 `Styler`，其余子树原样保留 `Styled` 层。
pub(super) fn apply_incremental(
    root: &mut Node,
    styler: &mut dyn crate::styler::Styler,
    cache: &StyleCache,
    detached: &mut Vec<Detached>,
) {
    let scratch = cache.scratch();
    detached.clear();
    let mut cursor = 0usize;
    let mut path = Vec::new();
    prune(root, scratch, &mut cursor, &mut path, detached);

    styler.apply(root);

    for d in detached.drain(..) {
        let mut at: &mut Node = &mut *root;
        for &i in d.path.iter() {
            at = &mut at.children_mut()[i];
        }
        *at = d.node;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::Context;
    use crate::diff::diff;
    use crate::element::Element;
    use crate::styler::Styler;
    use crate::theme::Theme;

    struct Probe {
        visited: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
    }

    impl Styler for Probe {
        fn apply(&mut self, root: &mut Node) {
            fn walk(node: &mut Node, seen: &mut Vec<String>) {
                if let Some(k) = node.key() {
                    seen.push(k.to_string());
                }
                for child in node.children_mut() {
                    walk(child, seen);
                }
            }
            let mut seen = self.visited.borrow_mut();
            seen.clear();
            walk(root, &mut seen);
        }
    }

    fn tree() -> Element {
        Element::new(NodeTag::Box).with_key("root").with_children([
            Element::new(NodeTag::Box)
                .with_key("left")
                .with_children([Element::new(NodeTag::Control)
                    .with_key("target")
                    .style("rest")]),
            Element::new(NodeTag::Box)
                .with_key("right")
                .with_children([Element::new(NodeTag::Control).with_key("other")]),
        ])
    }

    #[test]
    fn clean_subtrees_are_not_visited_by_the_styler() {
        let theme = Theme::dark();
        let _ctx = Context::new(&theme);
        let el = tree();
        let mut node = Node::from_element(&el);
        diff(&mut node, &el);
        crate::node::clear_dirty(&mut node);

        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut cache = StyleCache::default();
        cache.analyze(&node, true);
        let mut probe = Probe {
            visited: seen.clone(),
        };
        let mut detached = Vec::new();
        apply_incremental(&mut node, &mut probe, &cache, &mut detached);
        cache.commit();
        assert_eq!(seen.borrow().len(), 5, "首帧应用全部节点");

        // 只改一个分类名：只有它、它的祖先与 root 应被访问；兄弟子树被摘下。
        let el2 = Element::new(NodeTag::Box).with_key("root").with_children([
            Element::new(NodeTag::Box)
                .with_key("left")
                .with_children([Element::new(NodeTag::Control)
                    .with_key("target")
                    .style("hovered")]),
            Element::new(NodeTag::Box)
                .with_key("right")
                .with_children([Element::new(NodeTag::Control).with_key("other")]),
        ]);
        diff(&mut node, &el2);
        cache.analyze(&node, false);
        apply_incremental(&mut node, &mut probe, &cache, &mut detached);
        let visited = seen.borrow().clone();
        assert!(
            visited.contains(&"target".to_string()),
            "分类名变化的节点必须重匹配"
        );
        assert!(
            !visited.contains(&"other".to_string()),
            "干净子树不该被 styler 访问: {visited:?}"
        );
        // 占位节点保留兄弟位置与祖先链，随后必须原样挂回。
        assert_eq!(
            node.children()[1].key().map(|k| k.to_string()),
            Some("right".to_string())
        );
    }

    /// C09: contact feedback is a style-input change, not a timer event. When a
    /// pointer goes down/up the contact node's `PRESSED` bit flips; the cache
    /// must re-match that node even if the diff left it `Dirty::None`.
    #[test]
    fn contact_pressed_bit_change_forces_style_rematch() {
        use crate::property::PropertyValue;
        use crate::props;

        fn contact_tree(pressed: bool) -> Element {
            Element::new(NodeTag::Box)
                .with_key("root")
                .with_children([Element::new(NodeTag::Box)
                    .with_key("touch-contact")
                    .with(&props::PRESSED, PropertyValue::bool(pressed))])
        }

        let theme = Theme::dark();
        let _ctx = Context::new(&theme);
        let mut node = Node::from_element(&contact_tree(true));
        diff(&mut node, &contact_tree(true));
        crate::node::clear_dirty(&mut node);

        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut cache = StyleCache::default();
        cache.analyze(&node, true);
        let mut probe = Probe {
            visited: seen.clone(),
        };
        let mut detached = Vec::new();
        apply_incremental(&mut node, &mut probe, &cache, &mut detached);
        cache.commit();
        assert!(seen.borrow().iter().any(|k| k == "touch-contact"));

        // Up/Cancel/CaptureLost: same tree shape, only PRESSED flips to false.
        diff(&mut node, &contact_tree(false));
        crate::node::clear_dirty(&mut node);
        cache.analyze(&node, false);
        apply_incremental(&mut node, &mut probe, &cache, &mut detached);
        assert!(
            seen.borrow().iter().any(|k| k == "touch-contact"),
            "PRESSED 位变化必须让接触点重新匹配（即使节点没有被标脏）"
        );
    }
}
