//! DOM 绑定的 zypui 构建缓存（WP-D）。
//!
//! # 为什么缓存住在 `Node` 上
//!
//! 旧实现把 `Use`/`For` 边界的展开结果放进一张全局哈希表，再用两帧保留清扫。
//! 那张表**不知道 DOM 身份**：换页、换模板、节点被 diff 换掉之后，旧条目仍有
//! 机会被新节点命中 —— 只能靠一堆额外键去堵。
//!
//! 现在缓存物理挂在 [`zephyra_core::node::Node::zypui_cache_slot`] 上，与 DOM 1:1。
//! 节点被换掉，槽随节点一起消失；不存在「跨身份串台」的可能。core 只读 `epoch`
//! 并在每次 [`zephyra_core::node::Node::invalidate_cache`] 时清掉本槽 payload，
//! 具体类型只在 zypui 这边 `downcast`。
//!
//! **与样式槽互不干扰**：`zephyra-style` 的 `MatchCache` 住在 `cache_slot`，
//! 本模块的 [`ZypuiNodeCache`] 住在 `zypui_cache_slot`。两个槽各有独立的
//! `payload` 位，所以样式 apply 每帧覆盖自己的缓存**不会**清掉这里的条目。
//!
//! # 依赖方向
//!
//! `binding → DomId` 反向图只记录「哪个绑定影响哪些 DOM 节点」。绑定变化时
//! 按图精确清槽，不需要遍历全表，也不会误伤无关节点。

use std::collections::HashMap;
use std::sync::Arc;

use zephyra_core::element::Element;
use zephyra_core::id::DomId;
use zephyra_core::node::{Node, NodeCacheSlot};
use zephyra_core::property::{PropertyKey, PropertyValue};

/// 当前节点的动画相位位型。f32 位型保证相邻 progress 与 ±0 都不串位，
/// play-state 单独占一位（暂停/恢复也算相位突变）。
pub(crate) fn anim_bits(node: &Node) -> u64 {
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

/// 节点的可缓存性策略。
///
/// 身份（`DomId`）与可缓存性是两件事：每个节点都有唯一身份，但只有
/// `Stable` / 受控的 `Volatile` 节点才允许把展开结果留在槽里。
#[derive(Debug, Clone)]
pub enum CachePolicy {
    /// 输入全是稳定值：结果可跨帧复用。
    Stable,
    /// 只依赖一列显式登记的易变属性：这些属性变了就重建，其余输入可复用。
    Volatile(Vec<&'static PropertyKey>),
    /// 含 slot 回填、递归组件、动态 render-source 等无法安全复用的输入。
    Uncacheable,
}

impl CachePolicy {
    /// 本策略是否允许缓存。
    pub fn can_cache(&self) -> bool {
        !matches!(self, CachePolicy::Uncacheable)
    }

    /// `key` 是否属于本策略声明的易变输入。
    pub fn tracks(&self, key: &'static PropertyKey) -> bool {
        match self {
            CachePolicy::Volatile(keys) => {
                // 动画进度永远按易变处理，即使调用方没显式登记它。
                std::ptr::eq(key, &zephyra_core::props::ANIMATION_PROGRESS)
                    || keys.iter().any(|k| std::ptr::eq(*k, key))
            }
            _ => false,
        }
    }
}

/// 挂在 `Node.zypui_cache_slot` 里的 zypui 展开结果。
pub struct ZypuiNodeCache {
    /// 本结果归属的 DOM 身份（二次校验，防止塞错槽）。
    pub dom_id: DomId,
    /// 计算时的 `Node::epoch()`。失效后 epoch 必变，旧结果一律不命中。
    pub epoch: u32,
    /// 模板代次。热重载换模板后必须重建。
    pub template_gen: u64,
    /// 样式代次。热重载换样式表后必须重建。
    pub sheet_gen: u64,
    /// 稳定输入签名（结构路径 + 静态实参的 FNV-1a64）。
    pub stable_sig: u64,
    /// 动画输入的位型（progress 的 f32 位型 XOR play-state 位）。
    /// 模板展开结果必须与相位 1:1 绑定，否则同一模板在两个相位上复用旧展开。
    pub anim_bits: u64,
    /// 复用的稳定子树（共享句柄，diff 可据此跳过下探）。
    pub stable_element: Arc<Element>,
    /// 本节点依赖的绑定名（反向图的一条出边）。
    pub deps: Vec<&'static str>,
    /// 本策略声明的易变属性的上一帧取值，用于「值没变就不打扰缓存」。
    pub volatile_last: Vec<(&'static PropertyKey, PropertyValue)>,
    /// 策略。
    pub policy: CachePolicy,
    /// 命中计数（节点级，便于精确断言）。
    pub hits: u64,
}

impl std::fmt::Debug for ZypuiNodeCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZypuiNodeCache")
            .field("dom_id", &self.dom_id)
            .field("epoch", &self.epoch)
            .field("template_gen", &self.template_gen)
            .field("sheet_gen", &self.sheet_gen)
            .field("stable_sig", &self.stable_sig)
            .field("anim_bits", &self.anim_bits)
            .field("deps", &self.deps)
            .field("policy", &self.policy)
            .field("hits", &self.hits)
            .finish_non_exhaustive()
    }
}

impl ZypuiNodeCache {
    /// 建一条缓存条目。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        dom_id: DomId,
        epoch: u32,
        template_gen: u64,
        sheet_gen: u64,
        stable_sig: u64,
        stable_element: Arc<Element>,
        deps: Vec<&'static str>,
        policy: CachePolicy,
    ) -> Self {
        Self {
            dom_id,
            epoch,
            template_gen,
            sheet_gen,
            stable_sig,
            anim_bits: 0,
            stable_element,
            deps,
            volatile_last: Vec::new(),
            policy,
            hits: 0,
        }
    }

    /// 把当前动画相位绑进这条结果。构建方在写入槽前调用；
    /// 默认 0（无动画节点）与旧调用方逐字节一致。
    pub fn with_anim_bits(mut self, anim_bits: u64) -> Self {
        self.anim_bits = anim_bits;
        self
    }

    /// 本条目对当前输入是否有效（不含相位的兼容入口，无动画节点恒等价于
    /// [`Self::is_valid_for_anim`](Self::is_valid_for_anim) 传 0）。
    pub fn is_valid_for(
        &self,
        dom_id: DomId,
        epoch: u32,
        template_gen: u64,
        sheet_gen: u64,
        stable_sig: u64,
    ) -> bool {
        self.is_valid_for_anim(dom_id, epoch, template_gen, sheet_gen, stable_sig, 0)
    }

    /// 动画感知的有效性检查：相位位型必须逐位相等。
    pub fn is_valid_for_anim(
        &self,
        dom_id: DomId,
        epoch: u32,
        template_gen: u64,
        sheet_gen: u64,
        stable_sig: u64,
        anim_bits: u64,
    ) -> bool {
        self.dom_id == dom_id
            && self.epoch == epoch
            && self.template_gen == template_gen
            && self.sheet_gen == sheet_gen
            && self.stable_sig == stable_sig
            && self.anim_bits == anim_bits
    }

    /// 从 zypui 槽借用缓存（槽不存在 / 类型不符返回 `None`）。
    pub fn from_slot(slot: &NodeCacheSlot, dom_id: DomId) -> Option<&Self> {
        if !slot.is_valid_for(slot.epoch) {
            return None;
        }
        let cache = slot.payload.as_ref()?.downcast_ref::<Self>()?;
        (cache.dom_id == dom_id).then_some(cache)
    }

    /// 从 zypui 槽可变借用缓存。
    pub fn from_slot_mut(slot: &mut NodeCacheSlot, dom_id: DomId) -> Option<&mut Self> {
        let ok = slot
            .payload
            .as_ref()
            .and_then(|p| p.downcast_ref::<Self>())
            .is_some_and(|c| c.dom_id == dom_id);
        if !ok {
            return None;
        }
        slot.payload.as_mut()?.downcast_mut::<Self>()
    }
}

/// 一次构建中对保留树的 DFS 槽视图。
///
/// 视图只借 `zypui_cache_slot` 字段（经 [`Node::zypui_slot_and_children_mut`]
/// 做字段级拆分），与 `children` 的可变借用不相交，全程无 `unsafe`。
/// 顺序与 `instantiate` 的 DFS 顺序一致，于是「第 i 个视图」稳定对应
/// 「第 i 个 DOM 位置」。
pub struct RetainedView<'a> {
    slots: Vec<&'a mut Option<NodeCacheSlot>>,
    cursor: usize,
}

impl<'a> RetainedView<'a> {
    /// 从保留树根收集全部 zypui 槽视图（前序 DFS）。
    pub fn new(root: &'a mut Node) -> Self {
        let mut slots = Vec::new();
        collect_slots(root, &mut slots);
        Self { slots, cursor: 0 }
    }

    /// 视图数（= 保留树节点数）。
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// 是否一个视图都没有。
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// 取下一个槽视图。返回 `None` 表示 DFS 已走完。
    pub fn next_slot(&mut self) -> Option<&mut Option<NodeCacheSlot>> {
        let i = self.cursor;
        self.cursor += 1;
        self.slots.get_mut(i).map(|s| &mut **s)
    }

    /// 只读查看第 `i` 个槽。
    pub fn slot(&self, i: usize) -> Option<&Option<NodeCacheSlot>> {
        self.slots.get(i).map(|s| &**s)
    }
}

fn collect_slots<'a>(node: &'a mut Node, out: &mut Vec<&'a mut Option<NodeCacheSlot>>) {
    let (slot, children) = node.zypui_slot_and_children_mut();
    out.push(slot);
    for child in children.iter_mut() {
        collect_slots(child, out);
    }
}

/// `binding → DomId` 反向依赖图。
///
/// 只存身份，不存缓存值；与 `Node` 上的槽配合完成精确失效。
#[derive(Debug, Default)]
pub struct BindingReverseGraph {
    edges: HashMap<&'static str, Vec<DomId>>,
    /// `DomId → 它依赖的 binding`，节点移除时用来清反向边。
    forward: HashMap<DomId, Vec<&'static str>>,
}

impl BindingReverseGraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记「`binding` 影响 `dom`」。重复登记不产生重复边。
    pub fn add(&mut self, binding: &'static str, dom: DomId) {
        let back = self.forward.entry(dom).or_default();
        if back.contains(&binding) {
            return;
        }
        back.push(binding);
        self.edges.entry(binding).or_default().push(dom);
    }

    /// 一个节点的全部依赖边（结构变化时调用）。
    pub fn replace(&mut self, dom: DomId, deps: &[&'static str]) {
        self.remove(dom);
        for &b in deps {
            self.add(b, dom);
        }
    }

    /// 移除一个节点的所有边。
    pub fn remove(&mut self, dom: DomId) {
        if let Some(bindings) = self.forward.remove(&dom) {
            for b in bindings {
                if let Some(ids) = self.edges.get_mut(&b) {
                    ids.retain(|id| *id != dom);
                    if ids.is_empty() {
                        self.edges.remove(&b);
                    }
                }
            }
        }
    }

    /// 依赖 `binding` 的节点身份（只读）。
    pub fn dependents(&self, binding: &str) -> &[DomId] {
        self.edges.get(binding).map(Vec::as_slice).unwrap_or(&[])
    }

    /// 依赖某绑定的节点数。
    pub fn dependent_count(&self, binding: &str) -> usize {
        self.dependents(binding).len()
    }

    /// 边总数（诊断用）。
    pub fn edge_count(&self) -> usize {
        self.forward.values().map(Vec::len).sum()
    }

    /// 绑定变化：把依赖它的节点 zypui 槽里的 payload 清空。
    ///
    /// 通过 [`Node::invalidate_cache`] 走统一入口，所以脏级别、`measure_cache`、
    /// 字形缓存与 epoch 一起被正确处理，绝不直接改 payload 绕过失效语义。
    pub fn invalidate_dependents(&mut self, binding: &str, root: &mut Node) -> usize {
        let ids = self.dependents(binding).to_vec();
        let mut cleared = 0;
        for id in ids {
            if clear_slot_for(root, id) {
                cleared += 1;
            }
        }
        cleared
    }
}

fn clear_slot_for(node: &mut Node, id: DomId) -> bool {
    if node.dom_id() == id {
        if node.zypui_cache_slot().is_some_and(|s| s.payload.is_some()) {
            node.invalidate_cache(zephyra_core::node::CacheInvalidation::Volatile);
        }
        return true;
    }
    let (_, children) = node.zypui_slot_and_children_mut();
    for child in children.iter_mut() {
        if clear_slot_for(child, id) {
            return true;
        }
    }
    false
}

#[cfg(test)]
#[path = "tests/dom_cache_tests.rs"]
mod dom_cache_tests;
