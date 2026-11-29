//! 把样式表应用到树上。
//!
//! # 时机：在 diff **之后**、在 layout **之前**
//!
//! 这是硬契约。`apply` 可能写布局键（标 `Dirty::Layout`），`FrameCache`
//! 会据此决定是否重排；见 core `frame` 与本模块的历史约束。
//!
//! # P1 索引路径与全量 oracle（§4.1）
//!
//! 生产路径有两条，共用同一份 IR：
//!
//! | 入口 | 匹配实现 | 用途 |
//! |---|---|---|
//! | [`StyleSheet::apply_all`] / [`StyleSheet::apply_to`] | [`StyleSheet::match_decls_full`] | 旧全扫描，保留为 debug oracle |
//! | `SheetStyler::apply`（`Styler` trait） | [`StyleSheet::match_decls_indexed`] | [`crate::ir::RuleIndex`] 候选 + 借用精确过滤 |
//!
//! 两条路径的声明 upsert 顺序完全相同（按规则下标的 (specificity, order) 升序，
//! 同键后写覆盖），所以结果逐字节相等。对拍入口是
//! [`StyleSheet::debug_verify_indexed_matches_full`]，测试对 3k/10k/30k 规则表
//! 与 1300 节点树逐节点调用它。
//!
//! # `MatchCache` 住在节点上（§4.3）
//!
//! 旧实现把 `HashMap<NodeTag, Vec<_>>` 挂在 `SheetStyler` 上，所有节点共享。
//! 现在缓存物理挂在 `Node.cache_slot` 的 `Box<dyn Any + Send>` payload 里：
//! 每个节点一条，天然 1:1 绑定 `DomId`；core 只认 `epoch`，payload 由本模块
//! `downcast_mut` 解释。失效由 WP-B 的 `Node::invalidate_cache` 统一收口。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use zephyra_core::id::{DomId, NodeTag};
use zephyra_core::node::{Node, NodeCacheSlot};
use zephyra_core::property::{PropertyKey, PropertyValue};

use crate::ir::{Combinator, Selector, StyleSheet, TailRequirements};
use crate::state::{StateFlags, StateSelector, TreeContext};

/// 一条规则的命中声明列表（按属性键 upsert 后的结果）。
pub type MatchOut = Arc<[(&'static PropertyKey, PropertyValue)]>;

/// 祖先链的紧凑表示（P1 组合器匹配用）。分类名都是 `&'static str`，复制便宜。
///
/// ⚠️ 尾部复合选择器的 `:hover` / `:first-child` / `:not(.x)` 必须在这位祖先
/// **自己**的上下文上求值（A1 的 `compound_matches` 语义），所以这里除了 tag /
/// names 还要带上它当时的状态位与兄弟上下文；三者都是 `Copy`，不增加堆分配。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AncestorRef {
    /// 祖先的类型标签。
    pub tag: NodeTag,
    /// 祖先的分类名（拥有副本，供缓存键长期持有）。
    pub names: Box<[&'static str]>,
    /// 祖先当时的激活伪状态位。
    pub states: StateFlags,
    /// 祖先在自己兄弟中的 0-based 下标。
    pub index: u32,
    /// 祖先的兄弟总数（含自己）。
    pub count: u32,
}

impl AncestorRef {
    /// 无状态、无结构化上下文的祖先（兼容旧的调用点/调试用法）。
    pub fn new(tag: NodeTag, names: &[&'static str]) -> Self {
        Self {
            tag,
            names: names.into(),
            states: StateFlags::EMPTY,
            index: 0,
            count: 0,
        }
    }

    /// 带匹配时上下文的祖先；`apply` 的 DFS 用这个构造。
    pub fn with_context(
        tag: NodeTag,
        names: &[&'static str],
        states: StateFlags,
        ctx: TreeContext,
    ) -> Self {
        Self {
            tag,
            names: names.into(),
            states,
            index: ctx.index as u32,
            count: ctx.count as u32,
        }
    }

    /// 这一节祖先自己的兄弟上下文（`chain_matches` 用它求结构化伪类）。
    fn context(&self) -> TreeContext {
        TreeContext {
            index: self.index as usize,
            count: self.count as usize,
        }
    }
}

/// 缓存条目的输入快照。只有这些输入共同决定命中结果。
#[derive(Debug, Clone, PartialEq, Eq)]
struct MatchKey {
    names: Box<[&'static str]>,
    states: u16,
    index: u32,
    count: u32,
    ancestors: Box<[AncestorRef]>,
    /// 动画相位的精确位型（progress 的 f32 位型 XOR play-state 位）。
    /// 类名的量化档位不能代替它：同一档里 progress 仍在连续变化。
    anim_bits: u64,
    /// 当前样式 / 主题代次。换主题即使表代次没变也不得命中旧声明。
    theme_gen: u64,
}

/// 单节点缓存条目。
#[derive(Debug)]
struct MatchEntry {
    key: MatchKey,
    out: MatchOut,
}

/// 全局计数（供门禁与性能报告读取；测试取差值即可）。
static CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static CACHE_MISSES: AtomicU64 = AtomicU64::new(0);
static CACHE_STALE: AtomicU64 = AtomicU64::new(0);

/// `MatchCache` 计数快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MatchCacheStats {
    /// 命中节点缓存的次数。
    pub hits: u64,
    /// 重新匹配（冷填或输入变化）的次数。
    pub misses: u64,
    /// 因 epoch 不一致或样式代次不符而丢弃过期 payload 的次数。
    pub stale_rejected: u64,
}

/// 读取进程级匹配缓存计数。
pub fn match_cache_stats() -> MatchCacheStats {
    MatchCacheStats {
        hits: CACHE_HITS.load(Ordering::Relaxed),
        misses: CACHE_MISSES.load(Ordering::Relaxed),
        stale_rejected: CACHE_STALE.load(Ordering::Relaxed),
    }
}

/// 仅供测试把计数归零（避免并行测试互相污染）。
pub fn reset_match_cache_stats() {
    CACHE_HITS.store(0, Ordering::Relaxed);
    CACHE_MISSES.store(0, Ordering::Relaxed);
    CACHE_STALE.store(0, Ordering::Relaxed);
}

/// 单个节点最多保留几组输入 → 命中结果的对应。动画按类量化时同一节点会轮换
/// 若干个分类名，留一个小窗口即可；再多就淘汰最老的，避免无界增长。
const MAX_ENTRIES_PER_NODE: usize = 16;

/// 节点自己的样式匹配缓存。存进 `Node.cache_slot.payload`，通过 `downcast_mut`
/// 取回。
///
/// # 键的三部分
///
/// - **`DomId`**：缓存物理上就挂在节点槽里，1:1 绑定 DOM；这里仍显式记下
///   `dom_id` 做二次校验，防止有人把别的节点的 payload 塞进来。
/// - **样式代次 `sheet_gen`**：热重载换表后代次不同，旧结果一律不命中。
/// - **volatile epoch**：WP-B 的 `Node::epoch()`。`set_volatile_prop` /
///   `invalidate_cache` 会清 payload 并 +1，过期结果不可能被读到。
#[derive(Debug)]
pub struct MatchCache {
    dom_id: DomId,
    sheet_gen: u64,
    entries: Vec<MatchEntry>,
    hits: u64,
    misses: u64,
}

impl MatchCache {
    /// 建一条空缓存。
    pub fn new(dom_id: DomId, sheet_gen: u64) -> Self {
        Self {
            dom_id,
            sheet_gen,
            entries: Vec::new(),
            hits: 0,
            misses: 0,
        }
    }

    /// 本缓存归属的 DOM 身份。
    pub fn dom_id(&self) -> DomId {
        self.dom_id
    }

    /// 本缓存对应的样式代次。
    pub fn sheet_gen(&self) -> u64 {
        self.sheet_gen
    }

    /// 条目的命中/未命中计数（节点级，便于精确断言缓存行为）。
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// 未命中次数。
    pub fn misses(&self) -> u64 {
        self.misses
    }

    /// 当前保留的输入组数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否一条都没缓存。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 本节点上的命中查询：线性扫短表，命中时**不分配**。
    #[allow(clippy::too_many_arguments)]
    fn lookup(
        &mut self,
        names: &[&'static str],
        states: u16,
        index: u32,
        count: u32,
        ancestors: &[AncestorRef],
        anim_bits: u64,
        theme_gen: u64,
    ) -> Option<MatchOut> {
        for entry in &mut self.entries {
            if entry.key.states == states
                && entry.key.index == index
                && entry.key.count == count
                && entry.key.names.as_ref() == names
                && entry.key.ancestors.as_ref() == ancestors
                && entry.key.anim_bits == anim_bits
                && entry.key.theme_gen == theme_gen
            {
                self.hits += 1;
                CACHE_HITS.fetch_add(1, Ordering::Relaxed);
                return Some(entry.out.clone());
            }
        }
        None
    }

    /// 冷填 / 输入变化后追加一条（upsert 顺序由调用方保证）。
    fn insert(&mut self, key: MatchKey, out: MatchOut) {
        self.misses += 1;
        CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
        if self.entries.len() >= MAX_ENTRIES_PER_NODE {
            self.entries.remove(0);
        }
        self.entries.push(MatchEntry { key, out });
    }
}

/// 动画输入的位指纹：progress 的精确 f32 位型 XOR 一个 play-state 位。
/// 它进入 [`MatchKey`]，所以同一类名下 progress 连续变化也不会命中旧声明。
fn animation_bits(node: &Node) -> u64 {
    use zephyra_core::props;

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

/// 一节链上的附加要求（`:hover` / `:first-child` / `:not(.x)`）是否在这位
/// 祖先**自己**身上成立。空要求时恒真，故旧规则语义逐位不变。
fn tail_accepts(req: &TailRequirements, a: &AncestorRef) -> bool {
    let ctx = a.context();
    req.excluded_names
        .iter()
        .all(|bad| !a.names.iter().any(|got| got == bad))
        && a.states.contains(req.require)
        && !a.states.intersects(req.exclude)
        && req.structural.iter().all(|s| ctx.matches_structural(s))
}

/// 组合器链匹配：链按「外层 → 内层」存放，当前节点对应链尾。
///
/// `requirements` 与 `chain` 按下标一一对应；每一节用它自己的状态位和兄弟
/// 上下文求值（A1 的 `complex_matches` / `compound_matches` 语义）。缺失的
/// 附加要求按空处理，因此 `with_extended` 的四参数调用方与 ZST1 v1 解码表
/// 完全不受影响。
fn chain_matches(
    chain: &[(Combinator, Selector)],
    requirements: &[TailRequirements],
    ancestors: &[AncestorRef],
) -> bool {
    let mut at = ancestors.len();
    for (link, (combinator, selector)) in chain.iter().enumerate().rev() {
        let req = requirements.get(link);
        let accepts = |a: &AncestorRef| {
            selector.matches(a.tag, &a.names) && req.is_none_or(|r| tail_accepts(r, a))
        };
        match combinator {
            Combinator::Child => {
                if at == 0 {
                    return false;
                }
                at -= 1;
                if !accepts(&ancestors[at]) {
                    return false;
                }
            }
            Combinator::Descendant => {
                let found = (0..at).rev().find(|&j| accepts(&ancestors[j]));
                match found {
                    Some(j) => at = j,
                    None => return false,
                }
            }
        }
    }
    true
}

/// 把一条规则的声明按属性键地址 upsert 进 `want`（**唯一**的层叠实现）。
fn upsert_declarations(
    want: &mut Vec<(&'static PropertyKey, PropertyValue)>,
    declarations: &[crate::ir::Declaration],
) {
    // A2 filter slot: `box-shadow` 现在占独立键（zstyle-compile 的 `BOX_SHADOW`，
    // key.name() == "BoxShadow"），不再别名到 FILTER。画出阴影的 getter 只读
    // FILTER，所以在这里把它的 drop-shadow 链**追加**进 FILTER 槽；后写的
    // `filter:` 因此不会再盖掉它。没有 box-shadow 的样式表走原来的 upsert
    // 路径，产物逐字节不变。
    let mut shadows: Vec<zephyra_core::filter::Filter> = Vec::new();
    for decl in declarations {
        if decl.key.name() == "BoxShadow" {
            if let Some(chain) = decl.value.get::<zephyra_core::filter::FilterChain>() {
                shadows.extend(chain.filters().iter().cloned());
            }
            continue;
        }
        match want.iter_mut().find(|(k, _)| std::ptr::eq(*k, decl.key)) {
            Some(slot) => slot.1 = decl.value.clone(),
            None => want.push((decl.key, decl.value.clone())),
        }
    }
    if !shadows.is_empty() {
        let key = &zephyra_core::props::FILTER;
        let mut merged: Vec<zephyra_core::filter::Filter> = want
            .iter()
            .find(|(k, _)| std::ptr::eq(*k, key))
            .and_then(|(_, v)| v.get::<zephyra_core::filter::FilterChain>())
            .map(|c| c.filters().to_vec())
            .unwrap_or_default();
        merged.extend(shadows);
        let value = PropertyValue::filter(zephyra_core::filter::FilterChain::new(merged));
        match want.iter_mut().find(|(k, _)| std::ptr::eq(*k, key)) {
            Some(slot) => slot.1 = value,
            None => want.push((key, value)),
        }
    }
}

impl StyleSheet {
    /// 把整份样式表应用到这棵子树（**全扫描 oracle 路径**，无缓存）。
    pub fn apply_all(&self, root: &mut Node) {
        self.apply_tree(root, false);
    }

    /// 应用到一个节点及其全部后代（**全扫描 oracle 路径**）。
    pub fn apply_to(&self, node: &mut Node) {
        self.apply_tree(node, false);
    }

    fn apply_tree(&self, root: &mut Node, cached: bool) {
        let mut s = Scratch::default();
        self.apply_to_inner(root, &mut s, &[], 0, 1, cached);
    }

    fn apply_to_inner(
        &self,
        node: &mut Node,
        s: &mut Scratch,
        ancestors: &[AncestorRef],
        index: usize,
        count: usize,
        cached: bool,
    ) {
        apply_node(self, node, s, ancestors, index, count, cached);
        let child_count = node.children().len();
        if self.capabilities().chains {
            // 只有真的存在组合器规则时才构造祖先链——旧实现每个节点都
            // `to_vec()` + `Box` 一次，绝大多数表根本用不上。
            let mut below = ancestors.to_vec();
            below.push(AncestorRef::with_context(
                node.tag(),
                node.style_names(),
                active_states(node),
                TreeContext { index, count },
            ));
            for (i, child) in node.children_mut().iter_mut().enumerate() {
                self.apply_to_inner(child, s, &below, i, child_count, cached);
            }
        } else {
            for (i, child) in node.children_mut().iter_mut().enumerate() {
                self.apply_to_inner(child, s, &[], i, child_count, cached);
            }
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

    /// **旧全量扫描**（§4.1 的 debug oracle）。保留原来逐规则克隆 `StateSelector`
    /// 的写法，使其独立于索引实现，便于发现索引漏报。
    pub fn match_decls_full(
        &self,
        tag: NodeTag,
        names: &[&str],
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
                excluded_names: rule.excluded_names.clone(),
                structural: rule.structural.clone(),
            };
            if !stateful.matches(tag, names, active, ctx) {
                continue;
            }
            if !chain_matches(&rule.chain, &rule.chain_requirements, ancestors) {
                continue;
            }
            upsert_declarations(&mut want, &rule.declarations);
        }
        want
    }

    /// **索引匹配**（生产路径）。候选来自 [`crate::ir::RuleIndex::candidates`]，按下标升序
    /// 去重后跑 `StateSelector::matches_ref` + `chain_matches` 精确过滤。
    pub fn match_decls_indexed(
        &self,
        tag: NodeTag,
        names: &[&'static str],
        active: StateFlags,
        ctx: TreeContext,
        ancestors: &[AncestorRef],
        candidates: &mut Vec<u32>,
    ) -> Vec<(&'static PropertyKey, PropertyValue)> {
        self.index().candidates(tag, names, candidates);
        let mut want: Vec<(&'static PropertyKey, PropertyValue)> = Vec::new();
        for &i in candidates.iter() {
            let rule = &self.rules()[i as usize];
            if rule.is_empty() {
                continue;
            }
            if !StateSelector::matches_ref_with_names(
                &rule.selector,
                rule.require,
                rule.exclude,
                &rule.structural,
                &rule.excluded_names,
                tag,
                names,
                active,
                ctx,
            ) {
                continue;
            }
            if !chain_matches(&rule.chain, &rule.chain_requirements, ancestors) {
                continue;
            }
            // R2 (WP-F): release sheets carry a lazy declaration store. The
            // declarations are the very same IR values — only the moment of
            // decoding moved to first match. Debug oracle sheets (and every
            // sheet built from_rules directly) use the in-memory IR.
            let decls = self.lazy_decls(i as usize).unwrap_or(&rule.declarations);
            upsert_declarations(&mut want, decls);
        }
        want
    }

    /// 供既有测试调用的便捷入口（走索引路径）。
    #[cfg(test)]
    fn match_decls_with(
        &self,
        tag: NodeTag,
        names: &[&'static str],
        active: StateFlags,
        ctx: TreeContext,
        ancestors: &[AncestorRef],
    ) -> Vec<(&'static PropertyKey, PropertyValue)> {
        let mut candidates = Vec::new();
        self.match_decls_indexed(tag, names, active, ctx, ancestors, &mut candidates)
    }

    /// 调试对拍：遍历整棵树，逐节点比较「索引匹配」与「全量扫描」的声明字节。
    ///
    /// 返回比较过的节点数；任何一处不同都返回带 DFS 路径的错误。测试在
    /// 3k/10k/30k 规则表 × 1300 节点树上调用本方法，`mismatches` 必须为 0。
    pub fn debug_verify_indexed_matches_full(&self, root: &Node) -> Result<usize, String> {
        fn walk(
            sheet: &StyleSheet,
            node: &Node,
            ancestors: &[AncestorRef],
            index: usize,
            count: usize,
            path: &mut Vec<usize>,
            compared: &mut usize,
        ) -> Result<(), String> {
            let names: Vec<&'static str> = node.style_names().to_vec();
            let active = active_states(node);
            let ctx = TreeContext { index, count };
            let full = sheet.match_decls_full(node.tag(), &names, active, ctx, ancestors);
            let mut candidates = Vec::new();
            let indexed = sheet.match_decls_indexed(
                node.tag(),
                &names,
                active,
                ctx,
                ancestors,
                &mut candidates,
            );
            if format!("{full:?}") != format!("{indexed:?}") {
                return Err(format!(
                    "index mismatch at {:?}: full={full:?} indexed={indexed:?}",
                    path
                ));
            }
            *compared += 1;

            let child_count = node.children().len();
            let mut below = ancestors.to_vec();
            below.push(AncestorRef::with_context(
                node.tag(),
                node.style_names(),
                active_states(node),
                TreeContext { index, count },
            ));
            for (i, child) in node.children().iter().enumerate() {
                path.push(i);
                walk(sheet, child, &below, i, child_count, path, compared)?;
                path.pop();
            }
            Ok(())
        }

        let mut compared = 0usize;
        walk(self, root, &[], 0, 1, &mut Vec::new(), &mut compared)?;
        Ok(compared)
    }
}

/// 让样式表能装进 [`zephyra_core::frame::FrameCache::set_styler`]。
pub struct SheetStyler {
    pub sheet: Arc<StyleSheet>,
}

impl SheetStyler {
    pub fn new(sheet: Arc<StyleSheet>) -> Self {
        Self { sheet }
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
        // 缓存已迁到节点上；这里不再持有任何跨节点状态。热重载替换 styler
        // 时新表的 `generation` 不同，节点上的旧结果会被自动拒绝。
        self.sheet.apply_tree(root, true);
    }
}

/// 跨节点复用的暂存缓冲。
#[derive(Default)]
struct Scratch {
    names: Vec<&'static str>,
    /// 规则索引候选集（每次查询复用容量，稳态零分配）。
    candidates: Vec<u32>,
}

fn apply_node(
    sheet: &StyleSheet,
    node: &mut Node,
    s: &mut Scratch,
    ancestors: &[AncestorRef],
    index: usize,
    count: usize,
    cached: bool,
) {
    let tag = node.tag();
    let dom_id = node.dom_id();
    let epoch = node.epoch();
    let gen = sheet.generation();
    // 相位与主题代次都进匹配键：类名档位无法表达同一档内连续变化的 progress。
    let anim_bits = animation_bits(node);
    let theme_gen = gen;
    let caps = sheet.capabilities();
    s.names.clear();
    s.names.extend(node.style_names().iter().copied());
    let active = active_states(node);
    let ctx = TreeContext { index, count };

    // capabilities 缩短缓存键：对应特性不可能出现时，把该维度归一。
    let key_states = if caps.states.is_empty() {
        0
    } else {
        active.bits()
    };
    let key_index = if caps.structural { index as u32 } else { 0 };
    let key_count = if caps.structural { count as u32 } else { 0 };
    let key_ancestors: &[AncestorRef] = if caps.chains { ancestors } else { &[] };

    // D10 / WP-F: release-only baked shortcut. `Node::baked_style_profile()`
    // returns `None` in debug builds on purpose, so the full oracle path stays
    // live and the baked-vs-runtime comparison can be asserted in tests.
    // Matching is skipped but the DFS below still visits every child.
    if let Some(profile) = node.baked_style_profile() {
        let decls: MatchOut = Arc::from(profile.declarations().to_vec().into_boxed_slice());
        for (key, value) in decls.iter() {
            node.set_styled_prop_ref(key, value);
        }
        node.retain_styled_props(|key| decls.iter().any(|(k, _)| std::ptr::eq(*k, key)));
        return;
    }

    let decls: MatchOut = if cached {
        let slot = node
            .cache_slot_mut()
            .get_or_insert_with(|| NodeCacheSlot::new(epoch));
        // state: 0=无 payload，1=有效，2=过期（epoch 或代次不符）。
        let mut state = 0u8;
        if slot.is_valid_for(epoch) {
            if let Some(payload) = slot.payload.as_mut() {
                if let Some(cache) = payload.downcast_mut::<MatchCache>() {
                    state = if cache.dom_id == dom_id && cache.sheet_gen == gen {
                        1
                    } else {
                        2
                    };
                }
            }
        } else if slot.payload.is_some() {
            state = 2;
        }
        if state == 2 {
            // WP-B 的 invalidate_cache 已清 payload；这里处理「代次不符」与
            // 「epoch 落后」两种残留，一律不读、直接丢弃。
            CACHE_STALE.fetch_add(1, Ordering::Relaxed);
            slot.payload = None;
        }

        let hit = if state == 1 {
            slot.payload
                .as_mut()
                .and_then(|p| p.downcast_mut::<MatchCache>())
                .and_then(|c| {
                    c.lookup(
                        &s.names,
                        key_states,
                        key_index,
                        key_count,
                        key_ancestors,
                        anim_bits,
                        theme_gen,
                    )
                })
        } else {
            None
        };

        match hit {
            Some(out) => out,
            None => {
                let out: MatchOut = Arc::from(
                    sheet
                        .match_decls_indexed(
                            tag,
                            &s.names,
                            active,
                            ctx,
                            key_ancestors,
                            &mut s.candidates,
                        )
                        .into_boxed_slice(),
                );
                let key = MatchKey {
                    names: s.names.as_slice().into(),
                    states: key_states,
                    index: key_index,
                    count: key_count,
                    ancestors: key_ancestors.into(),
                    anim_bits,
                    theme_gen,
                };
                if state == 1 {
                    if let Some(cache) = slot
                        .payload
                        .as_mut()
                        .and_then(|p| p.downcast_mut::<MatchCache>())
                    {
                        cache.insert(key, out.clone());
                    }
                } else {
                    let mut cache = MatchCache::new(dom_id, gen);
                    cache.insert(key, out.clone());
                    slot.payload = Some(Box::new(cache));
                    slot.epoch = epoch;
                }
                out
            }
        }
    } else {
        // 旧的完整路径：oracle 必须逐规则全扫，不能用索引。
        Arc::from(
            sheet
                .match_decls_full(tag, &s.names, active, ctx, ancestors)
                .into_boxed_slice(),
        )
    };

    for (key, value) in decls.iter() {
        // ⚠ 借用版：`PropertyValue::Filter` 持一个 `Vec<Filter>`，
        // 按值版在调用点就要克隆它 —— 那是一次堆分配，而 `apply` 每帧
        // 都把同一条规则再写一遍。
        node.set_styled_prop_ref(key, value);
    }
    node.retain_styled_props(|key| decls.iter().any(|(k, _)| std::ptr::eq(*k, key)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use zephyra_core::core::Color;
    use zephyra_core::diff::diff;
    use zephyra_core::element::Element;
    use zephyra_core::props;
    use zephyra_core::styler::Styler;

    use crate::ir::{Declaration, StyleRule};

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

    /// A2 filter slot：`box-shadow` 的专用键（core 注册，zstylec 映射同一指针）。
    const BOX_SHADOW: &PropertyKey = &props::BOX_SHADOW;

    /// A2：`box-shadow` 与后写的 `filter` 同规则共存时，drop-shadow 不能被盖掉，
    /// 且要合并进 FILTER 槽（getter 唯一的入口）。
    #[test]
    fn box_shadow_is_folded_into_filter_slot_without_being_clobbered() {
        use zephyra_core::filter::{Filter, FilterChain};

        let shadow = Filter::DropShadow {
            color: Color::rgba(0.0, 0.0, 0.0, 0.5),
            offset: zephyra_core::core::Point::new(0.0, 4.0),
            sigma: 8.0,
        };
        let blur = Filter::Blur {
            sigma_x: 2.0,
            sigma_y: 2.0,
        };
        let sheet = StyleSheet::from_rules(vec![StyleRule::new(
            Selector::tag(NodeTag::Box),
            vec![
                Declaration {
                    key: BOX_SHADOW,
                    value: PropertyValue::filter(FilterChain::single(shadow)),
                },
                Declaration {
                    key: &props::FILTER,
                    value: PropertyValue::filter(FilterChain::single(blur)),
                },
            ],
            0,
        )]);

        let got = sheet.match_decls(NodeTag::Box, &[]);
        let chain = got
            .iter()
            .find(|(k, _)| std::ptr::eq(*k, &props::FILTER))
            .and_then(|(_, v)| v.get::<FilterChain>())
            .expect("FILTER slot must carry both effects");
        assert_eq!(chain.filters().len(), 2, "drop-shadow 不能丢");
        assert!(matches!(chain.filters()[0], Filter::Blur { .. }));
        assert!(matches!(chain.filters()[1], Filter::DropShadow { .. }));
        assert!(
            got.iter().all(|(k, _)| !std::ptr::eq(*k, BOX_SHADOW)),
            "专用键不该再作为独立声明写进节点"
        );
    }

    /// A2 回归：没有 box-shadow 时，upsert 路径与输出逐字节不变。
    #[test]
    fn filter_only_rule_keeps_the_original_single_filter_chain() {
        use zephyra_core::filter::{Filter, FilterChain};
        let sheet = StyleSheet::from_rules(vec![StyleRule::new(
            Selector::tag(NodeTag::Box),
            vec![Declaration {
                key: &props::FILTER,
                value: PropertyValue::filter(FilterChain::single(Filter::Blur {
                    sigma_x: 3.0,
                    sigma_y: 3.0,
                })),
            }],
            0,
        )]);
        let got = sheet.match_decls(NodeTag::Box, &[]);
        assert_eq!(got.len(), 1);
        let chain = got[0].1.get::<FilterChain>().unwrap();
        assert_eq!(chain.filters().len(), 1);
    }

    fn cache_of(node: &Node) -> &MatchCache {
        node.cache_slot()
            .expect("cache slot")
            .payload
            .as_ref()
            .expect("payload")
            .downcast_ref::<MatchCache>()
            .expect("MatchCache")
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

    /// 模拟「迟到的异步结果」：payload 还在，但世代落后，必须被拒绝。
    #[test]
    fn late_result_with_old_epoch_is_rejected() {
        let sheet = Arc::new(StyleSheet::from_rules(vec![bg(
            Selector::named("a"),
            RED,
            0,
        )]));
        let mut styler = SheetStyler::from(sheet.clone());
        let mut node = Node::from_element(&Element::new(NodeTag::Control).style("a"));

        let epoch = node.epoch();
        let dom = node.dom_id();
        let gen = sheet.generation();
        let slot = node
            .cache_slot_mut()
            .get_or_insert_with(|| NodeCacheSlot::new(epoch));
        slot.epoch = epoch.wrapping_sub(1); // 结果属于上一世代
        slot.payload = Some(Box::new(MatchCache::new(dom, gen)));

        let before = match_cache_stats().stale_rejected;
        styler.apply(&mut node);
        assert!(
            match_cache_stats().stale_rejected > before,
            "旧 epoch 的结果必须被拒绝"
        );
        assert_eq!(bg_of(&node), Some(RED), "拒绝后必须重新匹配");
    }

    /// 索引路径必须与全量扫描在 state / structural / chain 混合规则上逐节点一致。
    #[test]
    fn index_matches_full_scan_on_extended_rules() {
        use crate::state::{Nth, StateFlags as SF, StructuralState};

        let sheet = StyleSheet::from_rules(vec![
            bg(Selector::named("base"), RED, 0),
            bg(Selector::named("hover"), BLUE, 1).with_extended(
                SF::HOVERED,
                SF::EMPTY,
                Vec::new(),
                Vec::new(),
            ),
            bg(Selector::named("odd"), BLUE, 2).with_extended(
                SF::EMPTY,
                SF::EMPTY,
                vec![StructuralState::NthChild(Nth::Odd)],
                Vec::new(),
            ),
            bg(Selector::named("child"), BLUE, 3).with_extended(
                SF::EMPTY,
                SF::EMPTY,
                Vec::new(),
                vec![(Combinator::Child, Selector::tag(NodeTag::Box))],
            ),
        ]);

        let root = Element::new(NodeTag::Box).style("base").with_children([
            Element::new(NodeTag::Control).style("base hover"),
            Element::new(NodeTag::Control).style("base odd"),
            Element::new(NodeTag::Control).style("base child"),
        ]);
        let node = Node::from_element(&root);
        let compared = sheet
            .debug_verify_indexed_matches_full(&node)
            .expect("索引与全量扫描必须逐节点一致");
        assert_eq!(compared, 4);
        assert!(sheet.capabilities().chains);
        assert!(sheet.capabilities().structural);
        assert!(!sheet.capabilities().states.is_empty());
    }

    /// WP-F: 烘焙短路必须与全量匹配逐字节等价，且 debug 也必须真正走到短路分支。
    ///
    /// 旧测试在 debug 下 `baked_style_profile()` 恒为 `None`，两边都退化为
    /// `match_decls_full`，断言恒真（"改了等于没改"）。这里用两个探针把
    /// tautology 拆掉：
    ///   1. 故意喂一个与全量结果**不同**的 profile，断言短路确实采用了它；
    ///      若短路被 cfg 屏蔽，节点会回到全量匹配的 RED，探针立即变红。
    ///   2. 喂与全量结果相同的 profile，断言两边属性/类名快照逐字节相等。
    #[test]
    fn baked_profile_skip_matches_runtime_apply() {
        let sheet = StyleSheet::from_rules(vec![
            bg(Selector::named("a"), RED, 0),
            bg(Selector::named("b"), BLUE, 1),
        ]);
        let full = sheet.match_decls_full(
            NodeTag::Control,
            &["a"],
            StateFlags::EMPTY,
            TreeContext::NONE,
            &[],
        );
        let make_node = || Node::from_element(&Element::new(NodeTag::Control).style("a"));
        let snapshot = |n: &Node| format!("{:?}|{:?}", n.props(), n.style_names());

        // 探针 1：短路分支真的执行（debug 下也必须如此）。
        let overridden = zephyra_core::layout::plan::BakedStyleProfile::new(
            1,
            vec![(&props::BACKGROUND, PropertyValue::color(BLUE))],
        );
        let mut shortcut = make_node();
        shortcut.set_baked(1, Some(overridden), None);
        assert!(
            shortcut.baked_style_profile().is_some(),
            "debug 也必须暴露烘焙 profile，否则短路分支永远走不到"
        );
        sheet.apply_all(&mut shortcut);
        assert_eq!(
            bg_of(&shortcut),
            Some(BLUE),
            "必须采用烘焙值，而不是重新做一次全量匹配"
        );

        // 探针 2：等价 profile 下，短路输出与全量 oracle 逐字节一致。
        let profile =
            zephyra_core::layout::plan::BakedStyleProfile::new(1, full.into_iter().collect());
        let mut plain = make_node();
        let mut baked = make_node();
        baked.set_baked(1, Some(profile), None);
        assert!(baked.baked_style_profile().is_some());
        assert!(baked.baked_style_profile_oracle().is_some());
        sheet.apply_all(&mut plain);
        sheet.apply_all(&mut baked);
        assert_eq!(snapshot(&plain), snapshot(&baked));
        assert_eq!(bg_of(&plain), Some(RED));
        assert_eq!(bg_of(&baked), Some(RED));
    }

    /// 节点缓存命中 / epoch 失效 / 代次失效。
    #[test]
    fn node_cache_hits_then_rejects_stale_epoch_and_generation() {
        use zephyra_core::node::CacheInvalidation;

        let sheet = Arc::new(StyleSheet::from_rules(vec![bg(
            Selector::named("a"),
            RED,
            0,
        )]));
        let mut styler = SheetStyler::from(sheet.clone());
        let mut node = Node::from_element(&Element::new(NodeTag::Control).style("a"));

        styler.apply(&mut node);
        assert_eq!(bg_of(&node), Some(RED));
        assert_eq!(cache_of(&node).misses(), 1, "冷填一次");
        styler.apply(&mut node);
        assert_eq!(cache_of(&node).hits(), 1, "第二次必须命中");

        // WP-B 的统一失效入口：清 payload + epoch += 1。
        node.invalidate_cache(CacheInvalidation::Volatile);
        styler.apply(&mut node);
        assert_eq!(bg_of(&node), Some(RED));
        assert_eq!(cache_of(&node).misses(), 1, "失效后必须新建缓存并重算");
        assert_eq!(cache_of(&node).hits(), 0, "失效后不能读到旧结果");

        // 换一张表（新代次）也不能命中旧结果。
        let fresh = SheetStyler::from(Arc::new(StyleSheet::from_rules(vec![bg(
            Selector::named("a"),
            BLUE,
            0,
        )])));
        let mut fresh = fresh;
        fresh.apply(&mut node);
        assert_eq!(bg_of(&node), Some(BLUE), "新表的结果不能被旧缓存挡住");
    }

    // -----------------------------------------------------------------------
    // 选择器扩展的端到端测试（真正走 apply，不只看编译层）
    // -----------------------------------------------------------------------

    /// `:not(.danger)` 必须作用到**当前节点**：带 danger 的 button 被排除，
    /// 不带 danger 的照常命中；索引路径与全量 oracle 必须一致。
    #[test]
    fn apply_rule_with_not_class_excludes_only_matching_nodes() {
        let sheet = StyleSheet::from_rules(vec![bg(
            Selector {
                tag: Some(NodeTag::Control),
                names: vec!["button"],
            },
            RED,
            0,
        )
        .with_excluded_names(vec!["danger"])]);

        // `Element::style` 接受单个**逐字**分类名（不会按空格拆词），
        // 多个分类名必须用 `styles([...])` 添加，否则 "button safe" 会被
        // 当成一个名字，规则里的 `.button` 永远匹配不上。
        let root = Element::new(NodeTag::Box).with_children([
            Element::new(NodeTag::Control).styles(["button", "safe"]),
            Element::new(NodeTag::Control).styles(["button", "danger"]),
            Element::new(NodeTag::Control).styles(["button", "safe", "danger"]),
        ]);
        let tree = Node::from_element(&root);
        assert_eq!(
            sheet
                .debug_verify_indexed_matches_full(&tree)
                .expect("索引/全扫描必须一致"),
            4
        );

        let mut styler = SheetStyler::from(Arc::new(sheet));
        let mut tree = tree;
        styler.apply(&mut tree);
        assert_eq!(bg_of(&tree.children()[0]), Some(RED));
        assert_eq!(bg_of(&tree.children()[1]), None, "danger 必须被排除");
        assert_eq!(bg_of(&tree.children()[2]), None, "多个排除名之一命中就排除");
    }

    /// 链尾的 `:hover` 必须在**那一位祖先自己**身上求值；把 hover 放在别的
    /// 节点上不能让规则命中（A1 的 `compound_matches` 语义）。
    ///
    /// 沿用运行时既有约定：头部匹配当前节点，链按外层→内层存放并由
    /// `chain_matches` 从最近祖先向外回溯，所以 `A > B` 的 `B` 落在祖先上。
    #[test]
    fn apply_chain_tail_state_is_checked_on_its_own_ancestor() {
        let sheet = StyleSheet::from_rules(vec![bg(
            Selector {
                tag: Some(NodeTag::Box),
                names: vec!["parent"],
            },
            RED,
            0,
        )
        .with_extended(
            StateFlags::EMPTY,
            StateFlags::EMPTY,
            Vec::new(),
            vec![(
                Combinator::Child,
                Selector {
                    tag: Some(NodeTag::Control),
                    names: vec!["button"],
                },
            )],
        )
        .with_chain_requirements(vec![TailRequirements {
            require: StateFlags::HOVERED,
            ..Default::default()
        }])]);

        let hovered = Element::new(NodeTag::Control)
            .style("button")
            .with(&props::HOVERED, PropertyValue::bool(true))
            .with_children([Element::new(NodeTag::Box).style("parent")]);
        let plain = Element::new(NodeTag::Control)
            .style("button")
            .with_children([Element::new(NodeTag::Box).style("parent")]);
        let root = Element::new(NodeTag::Box).with_children([hovered, plain]);
        let tree = Node::from_element(&root);
        assert_eq!(
            sheet
                .debug_verify_indexed_matches_full(&tree)
                .expect("索引/全扫描必须一致"),
            5
        );

        let mut styler = SheetStyler::from(Arc::new(sheet));
        let mut tree = tree;
        styler.apply(&mut tree);
        assert_eq!(
            bg_of(&tree.children()[0].children()[0]),
            Some(RED),
            "祖先 button 被 hover 时，尾部 requirements 必须命中"
        );
        assert_eq!(
            bg_of(&tree.children()[1].children()[0]),
            None,
            "祖先 button 未 hover 时不能命中"
        );
    }

    /// 两条链节的位置不能互换：外层 `Child(box.parent)`、内层
    /// `Descendant(control.button:hover)` 必须按下标顺序逐节检查。
    #[test]
    fn apply_chain_keeps_multiple_tail_links_in_order() {
        let sheet = StyleSheet::from_rules(vec![bg(
            Selector {
                tag: Some(NodeTag::Text),
                names: vec!["c"],
            },
            RED,
            0,
        )
        .with_extended(
            StateFlags::EMPTY,
            StateFlags::EMPTY,
            Vec::new(),
            vec![
                (
                    Combinator::Child,
                    Selector {
                        tag: Some(NodeTag::Box),
                        names: vec!["parent"],
                    },
                ),
                (
                    Combinator::Descendant,
                    Selector {
                        tag: Some(NodeTag::Control),
                        names: vec!["button"],
                    },
                ),
            ],
        )
        .with_chain_requirements(vec![
            TailRequirements::default(),
            TailRequirements {
                require: StateFlags::HOVERED,
                ..Default::default()
            },
        ])]);

        // 正确顺序：box.parent(外) → control.button:hover(内) → text.c(当前节点)。
        let good = Element::new(NodeTag::Box)
            .style("parent")
            .with_children([Element::new(NodeTag::Control)
                .style("button")
                .with(&props::HOVERED, PropertyValue::bool(true))
                .with_children([Element::new(NodeTag::Text).style("c")])]);
        // 状态落在错误的一节（外层 box.parent 上），内层 button 未 hover。
        let swapped = Element::new(NodeTag::Box)
            .style("parent")
            .with(&props::HOVERED, PropertyValue::bool(true))
            .with_children([Element::new(NodeTag::Control)
                .style("button")
                .with_children([Element::new(NodeTag::Text).style("c")])]);
        let root = Element::new(NodeTag::Box).with_children([good, swapped]);
        let tree = Node::from_element(&root);
        // 根节点 1 + 两条分支各 3 个（box.parent / control.button / text.c）= 7。
        assert_eq!(
            sheet
                .debug_verify_indexed_matches_full(&tree)
                .expect("索引/全扫描必须一致"),
            7
        );

        let mut styler = SheetStyler::from(Arc::new(sheet));
        let mut tree = tree;
        styler.apply(&mut tree);
        assert_eq!(
            bg_of(&tree.children()[0].children()[0].children()[0]),
            Some(RED),
            "两节顺序正确且各自状态正确才命中"
        );
        assert_eq!(
            bg_of(&tree.children()[1].children()[0].children()[0]),
            None,
            "把 hover 放到错误的一节上不能命中"
        );
    }

    /// 链尾的 `:not(.name)` 也按那一节自己的分类名排除。
    #[test]
    fn apply_chain_tail_not_class_excludes_that_ancestor_only() {
        let sheet = StyleSheet::from_rules(vec![bg(Selector::tag(NodeTag::Box), RED, 0)
            .with_extended(
                StateFlags::EMPTY,
                StateFlags::EMPTY,
                Vec::new(),
                vec![(Combinator::Child, Selector::tag(NodeTag::Control))],
            )
            .with_chain_requirements(vec![TailRequirements {
                excluded_names: vec!["danger"],
                ..Default::default()
            }])]);

        let root = Element::new(NodeTag::Box).with_children([
            Element::new(NodeTag::Control)
                .style("safe")
                .with_children([Element::new(NodeTag::Box)]),
            Element::new(NodeTag::Control)
                .style("danger")
                .with_children([Element::new(NodeTag::Box)]),
        ]);
        let mut styler = SheetStyler::from(Arc::new(sheet));
        let mut tree = Node::from_element(&root);
        styler.apply(&mut tree);
        assert_eq!(bg_of(&tree.children()[0].children()[0]), Some(RED));
        assert_eq!(bg_of(&tree.children()[1].children()[0]), None);
    }

    /// 没有新增字段时，旧路径（四参数 with_extended）的命中结果保持不变。
    #[test]
    fn apply_without_selector_extras_matches_legacy_behavior() {
        let sheet = StyleSheet::from_rules(vec![bg(Selector::tag(NodeTag::Control), RED, 0)
            .with_extended(
                StateFlags::EMPTY,
                StateFlags::EMPTY,
                Vec::new(),
                vec![(Combinator::Child, Selector::tag(NodeTag::Box))],
            )]);
        // 规则头部是 Control，链要求最近祖先是 Box，所以要命中必须把
        // Control 放在 Box **下面**（根节点没有祖先，链天然不该命中）。
        let root = Element::new(NodeTag::Box)
            .style("c")
            .with_children([Element::new(NodeTag::Control)]);
        let before = sheet.match_decls_full(
            NodeTag::Control,
            &[],
            StateFlags::EMPTY,
            TreeContext::NONE,
            &[AncestorRef::new(NodeTag::Box, &["c"])],
        );
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].1.get::<Color>(), Some(RED));

        let mut styler = SheetStyler::from(Arc::new(sheet));
        let mut tree = Node::from_element(&root);
        styler.apply(&mut tree);
        assert_eq!(
            bg_of(&tree.children()[0]),
            Some(RED),
            "四参数 with_extended 的链在子节点上仍必须命中"
        );
        assert_eq!(bg_of(&tree), None, "根节点没有祖先，链不该命中");
    }
}
