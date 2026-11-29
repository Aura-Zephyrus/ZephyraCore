//! 依赖分析与运行时（WP-D）。
//!
//! 这里保留加载期的 `DepMask` 分析（`CachePolicy` 分类的依据）、`UiMasks`
//! 与 `UiRuntime`。构建结果不再进任何全局表：它挂在 `Node` 的专用槽上，
//! 见 [`crate::node_cache`]；页解码走 [`crate::page_table`] 的按需 LRU。
//! `instantiate` 的全量语义始终是 oracle。

use crate::expr::Expr;
use crate::instantiate::Host;
use crate::intern::Interner;
use crate::ir::{ClassTok, Node, RawUi};
use crate::node_cache::{BindingReverseGraph, CachePolicy, RetainedView, ZypuiNodeCache};
use crate::page_table::PageTable;
use crate::val::Val;
use crate::ZypuiError;
use std::collections::HashMap;
use std::sync::Arc;
use zephyra_core::element::Element;
use zephyra_core::node::{Node as CoreNode, NodeCacheSlot};

/// 稳定结构路径混合（非密码学）；用于 IR 的 `DomId` 路径与页块身份。
pub fn mix_site(parent: u64, index: u64, tag: u64) -> u64 {
    let mut x = parent ^ index.rotate_left(17) ^ tag.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51afd7ed558ccd);
    x ^= x >> 33;
    x
}

/// 静态依赖掩码（加载期从 IR 计算，不改 `.zypui.bin` 格式）。
#[derive(Debug, Clone, Default)]
pub struct DepMask {
    pub bindings: Vec<&'static str>,
    pub uses_hover: bool,
    pub uses_press: bool,
    pub uses_focused: bool,
    pub uses_key: bool,
    pub uses_tr: bool,
    pub uses_render_source_attr: bool,
    pub dynamic_interaction: bool,
    pub uncacheable: bool,
}

impl DepMask {
    pub fn merge(&mut self, other: &DepMask) {
        for b in &other.bindings {
            if !self.bindings.contains(b) {
                self.bindings.push(*b);
            }
        }
        self.uses_hover |= other.uses_hover;
        self.uses_press |= other.uses_press;
        self.uses_focused |= other.uses_focused;
        self.uses_key |= other.uses_key;
        self.uses_tr |= other.uses_tr;
        self.uses_render_source_attr |= other.uses_render_source_attr;
        self.dynamic_interaction |= other.dynamic_interaction;
        self.uncacheable |= other.uncacheable;
    }

    pub fn can_cache(&self) -> bool {
        !self.uncacheable
    }
}

fn mask_expr(e: &Expr, out: &mut DepMask) {
    match e {
        Expr::LitS(_) | Expr::LitF(_) | Expr::LitB(_) => {}
        Expr::Ref(name) => match *name {
            "hover" => out.uses_hover = true,
            "press" => out.uses_press = true,
            "focused" => out.uses_focused = true,
            "key" => out.uses_key = true,
            _ => {}
        },
        Expr::Binding(name) => {
            if !out.bindings.contains(name) {
                out.bindings.push(*name);
            }
        }
        Expr::Call(name, args) => {
            if *name == "tr" {
                out.uses_tr = true;
            }
            if matches!(*name, "hover" | "press" | "focused") && !args.is_empty() {
                out.dynamic_interaction = true;
            }
            for a in args {
                mask_expr(a, out);
            }
        }
        Expr::Bin(_, l, r) => {
            mask_expr(l, out);
            mask_expr(r, out);
        }
        Expr::Not(x) | Expr::Neg(x) => mask_expr(x, out),
        Expr::Cond(c, a, b) => {
            mask_expr(c, out);
            mask_expr(a, out);
            mask_expr(b, out);
        }
        Expr::Field(base, _) => mask_expr(base, out),
    }
}

fn mask_class(tok: &ClassTok, out: &mut DepMask) {
    match tok {
        ClassTok::Lit(_) => {}
        ClassTok::If { cond, .. } => mask_expr(cond, out),
        ClassTok::Dyn(e) => mask_expr(e, out),
    }
}

fn mask_node(
    node: &Node,
    comps: &HashMap<&'static str, usize>,
    raw: &RawUi,
    visiting: &mut Vec<&'static str>,
    out: &mut DepMask,
) {
    match node {
        Node::El(el) => {
            if let Some(k) = &el.key {
                mask_expr(k, out);
            }
            for c in &el.classes {
                mask_class(c, out);
            }
            for (name, e) in &el.attrs {
                if *name == "render-source" {
                    out.uses_render_source_attr = true;
                }
                mask_expr(e, out);
            }
            for ch in &el.children {
                mask_node(ch, comps, raw, visiting, out);
            }
        }
        Node::If(n) => {
            mask_expr(&n.cond, out);
            for c in &n.then {
                mask_node(c, comps, raw, visiting, out);
            }
            for c in &n.els {
                mask_node(c, comps, raw, visiting, out);
            }
        }
        Node::For(n) => {
            mask_expr(&n.list, out);
            if let Some(k) = &n.track_key {
                mask_expr(k, out);
            }
            for c in &n.body {
                mask_node(c, comps, raw, visiting, out);
            }
        }
        Node::Use(u) => {
            if let Some(k) = &u.key {
                mask_expr(k, out);
            }
            for c in &u.class_extra {
                mask_class(c, out);
            }
            for (_, e) in &u.args {
                mask_expr(e, out);
            }
            // Use 传 children 或组件含 slot：P1 不独立缓存该边界（slot 回填语义）。
            if !u.children.is_empty() {
                out.uncacheable = true;
                for c in &u.children {
                    mask_node(c, comps, raw, visiting, out);
                }
            }
            if let Some(&ci) = comps.get(u.comp) {
                if visiting.contains(&u.comp) {
                    out.uncacheable = true;
                } else {
                    let comp = &raw.components[ci];
                    if crate::instantiate::component_has_slot(comp) {
                        out.uncacheable = true;
                    }
                    visiting.push(u.comp);
                    for c in &comp.body {
                        mask_node(c, comps, raw, visiting, out);
                    }
                    visiting.pop();
                }
            } else {
                out.uncacheable = true;
            }
        }
        Node::Slot => out.uncacheable = true,
    }
}

pub fn mask_nodes(nodes: &[Node], comps: &HashMap<&'static str, usize>, raw: &RawUi) -> DepMask {
    let mut m = DepMask::default();
    let mut visiting = Vec::new();
    for n in nodes {
        mask_node(n, comps, raw, &mut visiting, &mut m);
    }
    m
}

/// 组件名/页面名索引 + 静态 mask。
pub struct UiMasks {
    pub comp_idx: HashMap<&'static str, usize>,
    pub comp_masks: Vec<DepMask>,
    pub page_masks: HashMap<&'static str, DepMask>,
}

impl UiMasks {
    pub fn new(raw: &RawUi) -> Result<Self, ZypuiError> {
        let mut comp_idx = HashMap::with_capacity(raw.components.len());
        for (i, c) in raw.components.iter().enumerate() {
            if comp_idx.insert(c.name, i).is_some() {
                return crate::err(format!("组件 `{}` 重名", c.name));
            }
        }
        let comp_masks = raw
            .components
            .iter()
            .map(|c| mask_nodes(&c.body, &comp_idx, raw))
            .collect();
        let mut page_masks = HashMap::new();
        for p in &raw.pages {
            page_masks.insert(p.name, mask_nodes(&p.root, &comp_idx, raw));
        }
        Ok(Self {
            comp_idx,
            comp_masks,
            page_masks,
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub invalidations: u64,
    pub entries: usize,
}

/// 一页的保留 DOM：缓存住在根节点的 zypui 槽里。
struct RetainedPage {
    root: CoreNode,
}

/// WP-D 运行时：页按需解码 + DOM 槽缓存，不再有全局元素表。
pub struct UiRuntime {
    /// 完整 IR（dev / oracle 路径）。
    pub ui: crate::Ui,
    /// 加载期静态依赖掩码，供 `CachePolicy` 分类与绑定收集使用。
    pub masks: UiMasks,
    /// release：ZYP2 blob + TOC 的按需页表；dev 为 `None`。
    page_table: Option<PageTable>,
    /// WP-F: ZYP2 末尾的编译期烘焙表（release 从 blob 读，dev 为 `None`）。
    baked: Option<zephyra_core::layout::plan::BakedTable>,
    /// 每页一棵保留树，缓存物理挂在其 `Node` 上。
    retained: HashMap<&'static str, RetainedPage>,
    /// 模板代次（热重载换模板时 +1）。
    pub template_gen: u64,
    /// 样式代次（热重载换样式表时 +1）。
    pub sheet_gen: u64,
    /// `binding → DomId` 反向图。
    pub reverse: BindingReverseGraph,
    /// 上一帧各绑定的 revision，用于检测变化。
    binding_revs: HashMap<&'static str, Option<u64>>,
    stats: CacheStats,
    /// debug：命中路径与 oracle 全量构建结果不一致时 panic（昂贵，仅测试用）。
    oracle_check: bool,
}

impl UiRuntime {
    /// dev / 文本路径：从完整 IR 构造。
    pub fn new(raw: RawUi) -> Result<Self, ZypuiError> {
        let masks = UiMasks::new(&raw)?;
        let ui = crate::Ui::new(raw)?;
        Ok(Self::finish(ui, masks, None, None))
    }

    /// release / ZYP2 路径：只读 TOC，页按需解码。
    pub fn from_blob(blob: Vec<u8>) -> Result<Self, ZypuiError> {
        let baked = crate::decode::baked_table(&blob);
        let full = crate::decode::decode(&blob)?;
        let masks = UiMasks::new(&full)?;
        let ui = crate::Ui::new(full)?;
        let table = PageTable::new(blob)?;
        Ok(Self::finish(ui, masks, Some(table), baked))
    }

    fn finish(
        ui: crate::Ui,
        masks: UiMasks,
        page_table: Option<PageTable>,
        baked: Option<zephyra_core::layout::plan::BakedTable>,
    ) -> Self {
        Self {
            ui,
            masks,
            page_table,
            baked,
            retained: HashMap::new(),
            template_gen: 1,
            sheet_gen: 1,
            reverse: BindingReverseGraph::new(),
            binding_revs: HashMap::new(),
            stats: CacheStats::default(),
            oracle_check: false,
        }
    }

    pub fn set_oracle_check(&mut self, enabled: bool) {
        self.oracle_check = enabled;
    }

    /// 递增模板代次：所有节点槽里的缓存立即过期。
    pub fn bump_template_gen(&mut self) {
        self.template_gen = self.template_gen.wrapping_add(1);
        self.drop_baked();
    }

    /// 递增样式代次：所有节点槽里的缓存立即过期。
    pub fn bump_sheet_gen(&mut self) {
        self.sheet_gen = self.sheet_gen.wrapping_add(1);
        self.drop_baked();
    }

    /// 烘焙数据按修订号命中；热重载换代后必须整体失效。
    fn drop_baked(&mut self) {
        self.baked = None;
        for page in self.retained.values_mut() {
            clear_baked_rec(&mut page.root);
        }
    }

    /// 当前烘焙修订号（供门禁诊断）。
    pub fn bake_revision(&self) -> Option<u64> {
        self.baked.as_ref().map(|b| b.revision)
    }

    pub fn cache_stats(&self) -> CacheStats {
        let mut s = self.stats;
        s.entries = self
            .retained
            .values()
            .filter(|p| {
                p.root
                    .zypui_cache_slot()
                    .is_some_and(|slot| slot.payload.is_some())
            })
            .count();
        s
    }

    /// 页表读统计（命中 / 未命中）。
    pub fn page_table_stats(&self) -> (u64, u64) {
        self.page_table
            .as_ref()
            .map(PageTable::stats)
            .unwrap_or((0, 0))
    }

    /// 显式按绑定失效（结构 / 易变输入变化时由调用方驱动）。
    pub fn invalidate_binding(&mut self, name: &str) -> usize {
        let mut cleared = 0;
        for retained in self.retained.values_mut() {
            cleared += self.reverse.invalidate_dependents(name, &mut retained.root);
        }
        if cleared > 0 {
            self.stats.invalidations += cleared as u64;
        }
        cleared
    }

    fn stable_sig(page: &str, template_gen: u64, sheet_gen: u64) -> u64 {
        let mut h = crate::ir::fnv1a64(page.as_bytes());
        for v in [template_gen, sheet_gen] {
            h ^= v;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    /// 每帧的易变输入指纹：宿主作用域、状态修订号与本页依赖的绑定值。
    ///
    /// 动画 / 交互 / 动态文本都可能改绑定值而不改模板代次；把这些值折进签名，
    /// 变化即未命中，绝不把上一帧的外观发布成这一帧的结果。
    fn volatile_sig(host: &dyn Host, deps: &[&'static str]) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        mix_u64(&mut h, host.cache_scope());
        mix_u64(&mut h, host.state_revision().unwrap_or(0));
        for name in deps {
            mix_u64(&mut h, crate::ir::fnv1a64(name.as_bytes()));
            if let Some(v) = host.binding(name) {
                hash_val(&mut h, &v);
            } else {
                mix_u64(&mut h, 0x5A17_0000_0000_0000);
            }
        }
        h
    }

    /// 解析一页：命中 DOM 槽则直接复用，否则全量展开并写回。
    pub fn resolve_page(
        &mut self,
        page: &str,
        host: &dyn Host,
        it: &mut Interner,
    ) -> Result<Arc<Element>, ZypuiError> {
        let deps: Vec<&'static str> = self
            .masks
            .page_masks
            .get(page)
            .map(|m| m.bindings.clone())
            .unwrap_or_default();
        let sig = Self::stable_sig(page, self.template_gen, self.sheet_gen)
            ^ Self::volatile_sig(host, &deps);

        // 绑定 revision 变化 → 按反向图精确清槽。
        for d in &deps {
            let rev = host.binding_revision(d);
            let changed = self.binding_revs.get(*d).copied().flatten() != rev
                && self.binding_revs.contains_key(*d);
            if changed {
                let mut n = 0;
                for retained in self.retained.values_mut() {
                    n += self.reverse.invalidate_dependents(d, &mut retained.root);
                }
                self.stats.invalidations += n as u64;
            }
            self.binding_revs.insert(*d, rev);
        }

        let hit = self
            .retained
            .get(page)
            .and_then(|r| {
                let dom = r.root.dom_id();
                r.root
                    .zypui_cache_slot()
                    .and_then(|s| ZypuiNodeCache::from_slot(s, dom))
                    .map(|c| {
                        c.is_valid_for_anim(
                            dom,
                            r.root.epoch(),
                            self.template_gen,
                            self.sheet_gen,
                            sig,
                            crate::node_cache::anim_bits(&r.root),
                        )
                    })
            })
            .unwrap_or(false);
        if hit {
            self.stats.hits += 1;
            let r = self.retained.get(page).unwrap();
            let dom = r.root.dom_id();
            let cached = r
                .root
                .zypui_cache_slot()
                .and_then(|s| ZypuiNodeCache::from_slot(s, dom))
                .unwrap()
                .stable_element
                .clone();
            return Ok(cached);
        }

        self.stats.misses += 1;
        let mut els = if let Some(table) = self.page_table.as_mut() {
            let raw = table.page(page)?;
            crate::Ui::build_from(raw, page, host, it)?
        } else {
            self.ui.build(page, host, it)?
        };
        if els.len() != 1 {
            return crate::err(format!(
                "页 `{page}` 应恰好产出 1 个根元素，实际 {}",
                els.len()
            ));
        }
        let root_el = els.remove(0);

        // 保留树形状变了就重建（旧槽随旧节点一起丢弃）。
        let need_rebuild = self
            .retained
            .get(page)
            .is_none_or(|r| count_nodes(&r.root) != count_nodes_from_element(&root_el));
        if need_rebuild {
            let baked_entries = self.baked.as_ref().and_then(|t| t.page(page)).cloned();
            let baked_revision = self.baked.as_ref().map(|t| t.revision);
            let mut root = CoreNode::from_element(&root_el);
            if let (Some(entries), Some(revision)) = (baked_entries, baked_revision) {
                attach_baked_rec(&mut root, &entries.nodes, revision);
            }
            let leaked: &'static str = Box::leak(page.to_string().into_boxed_str());
            self.retained.insert(leaked, RetainedPage { root });
        }
        let retained = self.retained.get_mut(page).unwrap();
        let dom = retained.root.dom_id();
        let epoch = retained.root.epoch();
        let anim_bits = crate::node_cache::anim_bits(&retained.root);
        let policy = if deps.is_empty() {
            CachePolicy::Stable
        } else {
            CachePolicy::Uncacheable
        };
        let slot = retained
            .root
            .zypui_cache_slot_mut()
            .get_or_insert_with(|| NodeCacheSlot::new(epoch));
        slot.epoch = epoch;
        slot.payload = Some(Box::new(
            ZypuiNodeCache::new(
                dom,
                epoch,
                self.template_gen,
                self.sheet_gen,
                sig,
                Arc::new(root_el.clone()),
                deps.clone(),
                policy,
            )
            .with_anim_bits(anim_bits),
        ));
        self.reverse.replace(dom, &deps);

        let out = Arc::new(root_el);
        if self.oracle_check {
            let mut it2 = Interner::new();
            let oracle = self.ui.build(page, host, &mut it2)?;
            debug_assert_eq!(oracle.len(), 1, "oracle page shape changed");
            debug_assert_eq!(
                element_fingerprint(&oracle[0]),
                element_fingerprint(out.as_ref()),
                "UiRuntime cache result diverged from oracle build for page `{page}`"
            );
        }
        Ok(out)
    }

    /// 测试 / 调用方持有的保留树：直接走 `RetainedView` 消费 zypui 槽。
    pub fn resolve_page_retained(
        &mut self,
        page: &str,
        host: &dyn Host,
        it: &mut Interner,
        root: &mut CoreNode,
    ) -> Result<Arc<Element>, ZypuiError> {
        let dom = root.dom_id();
        let epoch = root.epoch();
        // 必须在 RetainedView 之前取：view 持有整棵树槽位的可变借用。
        let anim_bits = crate::node_cache::anim_bits(root);
        let mut view = RetainedView::new(root);
        let slot = view.next_slot().expect("保留树至少有一个槽");
        let deps: Vec<&'static str> = self
            .masks
            .page_masks
            .get(page)
            .map(|m| m.bindings.clone())
            .unwrap_or_default();
        let sig = Self::stable_sig(page, self.template_gen, self.sheet_gen)
            ^ Self::volatile_sig(host, &deps);
        if let Some(s) = slot.as_ref() {
            if let Some(c) = ZypuiNodeCache::from_slot(s, dom) {
                if c.is_valid_for_anim(
                    dom,
                    epoch,
                    self.template_gen,
                    self.sheet_gen,
                    sig,
                    anim_bits,
                ) {
                    self.stats.hits += 1;
                    return Ok(c.stable_element.clone());
                }
            }
        }
        self.stats.misses += 1;
        let out = self.resolve_page(page, host, it)?;
        *slot = Some(NodeCacheSlot::new(epoch));
        slot.as_mut().unwrap().payload = Some(Box::new(
            ZypuiNodeCache::new(
                dom,
                epoch,
                self.template_gen,
                self.sheet_gen,
                sig,
                out.clone(),
                Vec::new(),
                CachePolicy::Stable,
            )
            .with_anim_bits(anim_bits),
        ));
        Ok(out)
    }

    /// 兼容旧形状：返回 `Vec<Element>`（永远全量，oracle 路径）。
    pub fn build(
        &mut self,
        page: &str,
        host: &dyn Host,
        it: &mut Interner,
    ) -> Result<Vec<Element>, ZypuiError> {
        self.ui.build(page, host, it)
    }
}

fn mix_u64(h: &mut u64, v: u64) {
    *h ^= v;
    *h = h.wrapping_mul(0x0000_0100_0000_01b3);
}

fn hash_val(h: &mut u64, v: &Val) {
    match v {
        Val::S(s) => {
            mix_u64(h, crate::ir::fnv1a64(s.as_bytes()));
        }
        Val::F(f) => mix_u64(h, u64::from(f.to_bits())),
        Val::B(b) => mix_u64(h, u64::from(*b)),
        Val::L(items) => {
            mix_u64(h, items.len() as u64);
            for item in items {
                hash_val(h, item);
            }
        }
        Val::Rec(fields) => {
            mix_u64(h, fields.len() as u64);
            for (name, value) in fields {
                mix_u64(h, crate::ir::fnv1a64(name.as_bytes()));
                hash_val(h, value);
            }
        }
        Val::Raw(pv) => mix_u64(h, crate::ir::fnv1a64(format!("{pv:?}").as_bytes())),
    }
}

fn count_nodes(node: &CoreNode) -> usize {
    1 + node.children().iter().map(count_nodes).sum::<usize>()
}

/// 清掉节点子树上的烘焙结果（WP-F）；`bump_template_gen` / `bump_sheet_gen` 调用。
fn clear_baked_rec(node: &mut CoreNode) {
    node.clear_baked();
    for child in node.children_mut() {
        clear_baked_rec(child);
    }
}

/// 按结构路径把烘焙表条目附加到刚建好的保留树上（WP-F）。
fn attach_baked_rec(
    node: &mut CoreNode,
    entries: &[zephyra_core::layout::plan::BakedNode],
    revision: u64,
) {
    for entry in entries {
        attach_baked_at(node, &entry.path, revision, &entry.profile, &entry.plan);
    }
}

fn attach_baked_at(
    node: &mut CoreNode,
    path: &[u32],
    revision: u64,
    profile: &Option<zephyra_core::layout::plan::BakedStyleProfile>,
    plan: &Option<zephyra_core::layout::plan::LayoutPlan>,
) {
    if path.is_empty() {
        node.set_baked(revision, profile.clone(), plan.clone());
        return;
    }
    if let Some(child) = node.children_mut().get_mut(path[0] as usize) {
        attach_baked_at(child, &path[1..], revision, profile, plan);
    }
}

fn count_nodes_from_element(el: &Element) -> usize {
    1 + el
        .child_elements()
        .map(count_nodes_from_element)
        .sum::<usize>()
}

pub fn val_to_cache_key(v: Val, it: &mut Interner) -> &'static str {
    match v {
        Val::S(s) => s,
        Val::F(n) => it.intern(&format!("{n}")),
        Val::B(b) => {
            if b {
                "true"
            } else {
                "false"
            }
        }
        Val::Raw(_) | Val::Rec(_) | Val::L(_) => it.intern(&format!("{v:?}")),
    }
}

fn element_fingerprint(
    e: &Element,
) -> (
    zephyra_core::id::NodeTag,
    Option<zephyra_core::id::ElementKey>,
    Vec<&'static str>,
    usize,
) {
    // 轻量结构指纹：用于 debug oracle。props/text 的深比较留给更重的 oracle 模式。
    (
        e.tag(),
        e.key().cloned(),
        e.style_names().to_vec(),
        e.child_elements().count(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::BinOp;
    use crate::ir::{ElementNode, ForNode, IfNode, Page, UseNode};
    use zephyra_core::id::{ElementKey, NodeTag};
    use zephyra_core::property::PropertyValue;

    /// 标志位顺序：hover, press, focused, key, tr, render-source, dynamic, uncacheable。
    fn flags(m: &DepMask) -> (bool, bool, bool, bool, bool, bool, bool, bool) {
        (
            m.uses_hover,
            m.uses_press,
            m.uses_focused,
            m.uses_key,
            m.uses_tr,
            m.uses_render_source_attr,
            m.dynamic_interaction,
            m.uncacheable,
        )
    }

    fn mask_of(e: &Expr) -> DepMask {
        let mut m = DepMask::default();
        mask_expr(e, &mut m);
        m
    }

    fn class_mask(t: &ClassTok) -> DepMask {
        let mut m = DepMask::default();
        mask_class(t, &mut m);
        m
    }

    fn node_mask(node: &Node) -> DepMask {
        let raw = RawUi {
            components: vec![],
            pages: vec![],
        };
        let comps = HashMap::new();
        let mut visiting = Vec::new();
        let mut out = DepMask::default();
        mask_node(node, &comps, &raw, &mut visiting, &mut out);
        out
    }

    fn use_mask(raw: &RawUi, node: &Node) -> DepMask {
        let mut comps = HashMap::new();
        for (i, c) in raw.components.iter().enumerate() {
            comps.insert(c.name, i);
        }
        let mut visiting = Vec::new();
        let mut out = DepMask::default();
        mask_node(node, &comps, raw, &mut visiting, &mut out);
        out
    }

    fn el(key: Option<Expr>, classes: Vec<ClassTok>, attrs: Vec<(&'static str, Expr)>) -> Node {
        Node::El(ElementNode {
            tag: NodeTag::Box,
            key,
            classes,
            attrs,
            children: vec![],
        })
    }

    fn use_node(comp: &'static str, children: Vec<Node>) -> Node {
        Node::Use(UseNode {
            comp,
            key: None,
            class_extra: vec![],
            args: vec![],
            children,
        })
    }

    struct EmptyHost;

    impl Host for EmptyHost {
        fn binding(&self, _name: &str) -> Option<Val> {
            None
        }
        fn tr(&self, key: &'static str) -> &'static str {
            key
        }
        fn hovers(&self, _key: &str) -> bool {
            false
        }
        fn holds(&self, _key: &str) -> bool {
            false
        }
    }

    #[test]
    fn mix_site_pins_exact_hashes() {
        assert_eq!(mix_site(0, 0, 0), 0);
        assert_eq!(mix_site(1, 2, 3), 11318103724633734439);
        assert_eq!(mix_site(0xDEAD_BEEF, 7, 21), 18098238933156416668);
        assert_eq!(mix_site(255, 255, 255), 9480753263772062864);
        assert_eq!(mix_site(100, 5, 42), 13157424463941904006);
    }

    #[test]
    fn mix_site_is_deterministic_and_sensitive_to_each_input() {
        let base = mix_site(10, 20, 30);
        assert_eq!(base, mix_site(10, 20, 30));
        assert_ne!(base, mix_site(11, 20, 30));
        assert_ne!(base, mix_site(10, 21, 30));
        assert_ne!(base, mix_site(10, 20, 31));
        let a = mix_site(0, 0, 1);
        let b = mix_site(0, 1, 0);
        let c = mix_site(1, 0, 0);
        assert!(a != b && b != c && a != c);
    }

    #[test]
    fn dep_mask_merge_is_union_with_binding_dedup() {
        let mut a = DepMask {
            bindings: vec!["x", "y"],
            uses_hover: true,
            uses_key: true,
            ..DepMask::default()
        };
        let b = DepMask {
            bindings: vec!["y", "z"],
            uses_press: true,
            uses_focused: true,
            uses_tr: true,
            uses_render_source_attr: true,
            dynamic_interaction: true,
            uncacheable: true,
            ..DepMask::default()
        };
        a.merge(&b);
        assert_eq!(a.bindings, vec!["x", "y", "z"]);
        assert_eq!(flags(&a), (true, true, true, true, true, true, true, true));
        let once = a.clone();
        a.merge(&b);
        assert_eq!(a.bindings, once.bindings, "merge 幂等");
        assert_eq!(flags(&a), flags(&once));
    }

    #[test]
    fn dep_mask_merge_empty_is_identity_and_copies_into_empty() {
        let full = DepMask {
            bindings: vec!["a", "b"],
            uses_hover: true,
            uses_press: true,
            uses_focused: true,
            uses_key: true,
            uses_tr: true,
            uses_render_source_attr: true,
            dynamic_interaction: true,
            uncacheable: true,
        };
        let mut into = DepMask::default();
        into.merge(&full);
        assert_eq!(into.bindings, vec!["a", "b"]);
        assert_eq!(
            flags(&into),
            (true, true, true, true, true, true, true, true)
        );

        let mut keep = full.clone();
        keep.merge(&DepMask::default());
        assert_eq!(keep.bindings, vec!["a", "b"]);
        assert_eq!(
            flags(&keep),
            (true, true, true, true, true, true, true, true)
        );
    }

    #[test]
    fn dep_mask_can_cache_only_depends_on_uncacheable() {
        assert!(DepMask::default().can_cache());
        let mut m = DepMask {
            bindings: vec!["x"],
            uses_hover: true,
            uses_press: true,
            uses_focused: true,
            uses_key: true,
            uses_tr: true,
            uses_render_source_attr: true,
            dynamic_interaction: true,
            uncacheable: false,
        };
        assert!(m.can_cache(), "其它依赖标志不剥夺缓存资格");
        m.uncacheable = true;
        assert!(!m.can_cache());
        m.uncacheable = false;
        assert!(m.can_cache());
        let other = DepMask {
            uncacheable: true,
            ..DepMask::default()
        };
        m.merge(&other);
        assert!(!m.can_cache(), "merge 传入 uncacheable 后不可缓存");
    }

    #[test]
    fn mask_expr_literals_and_refs_set_exact_flags() {
        let lit = mask_of(&Expr::LitS("x"));
        assert!(lit.bindings.is_empty());
        assert_eq!(
            flags(&lit),
            (false, false, false, false, false, false, false, false)
        );
        for e in [Expr::LitF(1.0), Expr::LitB(true)] {
            let m = mask_of(&e);
            assert!(m.bindings.is_empty());
            assert_eq!(
                flags(&m),
                (false, false, false, false, false, false, false, false)
            );
        }

        assert_eq!(
            flags(&mask_of(&Expr::Ref("hover"))),
            (true, false, false, false, false, false, false, false)
        );
        assert_eq!(
            flags(&mask_of(&Expr::Ref("press"))),
            (false, true, false, false, false, false, false, false)
        );
        assert_eq!(
            flags(&mask_of(&Expr::Ref("focused"))),
            (false, false, true, false, false, false, false, false)
        );
        assert_eq!(
            flags(&mask_of(&Expr::Ref("key"))),
            (false, false, false, true, false, false, false, false)
        );
        let other = mask_of(&Expr::Ref("other"));
        assert!(other.bindings.is_empty());
        assert_eq!(
            flags(&other),
            (false, false, false, false, false, false, false, false)
        );
    }

    #[test]
    fn mask_expr_bindings_and_calls_set_exact_flags() {
        let m = mask_of(&Expr::Binding("x"));
        assert_eq!(m.bindings, vec!["x"]);
        assert_eq!(
            flags(&m),
            (false, false, false, false, false, false, false, false)
        );

        let m = mask_of(&Expr::Call("tr", vec![Expr::LitS("k")]));
        assert!(m.bindings.is_empty());
        assert_eq!(
            flags(&m),
            (false, false, false, false, true, false, false, false)
        );

        let m = mask_of(&Expr::Call("hover", vec![Expr::LitS("k")]));
        assert_eq!(
            flags(&m),
            (false, false, false, false, false, false, true, false)
        );

        let m = mask_of(&Expr::Call("press", vec![]));
        assert_eq!(
            flags(&m),
            (false, false, false, false, false, false, false, false),
            "空参调用不置 dynamic"
        );

        let m = mask_of(&Expr::Call("focused", vec![Expr::Binding("k")]));
        assert_eq!(m.bindings, vec!["k"]);
        assert_eq!(
            flags(&m),
            (false, false, false, false, false, false, true, false)
        );

        let m = mask_of(&Expr::Call(
            "min",
            vec![Expr::Binding("a"), Expr::Ref("key")],
        ));
        assert_eq!(m.bindings, vec!["a"]);
        assert_eq!(
            flags(&m),
            (false, false, false, true, false, false, false, false)
        );
    }

    #[test]
    fn mask_expr_nested_operators_recurse_and_dedup() {
        let e = Expr::Bin(
            BinOp::Add,
            Box::new(Expr::Binding("a")),
            Box::new(Expr::Bin(
                BinOp::Mul,
                Box::new(Expr::Binding("a")),
                Box::new(Expr::Ref("hover")),
            )),
        );
        let m = mask_of(&e);
        assert_eq!(m.bindings, vec!["a"], "重复绑定去重");
        assert_eq!(
            flags(&m),
            (true, false, false, false, false, false, false, false)
        );

        let e = Expr::Cond(
            Box::new(Expr::Ref("focused")),
            Box::new(Expr::Not(Box::new(Expr::Binding("c")))),
            Box::new(Expr::Neg(Box::new(Expr::Ref("press")))),
        );
        let m = mask_of(&e);
        assert_eq!(m.bindings, vec!["c"]);
        assert_eq!(
            flags(&m),
            (false, true, true, false, false, false, false, false)
        );

        let m = mask_of(&Expr::Field(Box::new(Expr::Binding("rec")), "id"));
        assert_eq!(m.bindings, vec!["rec"]);
        assert_eq!(
            flags(&m),
            (false, false, false, false, false, false, false, false)
        );
    }

    #[test]
    fn mask_class_masks_only_condition_expression() {
        let m = class_mask(&ClassTok::Lit("hero"));
        assert_eq!(
            flags(&m),
            (false, false, false, false, false, false, false, false)
        );

        let m = class_mask(&ClassTok::If {
            cond: Expr::Ref("hover"),
            tok: "hovered",
        });
        assert_eq!(
            flags(&m),
            (true, false, false, false, false, false, false, false)
        );

        let m = class_mask(&ClassTok::Dyn(Expr::Binding("variant")));
        assert_eq!(m.bindings, vec!["variant"]);
        assert_eq!(
            flags(&m),
            (false, false, false, false, false, false, false, false)
        );
    }

    #[test]
    fn mask_node_element_if_for_collect_all_deps() {
        let nested = Node::El(ElementNode {
            tag: NodeTag::Text,
            key: None,
            classes: vec![ClassTok::Dyn(Expr::Ref("press"))],
            attrs: vec![],
            children: vec![],
        });
        let m = node_mask(&Node::El(ElementNode {
            tag: NodeTag::Box,
            key: Some(Expr::Ref("key")),
            classes: vec![
                ClassTok::Lit("hero"),
                ClassTok::If {
                    cond: Expr::Ref("hover"),
                    tok: "h",
                },
            ],
            attrs: vec![
                ("render-source", Expr::LitS("v")),
                ("text", Expr::Binding("label")),
            ],
            children: vec![nested],
        }));
        assert_eq!(m.bindings, vec!["label"]);
        assert_eq!(
            flags(&m),
            (true, true, false, true, false, true, false, false)
        );

        let m = node_mask(&Node::If(IfNode {
            cond: Expr::Ref("focused"),
            then: vec![el(Some(Expr::Binding("a")), vec![], vec![])],
            els: vec![el(Some(Expr::Binding("b")), vec![], vec![])],
        }));
        assert_eq!(m.bindings, vec!["a", "b"]);
        assert_eq!(
            flags(&m),
            (false, false, true, false, false, false, false, false)
        );

        let m = node_mask(&Node::For(ForNode {
            var: "item",
            index: None,
            track_key: Some(Expr::Binding("id")),
            list: Expr::Binding("items"),
            body: vec![el(Some(Expr::Ref("press")), vec![], vec![])],
        }));
        assert_eq!(m.bindings, vec!["items", "id"], "list 先于 track_key");
        assert_eq!(
            flags(&m),
            (false, true, false, false, false, false, false, false)
        );
    }

    #[test]
    fn mask_node_use_uncacheable_cases() {
        let good_raw = RawUi {
            components: vec![crate::Component {
                name: "Btn",
                params: vec![],
                body: vec![el(
                    Some(Expr::Ref("hover")),
                    vec![],
                    vec![("text", Expr::Binding("label"))],
                )],
            }],
            pages: vec![],
        };
        let m = use_mask(
            &good_raw,
            &Node::Use(UseNode {
                comp: "Btn",
                key: Some(Expr::Ref("key")),
                class_extra: vec![ClassTok::Dyn(Expr::Binding("variant"))],
                args: vec![],
                children: vec![],
            }),
        );
        assert_eq!(
            m.bindings,
            vec!["variant", "label"],
            "class_extra 先于组件体"
        );
        assert_eq!(
            flags(&m),
            (true, false, false, true, false, false, false, false)
        );
        assert!(m.can_cache(), "无 slot、无 children、已知组件仍可缓存");

        let m = use_mask(
            &good_raw,
            &use_node(
                "Btn",
                vec![el(Some(Expr::Binding("child")), vec![], vec![])],
            ),
        );
        assert_eq!(m.bindings, vec!["child", "label"], "children 先于组件体");
        assert_eq!(
            flags(&m),
            (true, false, false, false, false, false, false, true)
        );

        let empty_raw = RawUi {
            components: vec![],
            pages: vec![],
        };
        let m = use_mask(&empty_raw, &use_node("Missing", vec![]));
        assert_eq!(
            flags(&m),
            (false, false, false, false, false, false, false, true)
        );

        let slot_raw = RawUi {
            components: vec![crate::Component {
                name: "SlotC",
                params: vec![],
                body: vec![Node::Slot],
            }],
            pages: vec![],
        };
        let m = use_mask(&slot_raw, &use_node("SlotC", vec![]));
        assert_eq!(
            flags(&m),
            (false, false, false, false, false, false, false, true)
        );

        let rec_raw = RawUi {
            components: vec![crate::Component {
                name: "R",
                params: vec![],
                body: vec![use_node("R", vec![])],
            }],
            pages: vec![],
        };
        let m = use_mask(&rec_raw, &use_node("R", vec![]));
        assert_eq!(
            flags(&m),
            (false, false, false, false, false, false, false, true)
        );
    }

    #[test]
    fn mask_nodes_aggregates_across_nodes() {
        let raw = RawUi {
            components: vec![],
            pages: vec![],
        };
        let comps = HashMap::new();
        let nodes = vec![
            el(Some(Expr::Ref("hover")), vec![], vec![]),
            Node::Slot,
            el(Some(Expr::Binding("t")), vec![], vec![]),
        ];
        let m = mask_nodes(&nodes, &comps, &raw);
        assert_eq!(m.bindings, vec!["t"]);
        assert_eq!(
            flags(&m),
            (true, false, false, false, false, false, false, true)
        );
        assert!(!m.can_cache());

        let empty = mask_nodes(&[], &comps, &raw);
        assert!(empty.bindings.is_empty());
        assert_eq!(
            flags(&empty),
            (false, false, false, false, false, false, false, false)
        );
    }

    #[test]
    fn val_to_cache_key_pins_exact_keys() {
        let mut it = Interner::new();
        assert_eq!(val_to_cache_key(Val::S("literal"), &mut it), "literal");
        assert_eq!(it.len(), 0, "S 直接返回静态串，不进去重表");

        assert_eq!(val_to_cache_key(Val::F(1.0), &mut it), "1");
        assert_eq!(val_to_cache_key(Val::F(2.5), &mut it), "2.5");
        assert_eq!(val_to_cache_key(Val::F(0.0), &mut it), "0");
        assert_eq!(it.len(), 3);

        assert_eq!(val_to_cache_key(Val::B(true), &mut it), "true");
        assert_eq!(val_to_cache_key(Val::B(false), &mut it), "false");
        assert_eq!(it.len(), 3, "B 返回静态串，不进去重表");

        assert_eq!(
            val_to_cache_key(Val::L(vec![Val::F(1.0), Val::S("a")]), &mut it),
            "L([F(1.0), S(\"a\")])"
        );
        assert_eq!(
            val_to_cache_key(Val::Rec(vec![("id", Val::S("a"))]), &mut it),
            "Rec([(\"id\", S(\"a\"))])"
        );
        assert_eq!(
            val_to_cache_key(Val::Raw(PropertyValue::StaticStr("x")), &mut it),
            "Raw(\"x\")"
        );
        assert_eq!(it.len(), 6, "F/L/Rec/Raw 各插入一条");
    }

    fn build_root(classes: Vec<ClassTok>, children: Vec<Node>) -> Element {
        let raw = RawUi {
            components: vec![],
            pages: vec![Page {
                name: "p",
                root: vec![Node::El(ElementNode {
                    tag: NodeTag::Box,
                    key: Some(Expr::LitS("root")),
                    classes,
                    attrs: vec![],
                    children,
                })],
            }],
        };
        let ui = crate::Ui::new(raw).unwrap();
        let mut it = Interner::new();
        let mut els = ui.build("p", &EmptyHost, &mut it).unwrap();
        els.remove(0)
    }

    #[test]
    fn element_fingerprint_pins_shape() {
        let e = build_root(
            vec![ClassTok::Lit("hero"), ClassTok::Lit("accent")],
            vec![Node::El(ElementNode {
                tag: NodeTag::Text,
                key: None,
                classes: vec![],
                attrs: vec![],
                children: vec![],
            })],
        );
        let fp = element_fingerprint(&e);
        assert_eq!(fp.0, NodeTag::Box);
        assert_eq!(fp.1, Some(ElementKey::Name("root")));
        assert_eq!(fp.2, vec!["hero", "accent"]);
        assert_eq!(fp.3, 1);

        let plain = build_root(vec![], vec![]);
        let fp = element_fingerprint(&plain);
        assert_eq!(fp.0, NodeTag::Box);
        assert_eq!(fp.1, Some(ElementKey::Name("root")));
        assert!(fp.2.is_empty());
        assert_eq!(fp.3, 0);
    }
}
