//! 身份：元素按什么配对。
//!
//! [`crate::diff`] 要回答的唯一问题是「新的这个是不是旧的同一个」。答案只靠两个
//! 东西：[`NodeTag`]（类型能否就地复用）与 [`ElementKey`]（同一类型里的哪一个）。
//!
//! 它们住在自己的模块里，而不是并进 [`crate::element`] 或 [`crate::node`] ——
//! 因为 `Element`（声明）与 `Node`（保留）**双方**都要用这两个概念，而它们不属于
//! 其中任何一方。把它们塞进其中一个，剩下那个就得反向依赖，那不叫分层。
//!
//! # `DomId`：身份，不是缓存，更不是外观
//!
//! 第三个概念 [`DomId`] 也住在这里，理由完全相同：`Element` 与 `Node` 都要带它，
//! 而它**不属于任何一侧的语义**。它只是一个不透明的 `u64`，回答「这是同一个 DOM
//! 位置吗」，不回答「它长什么样」。
//!
//! 边界必须说死：
//!
//! - `DomId` 只做**身份配对**。它没有颜色、尺寸、状态位，也不提供任何写入外观的
//!   入口；`page/path/variant/inst_key/elem_key` 五个输入被折进一个 `u64`，目的
//!   只是让不同页面、不同结构路径、不同 `For` 实例、不同组件实例互不碰撞。
//! - 身份与可缓存性解耦：一个节点有唯一 `DomId` 不代表它一定能缓存；能不能缓存
//!   是 `Node.cache_slot` / `CachePolicy` 那一层的事。
//! - diff 复制身份而不是重算身份：无身份声明的声明树沿用保留树里旧节点的
//!   `DomId`；声明树换了身份（替换、换页、`For` 的 track_key 变了）就必须换节点，
//!   旧的缓存槽随之丢弃。
//! - `DomId::fresh()` 是给没有显式结构的调用方的**进程内单调**后备身份（保留页号
//!   `u64::MAX`）。需要跨帧稳定身份的模板系统应当显式给根一个 [`DomId::root`]，
//!   子树路径由此确定，那才是确定性的、可重现的身份。

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

/// 节点标签（用于 diff 配对）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeTag {
    /// 文本节点。
    Text,
    /// 图像节点。
    Image,
    /// 布局/结构容器（zypui `<box>`）。
    Box,
    /// 控件（具体类型由控件层定义）。
    Control,
}

/// DOM 身份：不透明的 `u64`，只用来回答「是不是同一个 DOM 位置」。
///
/// # 五个输入，一个 `u64`
///
/// 概念上身份是 `(page, path, variant, inst_key, elem_key)` 五元组：
///
/// - `page`：隔离页。换页的缓存绝不互相命中；
/// - `path`：模板里的结构路径（`mix_site` / 兄弟序号），模板同一处才是同一身份；
/// - `variant`：`For` 的 `track_key` 与索引一起折进来，避免「同名的第 N 项」碰撞；
/// - `inst_key`：组件实例 key，避免两个同名组件互相顶替；
/// - `elem_key`：页面内元素 key。
///
/// 它们被 FNV-1a 风格的混合折成一个 `u64`，**不**保留可逆的字段访问器 —— 这是
/// 刻意的：身份只能比较与派生，不能被业务代码拆开当外观参数用。
///
/// # 默认与后备
///
/// [`DomId::NONE`] = 0 表示「尚未分配」。声明树默认取这个值，diff 见到它就沿用
/// 保留树旧节点的身份，因此老调用方不写 `DomId` 也完全保持原行为。
/// [`DomId::fresh`] 用原子计数器发单调身份（结果永不为 0），只作为无结构信息时的
/// 后备；它不保证跨进程一致，跨进程一致请显式用 [`DomId::root`] + [`DomId::child`]。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DomId(u64);

impl DomId {
    /// 未分配（声明树默认值，diff 据此沿用旧身份）。
    pub const NONE: DomId = DomId(0);

    /// 进程内后备身份专用的页号；显式树身份不要使用这个值。
    const FRESH_PAGE: u64 = u64::MAX;

    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

    fn mix5(page: u64, path: u64, variant: u64, inst_key: u64, elem_key: u64) -> u64 {
        let mut h = Self::FNV_OFFSET;
        // 域分隔标签：保证 (1,2,3,0,0) 与 (1,2,0,3,0) 不会换位数就撞上。
        for (tag, value) in [
            (0xa1u8, page),
            (0xa2, path),
            (0xa3, variant),
            (0xa4, inst_key),
            (0xa5, elem_key),
        ] {
            h = (h ^ u64::from(tag)).wrapping_mul(Self::FNV_PRIME);
            h = (h ^ value).wrapping_mul(Self::FNV_PRIME);
        }
        h
    }

    /// 由五个概念字段构造身份。结果永不等于 [`Self::NONE`]。
    pub fn new(page: u64, path: u64, variant: u64, inst_key: u64, elem_key: u64) -> Self {
        let h = Self::mix5(page, path, variant, inst_key, elem_key);
        Self(if h == 0 { 1 } else { h })
    }

    /// 一棵显式树（或一个页面）的根身份。
    pub fn root(page: u64) -> Self {
        Self::new(page, 0, 0, 0, 0)
    }

    /// 沿结构路径派生第 `index` 个子节点身份。
    pub fn child(self, index: usize) -> Self {
        Self::new(self.0, index as u64, 0, 0, 0)
    }

    /// `For` 的一个实例：`track_key` 与 `index` **同时**进 `variant` 与 `path`，
    /// 于是「同 track_key 不同索引」和「同索引不同 track_key」都不会碰撞。
    pub fn for_branch(self, track_key: u64, index: usize) -> Self {
        let variant = Self::mix5(track_key, index as u64, 0, 0, 0);
        Self::new(self.0, index as u64, variant, 0, 0)
    }

    /// 组件实例的 `inst_key`：同名组件的不同实例不共享身份。
    pub fn component(self, inst_key: u64) -> Self {
        Self::new(self.0, 0, 0, inst_key, 0)
    }

    /// 页面内元素 key（事件 key 的哈希值，不要求静态字符串）。
    pub fn element(self, elem_key: u64) -> Self {
        Self::new(self.0, 0, 0, 0, elem_key)
    }

    /// 进程内单调后备身份。跨进程稳定性请改用 [`Self::root`] / [`Self::child`]。
    pub fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        Self::new(Self::FRESH_PAGE, n, 0, 0, 0)
    }

    /// 是否为「未分配」。
    pub fn is_none(self) -> bool {
        self == Self::NONE
    }

    /// 不透明的数值表示（日志 / 断言用，不用于身份比较以外的地方）。
    pub fn as_u64(self) -> u64 {
        self.0
    }
}

impl fmt::Debug for DomId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DomId({:016x})", self.0)
    }
}

/// 元素类型标签。
///
/// diff 用它判断「能否就地复用」。用枚举而非 `TypeId` 是为了让「宿主定义了自定义
/// 元素类型」这件事在类型层面就是非法的——自定义元素应当是一个实现了
/// [`ElementKind`] 的新类型，而不是在字符串里登记。
pub trait ElementKind {
    /// 该元素对应的 Node 类型标签。
    fn node_tag(&self) -> NodeTag;
}

/// 元素身份。
///
/// # 为什么 `Name` 是 `&'static str` 而不是 `Arc<str>`
///
/// `Arc<str>` 在这里**只**提供共享所有权，而没有任何消费者需要它：
///
/// - 所有来源都是 `&'static str`（`with_key(impl Into<ElementKey>)` 的实际入参
///   全是字面量或 `'static` 常量）—— 字符串本来就活到进程结束，refcount 增删
///   纯属白做；
/// - 消费者只比内容（`PartialEq` / `Hash`），不持有、不跨帧保存；
/// - 而声明树**每帧重建**：demo 的 45 个节点 = 每帧 45 次 `Arc::from` 堆分配，
///   分配完立刻随树丢掉。这是"算出来只是为了扔掉"的又一个实例。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ElementKey {
    /// 整数 id。
    Id(u64),
    /// 静态字符串 id。
    Name(&'static str),
}

impl From<&'static str> for ElementKey {
    fn from(s: &'static str) -> Self {
        ElementKey::Name(s)
    }
}

impl From<u64> for ElementKey {
    fn from(v: u64) -> Self {
        ElementKey::Id(v)
    }
}

impl ElementKey {
    /// 名字形式的 key（`Id` 形式返回 `None`）。
    ///
    /// 供测试与调试断言用。宿主做事件路由时应当比较整个 key（`PartialEq`）而不是名字——
    /// 字符串比较在每次输入事件上都是不必要的开销。
    pub fn as_name(&self) -> Option<&'static str> {
        match self {
            ElementKey::Name(n) => Some(n),
            ElementKey::Id(_) => None,
        }
    }
}

impl std::fmt::Display for ElementKey {
    /// 人读形式。**只用于日志与断言**，不要拿它做身份比较 ——
    /// 身份靠 `PartialEq`（`Id` 是整数，不是字符串）。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ElementKey::Id(v) => write!(f, "#{v}"),
            ElementKey::Name(n) => write!(f, "{n}"),
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/id/mod.rs"]
mod id_tests;
