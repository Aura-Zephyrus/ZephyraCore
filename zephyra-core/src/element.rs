//! 声明：一棵 [`Element`] 树描述「我想要什么」。
//!
//! 每次「重建」产生一棵，轻量、可丢弃。它与 [`crate::node::Node`]（保留状态）的
//! 配对规则写在 [`crate::diff`]。
//!
//! # 为什么刻意不给「万能构造器」
//!
//! 刻意**不**提供通用构造器 + `Vec<Element>` 字段：那等于把「什么都能塞」的
//! 袋子暴露给所有代码，[`crate::id::ElementKind`] 也就无从约束。真实 API 由本
//! crate 的构造函数或宏提供，字段保持私有。

use crate::id::{DomId, ElementKey, NodeTag};
use crate::property::{PropertyKey, PropertyStore, PropertyValue};
use std::sync::Arc;

/// 声明式元素。
#[derive(Clone)]
pub struct Element {
    tag: NodeTag,
    /// DOM 身份（缓存的钥匙）。默认是 [`DomId::NONE`]：声明树每次重建都拿不到
    /// 稳定身份，此时 diff 会沿用保留树旧节点的身份；显式给定的身份由模板层
    /// （`zypui` 的 `mix_site` / `For` track_key / 组件 inst_key）计算。
    ///
    /// 这里**只存身份**，不存任何外观状态：颜色、尺寸、状态位都还在 `props` /
    /// `styles` 里。把外观写进身份会让缓存按值分裂，直接破坏跨帧复用。
    dom_id: DomId,
    /// 身份是显式给的（模板层的 track_key / inst_key），还是父级路径派生的。
    /// 父级换身份时只重算派生身份，显式身份必须保留。
    dom_id_explicit: bool,
    key: Option<ElementKey>,
    /// 样式分类名。**只**给样式表的选择器用，与 [`Self::key`] 无关。
    ///
    /// # 为什么单独一份，不复用 `key`
    ///
    /// `key` 是**事件路由**的身份（哪个按钮被点了），`style` 是**外观**的分类
    /// （这一组元素长什么样）。两者用途不同、变更时机也不同：
    /// key 一辈子不变，style 会随状态切（`danger` / `compact`）。
    ///
    /// # 为什么必须是字面量，不能带判断
    ///
    /// `.style(if x { "a" })` = 源码在挑外观，那是立规要禁的。
    /// 判断写在外面、只把结论传进来：
    ///
    /// ```rust,ignore
    /// let name = if low { "danger" } else { "normal" };   // 判断在这里
    /// Button::new().style(name)                             // 这里只有一个词
    /// ```
    styles: Vec<&'static str>,
    props: PropertyStore,
    /// 子节点使用共享句柄：per-element 缓存命中时可零拷贝复用子树输出。
    children: Vec<Arc<Element>>,
    /// 编译期烘焙的样式 / 布局结果（WP-F）。声明树每帧重建，这里只作为
    /// `Node::from_element` 的搬运入口；不参与 diff 的外观比较。
    baked_profile: Option<crate::layout::plan::BakedStyleProfile>,
    layout_plan: Option<crate::layout::plan::LayoutPlan>,
    bake_revision: u64,
}

impl Element {
    /// 创建一个元素（供本 crate 的构造函数与控件层使用）。
    pub fn new(tag: NodeTag) -> Self {
        Self {
            tag,
            dom_id: DomId::NONE,
            dom_id_explicit: false,
            key: None,
            styles: Vec::new(),
            props: PropertyStore::new(),
            children: Vec::new(),
            baked_profile: None,
            layout_plan: None,
            bake_revision: 0,
        }
    }

    /// 附加编译期烘焙结果（由 zypui 展开模板时按页表调用）。
    pub fn with_baked(
        mut self,
        revision: u64,
        profile: Option<crate::layout::plan::BakedStyleProfile>,
        plan: Option<crate::layout::plan::LayoutPlan>,
    ) -> Self {
        self.set_baked(revision, profile, plan);
        self
    }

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

    pub fn baked_profile(&self) -> Option<&crate::layout::plan::BakedStyleProfile> {
        self.baked_profile.as_ref()
    }

    pub fn layout_plan(&self) -> Option<&crate::layout::plan::LayoutPlan> {
        self.layout_plan.as_ref()
    }

    pub fn bake_revision(&self) -> u64 {
        self.bake_revision
    }

    /// 设置属性。
    ///
    /// `key` 必须是 `&'static` —— 属性键的身份就是它的地址（见
    /// [`crate::property::PropertyKey`]），而 [`PropertyStore::set_local`] 把这份
    /// 身份原样带进 [`crate::property::PropertyChange`]。收 `&'static` 让这条约束
    /// 由类型保证，而不是靠"调用方记得用 static 定义"。
    ///
    /// ⚠ `set_local` 的返回值**这里直接丢掉**。它只为 [`crate::node::Node::set_prop`]
    /// 存在（那条路径要靠它决定标 `Layout` 还是 `Paint` 脏）。声明树不需要 —— 声明树
    /// 本来就是"每帧重建、无状态"的。
    ///
    /// ⚠ 所以这里走 [`crate::property::PropertyStore::set_local_plain`] 而不是
    /// `set_local`：后者会**克隆**一份值放进变更记录，而那份记录在这里被丢掉 ——
    /// 于是每次声明都白克隆一次（`Str` 是引用计数加减，`Filter` 是堆分配）。
    pub fn with(mut self, key: &'static PropertyKey, value: PropertyValue) -> Self {
        self.props.set_local_plain(key, value);
        self
    }

    /// 设置子节点（兼容路径：拥有的子节点会被包装为共享句柄）。
    pub fn with_children(mut self, children: impl IntoIterator<Item = Element>) -> Self {
        self.children = children.into_iter().map(Arc::new).collect();
        self.propagate_ids();
        self
    }

    /// 设置已共享的子节点（per-element 缓存命中时的零拷贝路径）。
    pub fn with_shared_children(
        mut self,
        children: impl IntoIterator<Item = Arc<Element>>,
    ) -> Self {
        self.children = children.into_iter().collect();
        self.propagate_ids();
        self
    }

    /// 显式设置本节点（及其尚未分配的 descendants）的 DOM 身份。
    ///
    /// 子节点已经显式给定的身份**不被覆盖**——模板层可能先为 `For` / 组件
    /// 实例算好了带 variant / inst_key 的身份，父级的路径派生不能把它抹掉。
    pub fn with_dom_id(mut self, id: DomId) -> Self {
        self.set_dom_id(id);
        self
    }

    /// 原地版本（模板构造过程中需要按结构路径逐层赋值时使用）。
    pub fn set_dom_id(&mut self, id: DomId) {
        self.dom_id = id;
        self.dom_id_explicit = true;
        self.propagate_ids();
    }

    /// 本元素的 DOM 身份；[`DomId::NONE`] 表示未显式分配。
    pub fn dom_id(&self) -> DomId {
        self.dom_id
    }

    /// 把自己的路径身份传给尚无身份的子孙；已有身份的保持原样，只给它的
    /// 后代补齐路径。
    fn assign_ids(&mut self, inherited: DomId) {
        if !self.dom_id_explicit {
            self.dom_id = inherited;
            self.dom_id_explicit = false;
        }
        self.propagate_ids();
    }

    /// `self.dom_id` 定了以后，给未分配的子节点按兄弟序号派生身份。
    ///
    /// # 为什么不能无条件 `Arc::make_mut`
    ///
    /// `make_mut` 在 `Arc` 被共享时**克隆整棵子树**并换成新分配 —— 那会让
    /// `diff` 里 `Arc::ptr_eq(old, el)` 的「同一份声明输入」快路径失效，共享
    /// 子树从此每帧全量下探。身份已经正确（显式给定，或已按同一父级派生过）
    /// 时根本没有东西要写，直接跳过才是正解：既保住 Arc 身份，也省掉克隆。
    fn propagate_ids(&mut self) {
        if self.dom_id == DomId::NONE {
            return;
        }
        for (i, child) in self.children.iter_mut().enumerate() {
            let inherited = self.dom_id.child(i);
            // 显式身份由模板层负责，且设置时已经对其后代派生过；
            // 派生身份若已等于 inherited，说明此前走过同一条路径。
            // 两种情况都无需写子节点 —— 共享的 Arc 必须原样保留。
            if child.dom_id_explicit || child.dom_id == inherited {
                continue;
            }
            // 只有真的需要改身份时才写；此时 `make_mut` 的 clone-on-write
            // 是必要的（共享子树不能被就地改写）。
            Arc::make_mut(child).assign_ids(inherited);
        }
    }

    /// 设置稳定 key（让 diff 按身份而非位置配对）。
    pub fn with_key(mut self, key: impl Into<ElementKey>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// 加一个样式分类名（对应样式表里的 `.名字`）。
    ///
    /// 这是**源码里唯一能碰外观的地方**——但它只给一个词，不给任何值。
    /// 「这个名字长什么样」全部在样式表里。
    pub fn style(mut self, name: &'static str) -> Self {
        self.styles.push(name);
        self
    }

    /// 一次加多个样式分类名。
    ///
    /// 语义同 [`Self::style`] 连调多次，只是省几次调用。
    pub fn styles(mut self, names: impl IntoIterator<Item = &'static str>) -> Self {
        self.styles.extend(names);
        self
    }

    /// 类型标签。
    pub fn tag(&self) -> NodeTag {
        self.tag
    }

    /// 稳定 key。
    pub fn key(&self) -> Option<&ElementKey> {
        self.key.as_ref()
    }

    /// 样式分类名。
    pub fn style_names(&self) -> &[&'static str] {
        &self.styles
    }

    /// 属性表。
    pub fn props(&self) -> &PropertyStore {
        &self.props
    }

    /// 子节点（共享句柄）。
    pub fn children(&self) -> &[Arc<Element>] {
        &self.children
    }

    /// 按 `&Element` 视图迭代子节点（兼容 diff/paint 等消费方的常见写法）。
    pub fn child_elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().map(|c| c.as_ref())
    }

    /// 是否为「无子树」的叶子元素（diff 时可跳过结构比对）。
    pub fn is_leaf(&self) -> bool {
        self.children.is_empty()
    }
}

#[cfg(test)]
mod dom_id_sharing_tests {
    use super::*;

    #[test]
    fn shared_child_arc_is_preserved_when_its_id_already_matches() {
        let parent = DomId::root(9);
        let child = Arc::new(Element::new(NodeTag::Text).with_dom_id(parent.child(0)));
        let original = Arc::clone(&child);
        let tree = Element::new(NodeTag::Box)
            .with_dom_id(parent)
            .with_shared_children([child]);
        assert!(
            Arc::ptr_eq(&tree.children()[0], &original),
            "身份已正确时不得 clone-on-write 打断 diff 的 Arc::ptr_eq 快路径"
        );
        assert_eq!(tree.children()[0].dom_id(), parent.child(0));
    }

    #[test]
    fn explicit_child_id_is_kept_and_arc_is_preserved() {
        let parent = DomId::root(10);
        let own = DomId::root(77).child(3);
        let child = Arc::new(Element::new(NodeTag::Control).with_dom_id(own));
        let original = Arc::clone(&child);
        let tree = Element::new(NodeTag::Box)
            .with_dom_id(parent)
            .with_shared_children([child]);
        assert!(Arc::ptr_eq(&tree.children()[0], &original));
        assert_eq!(tree.children()[0].dom_id(), own, "父级派生不得抹掉显式身份");
    }

    #[test]
    fn derived_ids_still_reach_children_that_need_them() {
        let parent = DomId::root(11);
        let tree = Element::new(NodeTag::Box)
            .with_dom_id(parent)
            .with_children([Element::new(NodeTag::Text), Element::new(NodeTag::Text)]);
        assert_eq!(tree.children()[0].dom_id(), parent.child(0));
        assert_eq!(tree.children()[1].dom_id(), parent.child(1));
    }
}
