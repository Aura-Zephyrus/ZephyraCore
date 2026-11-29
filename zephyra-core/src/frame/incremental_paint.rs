//! 增量绘制脏度分析：判断哪些子树需要重绘。
//!
//! 实际的增量绘制逻辑待 paint.rs 公开更多 API 后实现。
//! 当前仅提供脏度分析，供 frame.rs 决策是否可跳过全量绘制。

use crate::node::{Dirty, Node};

/// progress 落在开区间 (0,1) 的动画节点即使没被标脏也必须重绘：
/// 宿主可能绕过 diff 直接把 progress 写进 props（WP-A 的 oracle 就这么做）。
fn animation_in_flight(node: &Node) -> bool {
    use crate::props;

    node.props()
        .lookup(&props::ANIMATION_PROGRESS)
        .and_then(|(v, _)| v.get::<f32>())
        .is_some_and(|p| p > 0.0 && p < 1.0)
}

/// 脏度缓存：记录哪些子树需要重绘（含后代）。
#[derive(Default)]
pub struct PaintDirtyCache {
    /// DFS 序下标 -> 该子树是否包含脏节点
    need_repaint: Vec<bool>,
    /// DFS 序下标 -> 子树节点数（用于跳过遍历）
    subtree_len: Vec<usize>,
}

impl PaintDirtyCache {
    pub fn clear(&mut self) {
        self.need_repaint.clear();
        self.subtree_len.clear();
    }

    /// 分析树的脏度，填充缓存。
    pub fn analyze(&mut self, root: &Node) {
        self.clear();
        Self::walk(root, &mut self.need_repaint, &mut self.subtree_len);
    }

    fn walk(node: &Node, need: &mut Vec<bool>, subtree_len: &mut Vec<usize>) -> bool {
        let idx = need.len();
        need.push(false);
        subtree_len.push(1);

        let mut any = node.dirty() != Dirty::None || animation_in_flight(node);
        for child in node.children() {
            // 递归前记下孩子在 DFS 序里的起点：递归结束后它的整棵子树都落在
            // `[child_idx, len)`，`subtree_len[child_idx]` 才是它的子树大小。
            // 旧写法把 `last()`（最后一个访问到的叶子）当成孩子子树大小，
            // 非叶子孩子会少算，根节点的汇总因此永远偏小。
            let child_idx = need.len();
            any |= Self::walk(child, need, subtree_len);
            subtree_len[idx] += subtree_len[child_idx];
        }
        need[idx] = any;
        any
    }

    /// 判断 DFS 序下标处的子树是否需要重绘。
    pub fn needs_repaint(&self, idx: usize) -> bool {
        self.need_repaint.get(idx).copied().unwrap_or(true)
    }

    /// 获取子树长度（用于跳过遍历）。
    pub fn subtree_len(&self, idx: usize) -> usize {
        self.subtree_len.get(idx).copied().unwrap_or(1)
    }

    /// 统计需要重绘的节点数（用于决定是否值得增量绘制）。
    #[cfg(debug_assertions)]
    pub fn dirty_node_count(&self) -> usize {
        self.need_repaint.iter().filter(|&&n| n).count()
    }

    /// 统计总节点数。
    #[cfg(debug_assertions)]
    pub fn total_node_count(&self) -> usize {
        self.need_repaint.len()
    }

    /// 脏节点比例。若比例很低，增量绘制收益大。
    #[cfg(debug_assertions)]
    pub fn dirty_ratio(&self) -> f32 {
        if self.total_node_count() == 0 {
            0.0
        } else {
            self.dirty_node_count() as f32 / self.total_node_count() as f32
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element::Element;
    use crate::id::NodeTag;

    #[test]
    fn dirty_cache_identifies_dirty_subtrees() {
        let root = Element::new(NodeTag::Box).with_key("root").with_children([
            Element::new(NodeTag::Box).with_key("clean"),
            Element::new(NodeTag::Box).with_key("dirty"),
        ]);

        let mut node = crate::node::Node::from_element(&root);
        crate::node::clear_dirty(&mut node);

        // 标记 dirty 子树为脏
        if let Some(dirty_child) = node.children_mut().get_mut(1) {
            dirty_child.mark_dirty(Dirty::Paint);
        }

        let mut cache = PaintDirtyCache::default();
        cache.analyze(&node);

        assert_eq!(cache.total_node_count(), 3);
        assert_eq!(cache.dirty_node_count(), 2); // dirty 节点 + root（因有脏后代）
        assert!(cache.dirty_ratio() > 0.5);
    }

    #[test]
    fn clean_tree_has_zero_dirty_ratio() {
        let root = Element::new(NodeTag::Box)
            .with_key("root")
            .with_children([Element::new(NodeTag::Box).with_key("child")]);

        let mut node = crate::node::Node::from_element(&root);
        crate::node::clear_dirty(&mut node);

        let mut cache = PaintDirtyCache::default();
        cache.analyze(&node);

        assert_eq!(cache.dirty_node_count(), 0);
        assert_eq!(cache.dirty_ratio(), 0.0);
    }

    #[test]
    fn subtree_len_counts_each_whole_subtree_not_its_last_leaf() {
        // root -> [a -> [a1], b -> [b1, b2]]
        let root = Element::new(NodeTag::Box).with_key("root").with_children([
            Element::new(NodeTag::Box)
                .with_key("a")
                .with_children([Element::new(NodeTag::Text).with_key("a1")]),
            Element::new(NodeTag::Box).with_key("b").with_children([
                Element::new(NodeTag::Text).with_key("b1"),
                Element::new(NodeTag::Text).with_key("b2"),
            ]),
        ]);
        let node = crate::node::Node::from_element(&root);
        let mut cache = PaintDirtyCache::default();
        cache.analyze(&node);

        assert_eq!(cache.total_node_count(), 6);
        // DFS 序：root(0), a(1), a1(2), b(3), b1(4), b2(5)
        assert_eq!(cache.subtree_len(5), 1);
        assert_eq!(cache.subtree_len(3), 3, "b + b1 + b2");
        assert_eq!(cache.subtree_len(1), 2, "a + a1");
        assert_eq!(cache.subtree_len(0), 6, "整棵树");
        assert_eq!(cache.subtree_len(6), 1, "越界退化值");
    }

    #[test]
    fn animation_progress_in_flight_forces_repaint_on_a_clean_tree() {
        let root = Element::new(NodeTag::Box).with_key("root").with(
            &crate::props::ANIMATION_PROGRESS,
            crate::property::PropertyValue::float(0.5),
        );
        let mut node = crate::node::Node::from_element(&root);
        crate::node::clear_dirty(&mut node);
        assert_eq!(node.dirty(), Dirty::None);

        let mut cache = PaintDirtyCache::default();
        cache.analyze(&node);
        assert!(
            cache.needs_repaint(0),
            "宿主直接写 progress 时也必须重绘（H1–H7）"
        );
    }
}
