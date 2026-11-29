//! 保留：一棵 [`Node`] 树持有跨帧存活的状态。
//!
//! # 脏标记的粒度
//!
//! [`Dirty`] 至少要分四级，因为它们触发的工作量差一个数量级：
//!
//! | 等级 | 触发 | 代价 |
//! |---|---|---|
//! | [`Dirty::None`] | — | 零 |
//! | [`Dirty::Paint`] | 颜色变了 | 重生成该子树的 DisplayList 段 |
//! | [`Dirty::Layout`] | 尺寸变了 | 重排该子树 |
//! | [`Dirty::Structure`] | 子节点增删 | 重建该子树 + 重排 |
//!
//! 把「背景色变了」当成 `Layout` 处理，是 UI 卡顿最常见的单一原因。
//!
//! # 身份、易变输入与缓存边界（WP-B）
//!
//! 每个节点带一个 [`DomId`]，它是**身份**而不是状态：只回答「新旧声明是不是
//! 同一个 DOM 位置」。diff 复制身份、身份不匹配就换节点；换节点时旧缓存槽随
//! 旧节点一起丢弃，于是缓存不可能跨身份串台。
//!
//! **易变输入住在 `Node` 自己的 `props` 里**：hover / press / focus / scroll /
//! 动态文本这类每帧可能变的值，由宿主通过 [`Node::set_volatile_prop`] 每帧重写，
//! 绝不从缓存的 `Element` 值里取。它们只是 `Local` 层的输入值，不是外观结论；
//! core 没有任何「把颜色/尺寸写进身份或缓存槽」的入口（见 [`Node::invalidate_cache`]
//! 的说明）。
//!
//! **谁失效缓存**：`Node::invalidate_cache` 是唯一统一入口，把「写值 → 脏级别 →
//! 清 `measure_cache` → 清 `glyph_quads` → `epoch += 1`」串成一条路。
//! [`Node::cache_slot`] 存的是 `epoch` 加一个 `Box<dyn Any + Send>` payload：
//!
//! - core **只读 `epoch`**：它不知道 payload 是什么，也不会去解释或序列化它；
//! - payload 只由下游（`zypui`）按自己的类型 `downcast`，core 不碰；
//! - 跨帧结果是否可用，判据是「计算时的 epoch == 当前 epoch」，不一致就是
//!   过期结果，必须丢弃。
//!
//! # 两个槽，不是一个（WP-D 槽冲突修复）
//!
//! 每个节点有**两个互不干扰**的槽：[`Node::cache_slot`] 专给 `zephyra-style` 的
//! `MatchCache`，[`Node::zypui_cache_slot`] 专给 `zypui` 的 `ZypuiNodeCache`。
//! 两者都是 `NodeCacheSlot`；分开的理由是 `Box<dyn Any>` 只有一个 payload 位，
//! 若两边共用一个槽，先写的一方会被另一方 `downcast` 失败后当成过期结果清掉 ——
//! 症状是「样式一应用，zypui 缓存就没了」。两个槽共享同一个 [`Node::epoch`]，
//! [`Node::invalidate_cache`] 会同时清两个 payload 并同步两个世代，因此失效
//! 语义仍然是「一次失效，所有下游缓存一起过期」。
//!
//! 这条边界让 core 保持对上层缓存实现一无所知，同时保证任何一次失效都能让
//! 所有下游缓存同时过期。

use std::any::Any;

use crate::core::Rect;
use crate::id::{DomId, ElementKey, NodeTag};
use crate::layout::{Constraints, MeasureResult};
use crate::property::{PropertyKey, PropertyStore, PropertyValue};
use std::sync::Arc;

/// 脏标记等级。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Dirty {
    /// 干净。
    #[default]
    None,
    /// 只需重绘。
    Paint,
    /// 需重排。
    Layout,
    /// 结构变了（子节点增删）。
    Structure,
}

impl Dirty {
    /// 取两者中较重的一个。
    ///
    /// 脏标记沿树向上传播时用这个合并——只要子树里有任何一处结构变化，父节点就
    /// 必须重排。
    pub fn merged(self, other: Dirty) -> Dirty {
        if other > self {
            other
        } else {
            self
        }
    }

    /// 是否需要重排。
    pub fn needs_layout(self) -> bool {
        self >= Dirty::Layout
    }
}

/// 挂在 [`Node`] 上的缓存槽：世代 + 不透明 payload。
///
/// 一个 [`Node`] 上有两个这样的槽 —— [`Node::cache_slot`]（样式匹配）与
/// [`Node::zypui_cache_slot`]（zypui 模板结果）。槽之间不共享 payload 位，
/// 互不覆盖。
///
/// # 为什么 core 只认得 `epoch`
///
/// payload 是 `Box<dyn Any>`：core 不解释它、不序列化它、也不为它提供写入外观的
/// 接口。它只保证两件事：每个节点至多一个槽（1:1），以及每次失效 `epoch` 递增、
/// payload 清空。具体类型由 `zypui` 等下游 `downcast_mut` 使用。
#[derive(Debug, Default)]
pub struct NodeCacheSlot {
    /// 本槽内容对应的世代；与 [`Node::epoch`] 相等才可能有效。
    pub epoch: u32,
    /// 下游缓存的具体值（匹配缓存、模板缓存……），core 只清空不解释。
    ///
    /// `+ Send` 是必须的：`Node` 在既有宿主里会被移进 worker 线程（见
    /// `zephyra-fx` 的 bridge 测试），不能因为挂了缓存槽就从 `Send` 退化。
    pub payload: Option<Box<dyn Any + Send>>,
}

impl NodeCacheSlot {
    /// 建一个空槽，世代为 `epoch`。
    pub fn new(epoch: u32) -> Self {
        Self {
            epoch,
            payload: None,
        }
    }

    /// 槽里的结果对 `epoch` 是否有效（世代一致且确实写了 payload）。
    pub fn is_valid_for(&self, epoch: u32) -> bool {
        self.epoch == epoch && self.payload.is_some()
    }
}

/// 缓存失效的种类：决定脏级别，但**所有种类都会**清三个缓存并递增 epoch。
///
/// core 无法知道某个下游 payload 到底依赖哪一类输入；宁可多清，也不能让过期
/// 结果发布。脏级别仍然按种类给，避免把「只变颜色」误当成结构重建。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheInvalidation {
    /// 易变输入变了（hover / press / focus / scroll / 动态文本）。
    Volatile,
    /// 稳定但影响布局的输入变了。
    Layout,
    /// 结构或身份变了（替换节点、重挂子树）。
    Structure,
    /// 世代切换（`sheet_gen` / `template_gen` 不匹配）。
    Generation,
}

/// 保留节点：树上每个元素对应的持久状态。
pub struct Node {
    tag: NodeTag,
    /// DOM 身份（只用于配对与隔离缓存，不参与任何外观计算）。
    dom_id: DomId,
    /// 样式匹配缓存槽（`zephyra-style::apply::MatchCache`）。
    /// generation 与 payload 的含义见 [`NodeCacheSlot`]。
    cache_slot: Option<NodeCacheSlot>,
    /// zypui 模板结果缓存槽（`zypui::node_cache::ZypuiNodeCache`）。
    ///
    /// 与 `cache_slot` 分开：两者共用 `epoch`，但各自持有独立的 payload。
    /// 样式每帧 apply 覆盖自己的槽时绝不会碰到 zypui 的槽。
    zypui_cache_slot: Option<NodeCacheSlot>,
    /// 当前缓存世代。每次失效都 +1（回绕时跳过 0）。
    epoch: u32,
    key: Option<ElementKey>,
    /// 样式分类名（与 [`crate::element::Element::style`] 对应，每帧由 diff 对账）。
    pub(crate) styles: Vec<&'static str>,
    props: PropertyStore,
    children: Vec<Node>,
    /// P2c：构建/对账时对应的 Element 身份。`Arc::ptr_eq` 相同表示子树输入未变，可跳过 diff 下探。
    source: Option<Arc<crate::element::Element>>,
    /// 本帧**绘制变换变过**（translate / scale）。
    ///
    /// # 为什么单独一个标记，而不是只看「当前变换是不是恒等」
    ///
    /// 脏区算的是节点的**新**位置，而「移走」留下的是**旧**位置的像素 ——
    /// 旧矩形没有快照，所以只能退让成整帧。判据若写成「当前变换非恒等」，
    /// 就会漏掉**回到恒等**的那一帧：把手从 20px 滑回 0 时，落点那帧的变换
    /// 恰好是恒等，判据不成立 ⇒ 脏区收窄成把手的新矩形 ⇒ 旧位置的把手留在
    /// 屏幕上（两个把手并排的残影）。
    ///
    /// 所以这里记的是「**变了**」这件事，而不是「变成了什么」——由写属性的那
    /// 一侧（diff 写本地值 / `set_styled_prop` 写样式值）判定。
    moved: bool,
    /// 测量结果缓存（`Dirty >= Layout` 时失效）。
    ///
    /// 缓存键**只有 `Constraints`**：视口曾参与，但它不参与任何布局计算
    /// （见 [`Node::cached_measure`] 与 `layout.rs` 的 `Stack::child_constraints`），
    /// 留在键里只会让每一次高度变化都误伤整棵树的缓存。
    pub(crate) measure_cache: Option<(Constraints, MeasureResult)>,
    /// 字形四边形缓存（局部坐标，原点在元素上）。
    ///
    /// # 为什么是 `RefCell`
    ///
    /// 写入方是**绘制趟**（[`crate::paint::render`]），而它只拿到 `&Node`
    /// —— 因为保留树的遍历是共享借用：绘制不能顺手改布局字段。用 `RefCell`
    /// 而不是把 `render` 改成 `&mut Node`：后者会让整条渲染链从借用检查里
    /// 受益变成受阻（`DisplayList` 的写入、`Context` 里那个 `RefCell<TextEngine>`
    /// 都要跟着改借用关系）。
    ///
    /// 借用守卫的**作用域**必须收紧到「读缓存 / 算一次 / 写缓存」三步之内，
    /// 绝不能跨 `render_rec` 的递归调用 —— 那会在第二次进入同一节点时 panic。
    ///
    /// # 失效时机
    ///
    /// **不由脏标记、不由 `MeasureResult` 管**。字形的局部坐标只由两件事决定：
    ///
    /// 1. 排版的**输入**（文本 / 样式 / `max_width`）⇒ 存在 [`GlyphQuadCache`]
    ///    里当指纹逐项比。不用「测量趟重算过没有」当判据：resize 时约束一变，
    ///    `measure` 就会重跑并产出一个**内容相同**的 `MeasureResult`（只是
    ///    `size` 因 `pick_axis` 被夹了一下）—— 用那种判据命中率恒为 0，
    ///    136 KB/帧 一分没省。
    /// 2. 图集修订号（LRU 淘汰会把 uv 整体重排）⇒ 编号对上才用。
    ///
    /// 两条都在使用点就地判定，所以**不需要任何人在改样式时记得手动清它** ——
    /// 那正是「靠人记得」最容易漏的一类缓存。
    pub(crate) glyph_quads: std::cell::RefCell<Option<Box<GlyphQuadCache>>>,
    /// 本节点已摆放的矩形（相对父节点）。`pub(crate)`：只由排列趟写入。
    pub(crate) arranged_rect: Rect,
    /// 当前脏标记。`pub(crate)`：只由 [`crate::diff`] 直接合并（见
    /// [`Node::merge_dirty`]）。
    pub(crate) dirty: Dirty,
    /// 后代里有多少个节点标了 `Dirty::Layout` 及以上（**不含自己**）。
    ///
    /// 让 [`Node::subtree_needs_layout`] 从 O(子树大小) 降到 O(1)：`measure()`
    /// 对每个节点都调一次这个谓词，原先因此在全树布局上退化成 O(N²)。
    /// 由 [`recompute_layout_descendants`] 自底向上维护，`clear_dirty` 与
    /// `FrameCache::frame` 在 diff/apply 之后各跑一次（每帧 O(N) 一次）。
    pub(crate) dirty_layout_descendants: u32,
    /// 编译期烘焙的样式结果（WP-F / D10）。`None` = 没有烘焙或版本不匹配，
    /// 走普通匹配；`Some` 只在 release 且 revision 命中时被 `apply` 短路。
    baked_profile: Option<crate::layout::plan::BakedStyleProfile>,
    /// 编译期烘焙的布局常量（WP-F / D10）。只在约束完全一致时命中。
    layout_plan: Option<crate::layout::plan::LayoutPlan>,
    /// 当前烘焙修订号；换模板 / 换样式表时由上层推进。
    bake_revision: u64,
}

/// 挂在节点上的字形四边形缓存条目。
///
/// # 为什么字段类型是 `Box<GlyphQuadCache>`
///
/// 内联的话这个结构有一百多字节（`Box<str>` + `TextStyle` + `Option<f32>` +
/// `u64` + `Arc<[GlyphQuad]>` + `TextureRef`），而它会把 `Node` **直接**撑大
/// 同等大小。实测（`demo --bench-resize-cpu --alloc-probe`，与 `1f76d8e`
/// 同一次运行的对照）：
///
/// - 分配**次数** 612 → 576（−36/帧，字形 `Vec` 确实没了）；
/// - 但分配**字节** **+8%**：`Node` 变大 ⇒ 建树时每一次 `Vec<Node>` 重分配都变大。
///
/// 装箱只让 `Node` 多一个指针（8 字节），代价是每次 miss 多一次堆分配 ——
/// 而 miss 极少（实测 100 帧 resize 共 19 次）。
///
/// 见 [`Node::glyph_quads`] 的失效规则（两条都在使用点就地判定）。
pub(crate) struct GlyphQuadCache {
    /// 排版输入指纹：文本。存一份自有副本，命中时与本帧的 `&str` 比。
    /// 排版输入指纹：文本。存一份自有副本，命中时与本帧的 `&str` 比。
    ///
    /// 为什么要存副本而不是存指针：`Node::text()` 借自 `PropertyStore`，而属性
    /// 每帧由 diff 重新对账 —— 指针可能在下一帧指向别处。
    pub(crate) text: Box<str>,
    /// 排版输入指纹：样式。`TextStyle` 派生了 `PartialEq`。
    ///
    /// 里面那个 `Option<String>`（字体族）在命中路径上要克隆一次才能比 ——
    /// 代价是每帧每文本节点一次小字符串克隆，换掉的是每帧每文本节点一次
    /// **重新排版**。那个交换是划算的，而且量级差着两个数量级。
    pub(crate) style: crate::text::TextStyle,
    /// `style` 的紧凑指纹：命中路径只比这个 `u64`，不逐字段比较新增的
    /// `Vec` / `Option<String>`（见 `paint::text_style_fingerprint`）。
    pub(crate) style_fingerprint: u64,
    /// 排版输入指纹：`max_width`。
    pub(crate) max_width: Option<f32>,
    /// 算出这些四边形时的图集修订号（`TextStack::atlas_revision`）。
    ///
    /// LRU 淘汰会**整体重排**图集并把修订号加一 ⇒ 缓存里的 uv 全作废。
    /// 这条判据不能用「已缓存字形数」代替 —— 淘汰一个再放进一个，数量不变而
    /// uv 已经换了位置。宿主那边也是靠修订号来发现图集变化的
    /// （`host.rs` 的 `atlas_revision_uploaded`）。
    pub(crate) revision: u64,
    /// 上面那个修订号对应的图集句柄。
    ///
    /// 一并存下来，是因为命中路径**不能**再调一次 `glyph_quads` 去拿它 ——
    /// 那个调用会把四边形也重算一遍，等于缓存白做。
    /// 同修订号 ⇒ 同句柄，宿主那边也是这么判的（`atlas_revision_uploaded`）。
    pub(crate) atlas: crate::paint::TextureRef,
    /// 局部坐标（原点 = 元素原点）的字形四边形。
    pub(crate) glyphs: std::sync::Arc<[crate::paint::GlyphQuad]>,
}

impl Node {
    /// 由元素构建节点（首次进入树时）。
    pub fn from_element(element: &crate::element::Element) -> Node {
        Self::from_element_inner(element, None, 0)
    }

    /// 递归构建：元素有显式身份就用它；没有则从父节点路径派生；父也没有
    /// （整棵树的根）才发一个单调后备身份。
    fn from_element_inner(
        element: &crate::element::Element,
        parent: Option<DomId>,
        index: usize,
    ) -> Node {
        let dom_id = match (element.dom_id(), parent) {
            (id, _) if id != DomId::NONE => id,
            (_, Some(p)) => p.child(index),
            (_, None) => DomId::fresh(),
        };
        Node {
            tag: element.tag(),
            dom_id,
            cache_slot: None,
            zypui_cache_slot: None,
            epoch: 1,
            key: element.key().cloned(),
            styles: element.style_names().to_vec(),
            props: element.props().clone(),
            children: element
                .child_elements()
                .enumerate()
                .map(|(i, e)| Self::from_element_inner(e, Some(dom_id), i))
                .collect(),
            source: None,
            moved: false,
            measure_cache: None,
            glyph_quads: std::cell::RefCell::new(None),
            arranged_rect: Rect::default(),
            dirty: Dirty::Structure,
            dirty_layout_descendants: 0,
            baked_profile: element.baked_profile().cloned(),
            layout_plan: element.layout_plan().cloned(),
            bake_revision: element.bake_revision(),
        }
    }

    /// 由共享元素句柄构建节点（保留 Arc 身份，供 P2c diff 子树跳过）。
    pub fn from_element_arc(element: Arc<crate::element::Element>) -> Node {
        Self::from_element_arc_inner(element, None, 0)
    }

    /// diff 替换子节点时沿用父节点的路径身份（而不是再发一个一次性的 fresh id）。
    pub(crate) fn from_element_arc_with_parent(
        element: Arc<crate::element::Element>,
        parent: DomId,
        index: usize,
    ) -> Node {
        Self::from_element_arc_inner(element, Some(parent), index)
    }

    fn from_element_arc_inner(
        element: Arc<crate::element::Element>,
        parent: Option<DomId>,
        index: usize,
    ) -> Node {
        let dom_id = match (element.dom_id(), parent) {
            (id, _) if id != DomId::NONE => id,
            (_, Some(p)) => p.child(index),
            (_, None) => DomId::fresh(),
        };
        let children = element
            .children()
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, c)| Self::from_element_arc_inner(c, Some(dom_id), i))
            .collect();
        let baked_profile = element.baked_profile().cloned();
        let layout_plan = element.layout_plan().cloned();
        let bake_revision = element.bake_revision();
        Node {
            tag: element.tag(),
            dom_id,
            cache_slot: None,
            zypui_cache_slot: None,
            epoch: 1,
            key: element.key().cloned(),
            styles: element.style_names().to_vec(),
            props: element.props().clone(),
            children,
            source: Some(element),
            moved: false,
            measure_cache: None,
            glyph_quads: std::cell::RefCell::new(None),
            arranged_rect: Rect::default(),
            dirty: Dirty::Structure,
            dirty_layout_descendants: 0,
            baked_profile,
            layout_plan,
            bake_revision,
        }
    }

    pub(crate) fn source_arc(&self) -> Option<&Arc<crate::element::Element>> {
        self.source.as_ref()
    }

    pub(crate) fn set_source_arc(&mut self, source: Option<Arc<crate::element::Element>>) {
        self.source = source;
    }

    /// 类型标签。
    pub fn tag(&self) -> NodeTag {
        self.tag
    }

    /// 稳定 key。
    pub fn key(&self) -> Option<&ElementKey> {
        self.key.as_ref()
    }

    /// 本节点的 DOM 身份（只用于配对与缓存隔离）。
    pub fn dom_id(&self) -> DomId {
        self.dom_id
    }

    /// diff 复制身份用（不对外提供：业务代码不能改写自己的身份）。
    pub(crate) fn set_dom_id(&mut self, id: DomId) {
        self.dom_id = id;
    }

    /// 当前缓存世代。下游缓存记下计算时的值，失效后值必然不同。
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// 唯一缓存槽（可能尚未创建）。core 只读世代，payload 由下游解释。
    pub fn cache_slot(&self) -> Option<&NodeCacheSlot> {
        self.cache_slot.as_ref()
    }

    /// 可变缓存槽；下游用 `get_or_insert_with(|| NodeCacheSlot::new(node.epoch()))`
    /// 首次建槽，之后按 epoch 判定是否覆盖。
    pub fn cache_slot_mut(&mut self) -> &mut Option<NodeCacheSlot> {
        &mut self.cache_slot
    }

    /// zypui 专用缓存槽（可能尚未创建）。与 [`Node::cache_slot`] 完全隔离。
    pub fn zypui_cache_slot(&self) -> Option<&NodeCacheSlot> {
        self.zypui_cache_slot.as_ref()
    }

    /// zypui 专用可变缓存槽；`zypui` 用
    /// `get_or_insert_with(|| NodeCacheSlot::new(node.epoch()))` 首次建槽。
    pub fn zypui_cache_slot_mut(&mut self) -> &mut Option<NodeCacheSlot> {
        &mut self.zypui_cache_slot
    }

    /// 字段级拆分借用：同时拿到 zypui 槽和子节点列表。
    ///
    /// `zypui::node_cache::RetainedView` 用它做**安全**的 DFS 槽视图收集 ——
    /// 两个可变借用指向不相交的字段，借用检查器认可，无需 `unsafe`。
    pub fn zypui_slot_and_children_mut(&mut self) -> (&mut Option<NodeCacheSlot>, &mut Vec<Node>) {
        (&mut self.zypui_cache_slot, &mut self.children)
    }

    /// 统一缓存失效入口：按种类合并脏级别，清测量缓存、字形缓存和下游 payload，
    /// 并把世代 +1（回绕时跳过 0，保证 0 永不成为有效世代）。
    ///
    /// # 为什么会清 `glyph_quads`
    ///
    /// [`Node::mark_dirty`] 故意不清字形缓存（摆放矩形变化不影响字形局部坐标）。
    /// 这里**必须**清：易变输入与世代切换可能改变文本/样式本身，而 core 无法知道
    /// 某个下游 payload 依赖哪一部分输入。多清一次比留一份过期结果安全得多。
    ///
    /// # 不写外观
    ///
    /// 本方法只动脏标记与缓存，不写任何属性值；外观结论仍只由 `set_prop` /
    /// `set_styled_prop` / 样式表产生。身份和缓存槽里都没有「颜色」这种东西。
    pub fn invalidate_cache(&mut self, kind: CacheInvalidation) {
        let level = match kind {
            CacheInvalidation::Volatile | CacheInvalidation::Generation => Dirty::Paint,
            CacheInvalidation::Layout => Dirty::Layout,
            CacheInvalidation::Structure => Dirty::Structure,
        };
        self.dirty = self.dirty.merged(level);
        self.measure_cache = None;
        // `get_mut` 直接拿 &mut 内容：`invalidate_cache` 自带 &mut self，既不会
        // 与绘制趟的共享借用冲突，也不会像 borrow_mut 那样在异常时序里 panic。
        self.glyph_quads.get_mut().take();
        // 两个槽一起清：一次失效必须让所有下游缓存同时过期（WP-D 槽冲突修复）。
        if let Some(slot) = self.cache_slot.as_mut() {
            slot.payload = None;
        }
        if let Some(slot) = self.zypui_cache_slot.as_mut() {
            slot.payload = None;
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.epoch = 1;
        }
        if let Some(slot) = self.cache_slot.as_mut() {
            slot.epoch = self.epoch;
        }
        if let Some(slot) = self.zypui_cache_slot.as_mut() {
            slot.epoch = self.epoch;
        }
    }

    /// 写入每帧重算的**易变输入**（hover / press / focus / scroll / 动态文本）。
    ///
    /// 值写在 `Local` 层——它是宿主的输入，不是缓存出来的外观结论；下游只从这里
    /// 读当前帧的真相。写值确实变化时才失效：没变化就不打扰缓存与脏标记，
    /// 静止界面因此仍然静止。
    pub fn set_volatile_prop(&mut self, key: &'static PropertyKey, value: PropertyValue) {
        if self.props.set_local_if_changed_ref(key, &value) {
            let kind = if key.affects_layout() {
                CacheInvalidation::Layout
            } else {
                CacheInvalidation::Volatile
            };
            self.invalidate_cache(kind);
            if crate::props::is_transform_key(key) {
                self.mark_moved();
            }
        }
    }

    /// 样式分类名。
    pub fn style_names(&self) -> &[&'static str] {
        &self.styles
    }

    /// 属性表。
    pub fn props(&self) -> &PropertyStore {
        &self.props
    }

    /// 可变属性表。
    ///
    /// 单独暴露而不是只留 [`Node::set_prop`]，是因为主题重解析必须**原地**改写
    /// 已存在的条目：那一轮里需要按"当前是否还是资源键"来筛选，逐个走
    /// `set_prop` 会多算一次脏标记，而资源重解析本身并不该把节点标脏——它只是把
    /// 同一个键的字面值换掉，布局不受影响。
    pub fn props_mut(&mut self) -> &mut PropertyStore {
        &mut self.props
    }

    /// 子节点。
    pub fn children(&self) -> &[Node] {
        &self.children
    }

    /// 已摆放的矩形（**绝对坐标**）。
    ///
    /// 只读访问器：写入方是排列趟（`pub(crate)` 语义不变）；命中测试与调试桥直接
    /// 使用这个矩形，因此布局树坐标与指针注入处于同一坐标系。
    pub fn arranged_rect(&self) -> crate::core::Rect {
        self.arranged_rect
    }

    /// 可变子节点。
    ///
    /// 给宿主在布局后调整已存在的子树（改样式、折叠某项）。注意这绕过 diff——
    /// 直接改动不会留下脏标记，所以调用方需要自己 [`Node::mark_dirty`]。
    pub fn children_mut(&mut self) -> &mut Vec<Node> {
        &mut self.children
    }

    /// 脏标记。
    pub fn dirty(&self) -> Dirty {
        self.dirty
    }

    /// 本子树里有没有节点需要重排（含自己）—— **O(1)**。
    ///
    /// # 为什么测量缓存需要它
    ///
    /// 测量缓存只按 `Constraints` 做键，而**祖先的缓存不会自动知道后代被改了**：
    /// 子节点换尺寸时只有它自己的缓存被清，父级仍会命中旧值，`arrange` 于是拿
    /// 旧尺寸（或缺失时的 0）摆它。症状是样式驱动的尺寸变化把节点压成 0×0，
    /// 只有 resize 这类整树失效才会自愈。
    ///
    /// # 为什么是 O(1)
    ///
    /// 这里原先递归下探整棵子树。而 `measure()` 对每个节点都调一次这个谓词，
    /// 于是全树布局是 O(N²)（117 个四边形 ⇒ 约 13k 次谓词调用）。现在只读
    /// 自底向上维护好的 `Self::dirty_layout_descendants` 聚合计数。
    pub fn subtree_needs_layout(&self) -> bool {
        self.dirty.needs_layout() || self.dirty_layout_descendants > 0
    }

    /// 把该子树标脏（向下传播）。
    pub fn mark_dirty(&mut self, level: Dirty) {
        self.dirty = self.dirty.merged(level);
        if level.needs_layout() {
            // 布局变化会让测量缓存失效。
            self.measure_cache = None;
            //
            // ⚠ 这里**故意不清**字形四边形缓存。字形的局部坐标只由
            // （文本 / 样式 / `max_width`）和图集修订号决定 —— 元素的**摆放矩形**
            // 变了它一个字节都不变，而那个矩形正是 resize 那一趟每帧都在改的东西。
            //
            // 清它的判据是 [`GlyphQuadCache`] 里那份排版输入指纹。
            //
            // 早先这里也清过，于是 resize 时每帧全树清一遍 —— 缓存命中率恒为 0，
            // 136 KB/帧 一分没省。这条注释是那个错的墓碑。
        }
        if level >= Dirty::Structure {
            for child in &mut self.children {
                child.mark_dirty(level);
            }
        }
    }

    /// 本节点已摆放的矩形（绝对坐标）。
    pub fn rect(&self) -> Rect {
        self.arranged_rect
    }

    /// 记下「本帧的绘制变换变过」。
    ///
    /// 写这四个键（translate / scale）的一侧调用它 —— 见 [`crate::props::is_transform_key`]。
    /// 判据是「**变了**」，不是「变成了什么」：回到恒等的那一帧同样会移走。
    pub fn mark_moved(&mut self) {
        self.moved = true;
    }

    /// 本帧绘制变换是否变过（见 [`Self::mark_moved`]）。
    pub fn moved(&self) -> bool {
        self.moved
    }

    /// 按事件身份深搜本子树，返回第一个 key 匹配的节点。
    ///
    /// 用**深度优先 + 文档序**：与 [`crate::input::focus::collect_focusable`] 的遍历
    /// 顺序一致，于是「按 key 查到的元素」与「Tab 到的元素」是同一个。
    pub fn find(&self, key: &ElementKey) -> Option<&Node> {
        if self.key() == Some(key) {
            return Some(self);
        }
        self.children.iter().find_map(|c| c.find(key))
    }

    /// 按事件身份查该元素的**窗口矩形**；不存在时返回 `None`。
    pub fn find_rect(&self, key: &ElementKey) -> Option<Rect> {
        self.find(key).map(|n| n.rect())
    }

    /// 收集本子树中所有带 key 节点的矩形（P1.2 `InputState::rect_of` 的数据源）。
    ///
    /// 深度优先、文档序；宿主在 `on_input` 之前对已布局的树调用一次，把快照塞进
    /// `InputState`，应用即可按 key 查「控件在哪」，与 `pointer_events` 同一坐标系。
    pub fn collect_keyed_rects(&self, out: &mut Vec<(ElementKey, Rect)>) {
        if let Some(k) = self.key() {
            out.push((k.clone(), self.rect()));
        }
        for child in &self.children {
            child.collect_keyed_rects(out);
        }
    }

    /// 本元素矩形在窗口里的**中心点**（布局几何中心）。
    pub fn center(&self) -> crate::core::Point {
        let r = self.rect();
        crate::core::Point::new(r.x + r.width * 0.5, r.y + r.height * 0.5)
    }

    /// 设置属性并按影响范围标脏。
    ///
    /// 属性自己声明是否影响布局（见 [`crate::property::PropertyChange::affects_layout`]），
    /// 调用方不必知道每个属性的语义。
    pub fn set_prop(&mut self, key: &'static PropertyKey, value: PropertyValue) {
        if let Some(change) = self.props.set_local(key, value) {
            self.dirty = self.dirty.merged(if change.affects_layout() {
                Dirty::Layout
            } else {
                Dirty::Paint
            });
            if self.dirty.needs_layout() {
                self.measure_cache = None;
            }
            // 绘制变换变了 ⇒ 节点「移走」：旧位置的像素没人清（脏区只算新位置）。
            if crate::props::is_transform_key(key) {
                self.mark_moved();
            }
        }
    }

    /// 设置**样式表**给的属性值并按影响范围标脏。
    ///
    /// 写在 `Styled` 层（低于 `Local`），所以应用代码的 `.with(...)` 仍然覆盖它。
    ///
    /// ⚠️ **为什么必须走这个方法而不能 `props_mut()` 直接改**：那样不产生脏标记，
    /// 于是「改了样式但画面不动」——而样式表正是每帧都在改的那一层。这个洞 B2 才补：
    /// 之前 `set_styled` 虽返回 `PropertyChange`，但 `Node` 上没有对应入口，
    /// 唯一的路是 `props_mut()`，而它**绕过了标脏**。
    ///
    /// 与 [`Self::set_prop`] 的差别只有一层：写 `Styled` 而不是 `Local`。
    /// 标脏逻辑**必须完全一致**——两边走偏的症状是
    /// 「同一种属性，源码里改会重排、样式表里改不会」。
    ///
    /// ⚠️ **「值没变就不标脏」这条在这个路径上尤其重要**：`apply` 每帧都会把同一条
    /// 规则再写一遍。若写同值也算变化，静止界面会永远在重绘——这是
    /// 「样式表导致 UI 永远不静止」这类 bug 的直接成因。
    pub fn set_styled_prop(&mut self, key: &'static PropertyKey, value: PropertyValue) {
        if self.props.set_styled_if_changed(key, value) {
            self.dirty = self.dirty.merged(if key.affects_layout() {
                Dirty::Layout
            } else {
                Dirty::Paint
            });
            if self.dirty.needs_layout() {
                self.measure_cache = None;
            }
            // 样式表也能改绘制变换（分类名一变，位移就变）—— 与本地值同一条路。
            if crate::props::is_transform_key(key) {
                self.mark_moved();
            }
        }
    }

    /// 写入样式值（**借用**入参）—— 见 [`Self::set_styled_prop`]。
    ///
    /// # 为什么要分两个
    ///
    /// 按值版在**调用点**就得克隆。而 [`crate::property::PropertyValue::Filter`]
    /// 持一个 `Vec<Filter>` —— 克隆它就是一次堆分配。
    ///
    /// 样式表每帧都把同一条规则再写一遍（`apply` 每次都跑），所以稳态下
    /// 每个带滤镜的节点每帧都要克隆一次滤镜链 —— 哪怕值一个字节都没变。
    ///
    /// 借用版只在**真的要写**的时候才克隆。
    pub fn set_styled_prop_ref(&mut self, key: &'static PropertyKey, value: &PropertyValue) {
        if self.props.set_styled_if_changed_ref(key, value) {
            self.dirty = self.dirty.merged(if key.affects_layout() {
                Dirty::Layout
            } else {
                Dirty::Paint
            });
            if self.dirty.needs_layout() {
                self.measure_cache = None;
            }
            if crate::props::is_transform_key(key) {
                self.mark_moved();
            }
        }
    }

    /// 拆掉**本轮没人再声明**的样式值，按影响范围标脏。
    ///
    /// [`Self::set_styled_prop`] 是「写」，本方法是「拆」—— 两者缺一不可，
    /// 少了拆的那一半，状态类消失后旧值会永久赖在节点上（症状：点一下取消勾选，
    /// 底色还是选中色；见 [`crate::property::PropertyStore::retain_styled`]）。
    ///
    /// 返回被拆下的键，供测试与诊断用。**只有真的拆下了东西才标脏** ——
    /// `apply` 每帧都跑一遍，写同值不算变化（见 [`Self::set_styled_prop`]），
    /// 拆不存在的东西也必须同样安静，否则静止界面会永远在重绘。
    pub fn retain_styled_props(
        &mut self,
        keep: impl Fn(&'static PropertyKey) -> bool,
    ) -> Vec<&'static PropertyKey> {
        let removed = self.props.retain_styled(keep);
        for key in &removed {
            self.dirty = self.dirty.merged(if key.affects_layout() {
                Dirty::Layout
            } else {
                Dirty::Paint
            });
            // 拆掉绘制变换 = 变换**变回默认值** ⇒ 同样是「移走」。
            if crate::props::is_transform_key(key) {
                self.mark_moved();
            }
        }
        if !removed.is_empty() && self.dirty.needs_layout() {
            self.measure_cache = None;
        }
        removed
    }

    /// 拆掉**本帧声明里没有**的本地属性，返回被拆下的键。
    ///
    /// 声明树是**真值**：`.with(...)` 这一帧没写的东西，就不该留在节点上。
    /// 与 [`Self::retain_styled_props`] 同源（只写不清 → 残值静默留存），区别是
    /// 这一层来自源码而不是样式表。
    ///
    /// 症状举例：控件写 `if closable { } else { .with(COLLAPSED, true) }`，
    /// 宿主把 `closable` 翻回 true 之后 `COLLAPSED` 仍赖着 —— 元素永远折叠着。
    pub fn retain_local_props(
        &mut self,
        keep: impl Fn(&'static PropertyKey) -> bool,
    ) -> Vec<&'static PropertyKey> {
        let removed = self.props.retain_local(keep);
        for key in &removed {
            self.dirty = self.dirty.merged(if key.affects_layout() {
                Dirty::Layout
            } else {
                Dirty::Paint
            });
        }
        if !removed.is_empty() && self.dirty.needs_layout() {
            self.measure_cache = None;
        }
        removed
    }

    /// 拆下唯一子节点并返回它。
    ///
    /// 给"只想检查某个已布局节点本身"的调用方用：布局必须从根开始（根决定子项矩形），
    /// 但断言关心的往往只是其中一个子项。
    ///
    /// # 为什么不叫 `only_child`
    ///
    /// 因为它在**子项数量不为 1 时直接 panic**。这不是"取第一个"那种宽容语义——
    /// 那样会让一个写错的测试断言悄悄读到错误的节点，而这里的错误一定来自测试自身。
    pub fn take_only_child(&mut self) -> Node {
        assert_eq!(
            self.children.len(),
            1,
            "take_only_child 要求恰好一个子节点，实得 {}",
            self.children.len()
        );
        self.children.remove(0)
    }

    /// 合并一个脏标记，**不**向子节点传播。返回是否真的变脏了。
    ///
    /// 专供 [`crate::diff`] 用。它已经**递归地对每个子节点各调一次**
    /// [`Node::mark_dirty`]，所以这里必须只改自己 —— 否则会把这次变化错误地盖到
    /// 那些其实没变的兄弟节点上（症状是"改一行文字，整棵列表都重排"）。
    pub(crate) fn merge_dirty(&mut self, level: Dirty) -> bool {
        let before = self.dirty;
        self.dirty = self.dirty.merged(level);
        self.dirty != before
    }

    /// 测量缓存里的尺寸（`None` = 没测过或已失效）。
    ///
    /// 排列趟用它复用刚测出的结果，而不是重跑一遍测量。
    pub(crate) fn cached_size(&self) -> Option<crate::core::Size> {
        self.measure_cache.as_ref().map(|(_, r)| r.size)
    }

    /// **子内容**的尺寸（DIP）。
    ///
    /// 布局跑完后才有值（没量过时是零）。滚动容器用它算「内容比视口大多少」
    /// —— 那是滚动范围与滚动条拇指长度的唯一来源。
    pub fn content_size(&self) -> crate::core::Size {
        self.measure_cache
            .as_ref()
            .map(|(_, r)| r.content)
            .unwrap_or_default()
    }

    /// 编译期烘焙的样式结果（WP-F）。
    ///
    /// 生产取值：所有构建模式（debug / release）都返回通过修订号校验的
    /// profile。旧版在 debug 下硬编码 `None`，导致 `apply` 的烘焙短路分支在
    /// 对拍里永远走不到 —— 两边都退化成全量匹配，"对拍"恒真（改了等于没改）。
    /// 现在全量 oracle 仍由 `apply_all` / `match_decls_full` 提供，短路分支的
    /// 等价性由 `zephyra-style` 的 parity 测试逐字节断言。
    pub fn baked_style_profile(&self) -> Option<&crate::layout::plan::BakedStyleProfile> {
        self.baked_profile
            .as_ref()
            .filter(|p| p.is_valid_for(self.bake_revision))
    }

    /// Debug-safe parity oracle: 与 [`Self::baked_style_profile`] 使用**完全相同**
    /// 的存取与修订号过滤，但保留独立的名字，方便"显式取 oracle"的调用方
    /// （以及测试）不依赖生产 accessor 的 cfg。
    /// Tests use this to compare baked declarations against the runtime path
    /// without needing a release build.
    pub fn baked_style_profile_oracle(&self) -> Option<&crate::layout::plan::BakedStyleProfile> {
        self.baked_profile
            .as_ref()
            .filter(|p| p.is_valid_for(self.bake_revision))
    }

    /// 编译期烘焙的布局结果（WP-F），仅在修订号与约束同时命中时生效。
    pub fn baked_layout_plan(
        &self,
        constraints: Constraints,
    ) -> Option<&crate::layout::plan::LayoutPlan> {
        self.layout_plan
            .as_ref()
            .filter(|p| p.is_valid_for(self.bake_revision) && p.matches(constraints))
    }

    /// 附加烘焙数据；由 zypui 在模板展开时按页表结果调用。
    pub fn set_baked(
        &mut self,
        revision: u64,
        profile: Option<crate::layout::plan::BakedStyleProfile>,
        plan: Option<crate::layout::plan::LayoutPlan>,
    ) {
        self.bake_revision = revision;
        self.baked_profile = profile.filter(|p| p.is_valid_for(revision));
        self.layout_plan = plan.filter(|p| p.is_valid_for(revision));
    }

    /// 当前烘焙修订号（用于热重载后的失效判定）。
    pub fn bake_revision(&self) -> u64 {
        self.bake_revision
    }

    /// 清掉烘焙数据（模板 / 样式表换版时由上层调用）。
    pub fn clear_baked(&mut self) {
        self.baked_profile = None;
        self.layout_plan = None;
        self.bake_revision = self.bake_revision.wrapping_add(1);
    }

    /// 命中缓存则返回尺寸（**只按约束做键**）。
    ///
    /// 视口曾经也是键的一部分，但它不参与任何布局计算：堆叠/弹性容器给子项的
    /// 主轴约束是 `INFINITY`，所以「只改窗口高度」时子树约束一个字都没变。
    /// 把视口放进键会让每次高度变化都误伤整棵树的缓存（每帧重新整形所有文字），
    /// 这与 `layout.rs` 里 `Stack::child_constraints` 的设计意图相反。
    /// `_viewport` 只为兼容既有调用方而保留，**不参与比较**。
    pub(crate) fn cached_measure(
        &self,
        constraints: Constraints,
        _viewport: crate::core::Size,
    ) -> Option<crate::core::Size> {
        if let Some(plan) = self.baked_layout_plan(constraints) {
            return Some(plan.measure.size);
        }
        self.measure_cache
            .as_ref()
            .and_then(|(c, r)| (*c == constraints).then_some(r.size))
    }

    /// 写入测量缓存（键只有约束；视口仅占位，不参与）。
    pub(crate) fn cache_measure(
        &mut self,
        constraints: Constraints,
        _viewport: crate::core::Size,
        result: MeasureResult,
    ) {
        self.measure_cache = Some((constraints, result));
    }

    /// 写入已摆放的矩形。只应由 [`crate::layout`] 的排列趟调用。
    pub(crate) fn set_rect(&mut self, rect: Rect) {
        self.arranged_rect = rect;
    }
}

/// 自底向上重算整棵树的 `Node::dirty_layout_descendants`。
///
/// 一帧里布局脏标记的来源不止一处：diff 自己沿父链归并，`Styler::apply` 却
/// 是逐节点直接 `set_styled_prop`（没有父上下文可就地更新祖先）。所以这里在
/// diff / apply / post_diff 之后整树扫一遍（每帧 O(N) 一次），把「后代有没有
/// 布局脏」沿父链归并上去；换来的是 [`Node::subtree_needs_layout`] 在
/// `measure()` 里的每次调用都是 O(1)，全树布局从 O(N²) 降回 O(N)。
pub fn recompute_layout_descendants(node: &mut Node) {
    let mut descendants = 0u32;
    for child in node.children_mut() {
        recompute_layout_descendants(child);
        if child.dirty.needs_layout() || child.dirty_layout_descendants > 0 {
            descendants += 1;
        }
    }
    node.dirty_layout_descendants = descendants;
}

/// 清除脏标记（重排 + 渲染完成后由宿主调用）。
///
/// **必须有这一步**，否则脏标记只增不减，`needs_layout` 会永久停在 true，
/// 「本帧要不要重排」这个判断就失去意义。真实宿主在 layout+render 走完后调用它。
///
/// # ⚠ 这里**故意不清** `measure_cache`
///
/// 本函数早先会递归清掉测量缓存，那是**错的**，而且错得很贵：
///
/// - 官方把缓存放在 `CLayoutStorage::m_previousAvailableSize`
///   （`uielement.cpp:4223-4226`），它是**跨帧存活**的 —— 静止时每一帧
///   `Measure()` 都会拿它做一次精确比较然后整个子树跳过测量；
/// - 我们每帧调一次 `clear_dirty`，于是缓存每帧被清 ⇒ **每一帧都重测整棵树**、
///   重新整形所有文字。那是布局里最贵的一步，而它本来一次都不该发生。
///
/// 缓存的失效时机只有一处：**某个布局相关属性被改**。那已经由
/// [`Node::mark_dirty`] / [`Node::set_prop`] / [`Node::set_styled_prop`] /
/// `retain_*` 各自负责（它们都在 `needs_layout()` 时清缓存）。
/// 换句话说，"脏标记清空"与"测量结果过期"是两件事 ——
/// 前者每帧都发生，后者只在属性变化时发生。
///
/// 门禁：`zephyra-core/tests/layout_cache_tests.rs::steady_state_does_not_remeasure`
/// （改之前它是红的，每帧 6 次整形）。
pub fn clear_dirty(node: &mut Node) {
    node.dirty = Dirty::None;
    node.moved = false;
    for child in node.children_mut() {
        clear_dirty(child);
    }
    // 自底向上的聚合 recompute：清完之后整棵树都不脏 ⇒ 计数归零。
    // 放在子树递归之后写，语义与 `recompute_layout_descendants` 一致。
    node.dirty_layout_descendants = 0;
}

#[cfg(test)]
#[path = "../tests/unit/node_prop_tests.rs"]
mod node_prop_tests;

#[cfg(test)]
mod dirty_descendants_tests {
    use super::*;
    use crate::element::Element;

    /// 把一颗三层树（root → mid → leaf）彻底清干净。
    fn clean_tree() -> Node {
        let el = Element::new(crate::id::NodeTag::Box)
            .with_key("root")
            .with_children([Element::new(crate::id::NodeTag::Box)
                .with_key("mid")
                .with_children([Element::new(crate::id::NodeTag::Box).with_key("leaf")])]);
        let mut root = Node::from_element(&el);
        clear_dirty(&mut root);
        root
    }

    /// 深叶变脏后，O(1) 聚合计数让所有祖先的 `subtree_needs_layout()` 报 true；
    /// `clear_dirty` 之后归零。
    #[test]
    fn dirty_leaf_makes_ancestors_report_needs_layout_in_o1() {
        let mut root = clean_tree();
        assert!(!root.subtree_needs_layout());

        // 直接标脏最深一层（这正是 apply 逐节点标脏、祖先无上下文的形状）。
        let leaf = &mut root.children_mut()[0].children_mut()[0];
        leaf.mark_dirty(Dirty::Layout);
        // 没有 recompute 之前祖先不知道（父级没被直接标脏）。
        assert_eq!(root.dirty_layout_descendants, 0);

        recompute_layout_descendants(&mut root);
        assert_eq!(root.children_mut()[0].dirty_layout_descendants, 1);
        assert_eq!(root.dirty_layout_descendants, 1);
        assert!(root.subtree_needs_layout());
        assert!(root.children_mut()[0].subtree_needs_layout());
        assert!(root.children_mut()[0].children_mut()[0].subtree_needs_layout());

        clear_dirty(&mut root);
        assert_eq!(root.dirty_layout_descendants, 0);
        assert_eq!(root.children_mut()[0].dirty_layout_descendants, 0);
        assert!(!root.subtree_needs_layout());
    }

    /// 两个不同子树各脏一处 ⇒ 计数是 2（不是 1）；证实它真是计数而非 bool。
    #[test]
    fn multiple_dirty_descendants_accumulate() {
        let el = Element::new(crate::id::NodeTag::Box)
            .with_key("root")
            .with_children([
                Element::new(crate::id::NodeTag::Box).with_key("a"),
                Element::new(crate::id::NodeTag::Box).with_key("b"),
            ]);
        let mut root = Node::from_element(&el);
        clear_dirty(&mut root);
        root.children_mut()[0].mark_dirty(Dirty::Layout);
        root.children_mut()[1].mark_dirty(Dirty::Layout);
        recompute_layout_descendants(&mut root);
        assert_eq!(root.dirty_layout_descendants, 2);
        assert!(root.subtree_needs_layout());
    }
}
