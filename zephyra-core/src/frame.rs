//! 帧缓存：把「这一帧画什么」的决策**完整收进核心里**。
//!
//! # 这份文件存在的理由
//!
//! 在它出现之前，散落着同一件事的三块状态住在**宿主**里：
//!
//! | 原来在 | 内容 |
//! |---|---|
//! | `zephyra-winit/src/lib.rs` 的 `node: Option<Node>` | 保留树 |
//! | 同上的 `list: DisplayList` | 本帧要画的命令 |
//! | 同上的 `needs_layout: bool` / `dirty: bool` | 要不要重排 / 要不要重绘 |
//!
//! 而它们的**数据**全在核心里（[`Node`] / [`DisplayList`] / [`Dirty`] /
//! [`DiffStats`]），宿主只是拿着 core 的零件自己编排。这违反
//! `zephyra/zephyra-base/README.md` 的第二条契约 ——「不决定画什么」：宿主读
//! `Node::dirty()` 来决定跳过 `paint::render`，那正是在决定这一帧画什么。
//!
//! 现在这件事只有一个地方做：[`FrameCache::frame`]。宿主问一个问题
//! （「这一帧的 DisplayList 是什么」），拿到 [`FrameOutcome`]，然后只回答
//! 另一个问题（「我要不要把它推上屏」）。
//!
//! # core 与 base 的分工
//!
//! | | 谁 |
//! |---|---|
//! | 这一帧的 `DisplayList` 是什么 ——**含「与上次逐字节相同」** | **core**（本模块） |
//! | 哪块区域脏了（纯几何） | **core** |
//! | scissor 怎么设、局部 clear 怎么做 | base（D3D API） |
//! | 要不要 present（flip model / vsync） | base |
//! | 事件触发（resize / ptr_of / 按键） | base（Win32 词汇） |
//!
//! # ⚠️ 为什么跨帧局部重绘不可行（所以 [`Damage`] 只用于帧内 scissor）
//!
//! 两个宿主都用 flip model（`DXGI_SWAP_EFFECT_FLIP_DISCARD`，DComp 路径是
//! `FLIP_SEQUENTIAL`），而 flip model 下 `Present` **之后**后缓冲内容未定义 ——
//! 任何要 present 的帧都必须重画整个目标。所以 [`Damage`] **不是**给宿主用来
//! 「跳过脏区外的像素」的，那在当前模型下根本不成立。它只有一个用途：
//! **帧内**限制光栅化范围（scissor），省脏区外的填充率。
//!
//! Skia 同样没有跨帧的 damage 跟踪（`SkSurface::damage` 全仓零命中）—— 不是
//! 偷懒，是这个交换链模型的限制。
//!
//! # 真正省下来的东西
//!
//! [`crate::paint::render`] 与 `quad::expand` 在本模块出现之前是**每帧无条件**跑的
//! （`out.clear()` + 全树递归）。实测（demo，45 节点）四阶段合计 162 µs：
//!
//! | 阶段 | 耗时 | 干净帧能否省 |
//! |---|---|---|
//! | view | 41 µs | ✗ —— 必须跑才知道有没有变（应用代码） |
//! | diff | 8 µs | ✗ —— 同上 |
//! | paint | 73 µs | **✓** |
//! | expand | 40 µs | **✓** |
//!
//! 省掉后 162 → 49 µs，外加一次 present。触发场景很常见：鼠标在空白画布上移动 ——
//! 宿主照旧置脏、走完 diff，但 `hovered` 前后都是 `None`，`diff` 零产出，于是
//! [`FrameOutcome::Unchanged`]，宿主连 present 都不用做。
//!
//! 剩下的 49 µs 是地板：除非应用自己复用声明树（那是架构改动），否则
//! `view()` 必须跑才能知道有没有变。

use std::time::{Duration, Instant};

use crate::context::Context;
use crate::core::Rect;
use crate::diff::{diff, DiffStats};
use crate::element::Element;
use crate::id::ElementKey;
use crate::node::{clear_dirty, recompute_layout_descendants, Dirty, Node};
use crate::paint::DisplayList;
use crate::tooltip;

/// 本帧需要重画的范围。
///
/// 消费方只有 base，且**只能**用于帧内 scissor —— 见模块文档里 flip model 那段。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Damage {
    /// 整帧。无法收窄时的保守答案。
    Full,
    /// 一个矩形（绝对坐标、DIP）。
    Rect(Rect),
}

impl Damage {
    /// 是否覆盖整帧。
    ///
    /// 宿主据此决定要不要调 scissor —— `Full` 时设全屏与不设等价，而设了要多一次
    /// API 调用与一次状态变化。
    pub fn is_full(&self) -> bool {
        matches!(self, Damage::Full)
    }
}

impl std::fmt::Display for Damage {
    /// 短形式：`Full` / `Rect(x,y,w,h)`。
    ///
    /// # 为什么要有这个形态
    ///
    /// 调试桥的 `stats` 要把「这一帧重画了多大范围」摆出来 —— 残影类缺陷的
    /// 判据正是「这一帧是整帧还是局部」。而 `Debug` 的
    /// `Rect(Rect { x: 0.0, y: 0.0, width: 40.0, height: 24.0 })`
    /// 塞进一行统计里太长，读的人要自己截。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Damage::Full => f.write_str("Full"),
            Damage::Rect(r) => write!(
                f,
                "Rect({:.0},{:.0},{:.0}x{:.0})",
                r.x, r.y, r.width, r.height
            ),
        }
    }
}

/// 一帧的结果。
///
/// # 为什么 [`FrameOutcome::Unchanged`] 是独立变体而不是「列表为空」
///
/// 因为宿主要据此**整帧跳过**，包括不 present。返回空列表会诱导宿主去
/// 「渲染一个空帧」—— 而那在 flip model 下会把未定义的后缓冲推上屏。
#[derive(Debug)]
pub enum FrameOutcome<'a> {
    /// 与上次交给宿主的 `DisplayList` **逐字节相同** —— 宿主可以什么都不做。
    Unchanged,
    /// 列表已更新（可能是整树重建，也可能是若干子树重算）。
    Updated {
        /// 本帧要画的命令。
        list: &'a DisplayList,
        /// 对账统计。
        stats: DiffStats,
        /// 本帧脏区，供宿主做帧内 scissor。
        damage: Damage,
    },
}

/// 一帧内各阶段的耗时（微秒）。
///
/// # 为什么在 core 里测
///
/// 宿主只看得到「整帧多久」，看不到**哪一段**慢。而这几段的成本差着数量级：
/// 对账是逐节点比属性，样式注入是逐节点查规则表，布局与绘制是递归。
/// 没有分段就只能靠猜 —— 而本仓的 dev-log 里大半的性能结论都是「猜出来的」。
///
/// # 为什么不是「可选开关」
///
/// 每段一次 [`std::time::Instant::now`] 在 release 下约 20 ns，五段共约 100 ns ——
/// 相对一帧 30~80 µs 是 0.1% 量级。而**恒开**有一个好处：任何一次
/// 「这帧为什么慢了」都能直接读到分段数字，不需要改代码重编。
///
/// # 为什么用 `u32` 微秒
///
/// 一帧超过 4295 秒才溢出 —— 那不是「一帧」，那是程序挂住了。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StageTimings {
    /// 声明 → 保留（`diff`）。
    pub diff_us: u32,
    /// 样式注入（`Styler::apply`）。
    pub style_us: u32,
    /// 脏区扫描（`tree_needs_layout` + `scan`）。
    pub scan_us: u32,
    /// 布局（`layout`）。
    pub layout_us: u32,
    /// 降级（`paint::render`）。
    pub paint_us: u32,
    /// `frame()` 整体（含上面五段之外的部分）。
    pub total_us: u32,
}

impl StageTimings {
    /// 各段之和（不含 `total_us`）。
    ///
    /// 用来判断「有没有代码没被计时」—— 差得远就说明计时点之间漏了东西。
    pub fn sum_us(&self) -> u32 {
        self.diff_us + self.style_us + self.scan_us + self.layout_us + self.paint_us
    }
}

/// 跨帧存活的保留树 + `DisplayList`。
///
/// # 为什么 `DisplayList` 也归它管
///
/// 因为「这一帧画什么」与「上一帧画了什么」是同一个问题的两面。分开放两个地方，
/// 就必然出现「列表是新的、树是旧的」这种组合，而那种组合没法判断能不能跳过。
///
/// 稳态零分配：[`DisplayList::clear`] 保留容量，所以 [`Self::frame`] 在稳态下
/// 不新增分配。
// `Node` 不派生 `Debug`（它持 `PropertyStore`，而那里面有用户自定义值，
// 打印出来没有可读性）。要打印整个缓存用 `node().map(|n| n.tag())`。
/// 应用侧后处理钩子类型（动画等）。只写 paint 属性，不碰布局盒。
type PostBuildHook = Box<dyn FnMut(&mut Node)>;

/// 目标名。`RenderFrame` 是主名；`FrameCache` 保留为兼容别名。
#[derive(Default)]
pub struct RenderFrame {
    node: Option<Node>,
    list: DisplayList,
    viewport: (f32, f32),
    forced: bool,
    styler: Option<Box<dyn crate::styler::Styler>>,
    /// 应用侧的后处理钩子（如声明式动画：按外部 progress 写 paint 属性）。
    /// 在 diff 与样式应用之后、布局之前运行；钩子只能写 paint 属性，
    /// 不得改布局盒（见 docs/developer/syntax.md 的四所有权）。
    post_diff: Option<PostBuildHook>,
    diff_scratch: crate::diff::Scratch,
    /// 脏矩形暂存。**跨帧复用** —— 每帧新建一个 `Vec` 是一次堆分配，
    /// 而稳态下这一段每帧都跑（脏区扫描不因「没变化」而跳过）。
    dirty_rects: Vec<Rect>,
    /// 上一帧的分段耗时。
    timings: StageTimings,
    /// 当前悬停的元素（由宿主每帧喂进来）。
    hovered: Option<ElementKey>,
    /// 悬停开始时刻，用来算 tooltip 延迟。
    tooltip_since: Option<Instant>,
    /// tooltip 是否正在显示（用于检测「刚出现 / 刚消失」的边沿）。
    tooltip_visible: bool,
    /// 悬停元素是否真的带 tooltip；避免对没有 tooltip 的元素也请求唤醒。
    tooltip_has_target: bool,
    /// 悬停多久才显示 tooltip。默认 [`tooltip::DEFAULT_TOOLTIP_DELAY`]。
    tooltip_delay: Duration,
    #[cfg(debug_assertions)]
    debug_paint_oracle: bool,
}

/// 兼容别名（P4：主名为 [`RenderFrame`]）。
pub type FrameCache = RenderFrame;

impl RenderFrame {
    /// 空缓存。首帧 [`Self::frame`] 会建树。
    pub fn new() -> Self {
        Self::default()
    }

    /// 保留树，供命中测试用（[`crate::hit`] / [`crate::input`] 都按节点树走）。
    ///
    /// 首帧之前是 `None` —— 命中测试那时无几何可测，与今天宿主侧
    /// `self.node.as_ref()` 的判据一致。
    pub fn node(&self) -> Option<&Node> {
        self.node.as_ref()
    }

    /// 可变地取保留树，给「布局后直接调整已存在的子树」用
    /// （见 [`crate::node::Node::children_mut`]）。
    ///
    /// # ⚠ 改了之后必须自己标脏
    ///
    /// 绕过 `diff` 的改动**不留痕**，所以调用方有责任
    /// [`crate::node::Node::mark_dirty`]。这不是本模块的要求，而是保留式模型的
    /// 固有性质：框架不可能猜到外部改动过。
    ///
    /// 这也正是 [`Self::frame`] 的跳过判据**不用** [`DiffStats::is_noop`] 的原因
    /// —— 那条判据看不见这里的改动。
    ///
    /// 首帧之前是 `None`（还没有树可改）。
    pub fn node_mut(&mut self) -> Option<&mut Node> {
        self.node.as_mut()
    }

    /// 上一帧的 `DisplayList`（不含本帧）。
    ///
    /// 主要给测试与诊断用；宿主该读 [`FrameOutcome`] 里那份。
    pub fn list(&self) -> &DisplayList {
        &self.list
    }

    /// 强制下一次 [`Self::frame`] 重渲，即便没有任何节点被标脏。
    ///
    /// # 为什么需要它
    ///
    /// [`FrameOutcome::Unchanged`] 的含义是「列表与上次交给宿主的逐字节相同」，
    /// 宿主据此跳过绘制**与 present**。但有一帧可能没被成功推上屏 —— 窗口在
    /// 两次 present 之间被 resize、device removed、或者宿主主动决定重来一次。
    /// 那时若不打断，下一帧 core 仍会说 `Unchanged`，宿主就永远不画了 ——
    /// 窗口停在空白，而**任何计数器都正常**。
    ///
    /// 这是纯 CPU 的一次赋值，不涉及 GPU，所以任何时候都能安全调用。
    pub fn invalidate(&mut self) {
        self.forced = true;
    }

    /// 宿主把当前悬停元素喂进来（来自命中测试 / `InputState::hovered`）。
    ///
    /// 悬停变化时会顺手 [`Self::invalidate`]，保证「气泡立刻消失 / 新延迟开始」
    /// 那一帧一定被画。值没变则是纯比较，零副作用。
    pub fn set_hovered(&mut self, hovered: Option<ElementKey>) {
        if self.hovered == hovered {
            return;
        }
        self.hovered = hovered;
        self.tooltip_since = if self.hovered.is_some() {
            Some(Instant::now())
        } else {
            None
        };
        self.tooltip_visible = false;
        self.tooltip_has_target = false;
        self.invalidate();
    }

    /// 当前悬停元素（诊断用）。
    pub fn hovered(&self) -> Option<&ElementKey> {
        self.hovered.as_ref()
    }

    /// 改 tooltip 的悬停延迟。默认 [`tooltip::DEFAULT_TOOLTIP_DELAY`]。
    pub fn set_tooltip_delay(&mut self, delay: Duration) {
        self.tooltip_delay = delay;
    }

    /// tooltip 的延迟是否已经到点、但气泡还没被画出来。
    ///
    /// 宿主用它把 `dirty` 置真：空闲时事件循环是睡着的，必须有这一条才会
    /// 再跑一帧把气泡画上屏。
    pub fn tooltip_due(&self) -> bool {
        !self.tooltip_visible
            && self.tooltip_has_target
            && self
                .tooltip_since
                .is_some_and(|at| at.elapsed() >= self.tooltip_delay)
    }

    /// tooltip 正在等延迟结束时，宿主该在哪个时刻再泵一帧。
    ///
    /// 返回 `None` 表示不需要额外唤醒（没有悬停 / 没有 tooltip / 已经显示 /
    /// 已经到点该由 [`Self::tooltip_due`] 直接触发帧）。
    pub fn tooltip_wake_at(&self) -> Option<Instant> {
        if self.tooltip_visible || !self.tooltip_has_target || self.tooltip_due() {
            return None;
        }
        self.tooltip_since.map(|at| at + self.tooltip_delay)
    }

    /// 这一帧是否正在显示 tooltip（诊断用）。
    pub fn tooltip_visible(&self) -> bool {
        self.tooltip_visible
    }

    /// 装一个样式注入点（每帧 diff 之后、布局之前调用）。
    pub fn set_styler(&mut self, styler: Box<dyn crate::styler::Styler>) {
        self.styler = Some(styler);
        self.invalidate();
    }

    /// 装一个应用侧后处理钩子（每帧 diff + 样式之后、布局之前调用）。
    /// 动画接入走这条路：钩子读 `animation-progress` 写 paint 属性，不碰布局盒。
    pub fn set_post_diff(&mut self, hook: PostBuildHook) {
        self.post_diff = Some(hook);
        self.invalidate();
    }

    /// P2b：开启后，`Updated` 帧会与全量重绘 oracle 比较 `DisplayList`（debug only）。
    #[cfg(debug_assertions)]
    pub fn set_debug_paint_oracle(&mut self, enabled: bool) {
        self.debug_paint_oracle = enabled;
    }

    /// 推进一帧：声明 → 对账 → （必要时）布局 → 降级。
    ///
    /// `viewport` 是窗口的 DIP 尺寸。根节点由布局**铺满**它，所以它同时也是
    /// 「窗口尺寸变了没有」的判据。
    ///
    /// 返回 [`FrameOutcome::Unchanged`] 时，本帧**不做**任何绘制数据变更 ——
    /// 上一帧的 [`Self::list`] 仍然有效，且与宿主已经推上屏的那份一致。
    pub fn frame(
        &mut self,
        element: &Element,
        ctx: Context<'_>,
        viewport: (f32, f32),
    ) -> FrameOutcome<'_> {
        let first = self.node.is_none();
        let frame_started = std::time::Instant::now();
        let mut timings = StageTimings::default();

        // ---- 1. 声明 → 保留 ----
        //
        // 首帧走 `Node::from_element` + 一次 `diff`，与今天宿主侧的写法逐字相同。
        let t0 = std::time::Instant::now();
        let stats = match &mut self.node {
            None => {
                let mut n = Node::from_element(element);
                let s = diff(&mut n, element);
                self.node = Some(n);
                s
            }
            Some(node) => crate::diff::diff_with(node, element, &mut self.diff_scratch),
        };
        timings.diff_us = t0.elapsed().as_micros() as u32;

        // ---- 1.2 悬停状态类（声明式 hover）----
        //
        // 命中测试给出的悬停元素自动带上 `hovered` 分类名，于是样式表里任何
        // `control.foo.hovered { … }` 规则都由既有的 `Styler` 正常命中 —— 应用
        // 不必再在 `view()` 里逐控件算 hover。排在 diff 之后（否则会被分类名对账
        // 冲掉）、styler 之前（否则本帧的规则匹配不到）。
        // 分类名下一帧由 diff 从声明树重建，因此悬停消失时它自然退出。
        if let (Some(key), Some(node)) = (self.hovered.as_ref(), self.node.as_mut()) {
            apply_hover_class(node, key);
        }

        // ---- 1.5 应用样式 ----
        //
        // ⚠️ **必须在 diff 之后、布局之前**，这是硬契约：
        // diff 在 tag 变化时整个替换节点，替换会把 `Styled` 层一起丢掉 ——
        // 排在 diff 之前等于白写；排在布局之后，改尺寸的样式要等下一帧。
        let t0 = std::time::Instant::now();
        if let (Some(styler), Some(node)) = (self.styler.as_mut(), self.node.as_mut()) {
            styler.apply(node);
        }
        timings.style_us = t0.elapsed().as_micros() as u32;

        // ---- 1.6 应用侧后处理（动画等）----
        //
        // 与样式同一位置：diff 之后、布局之前。钩子只写 paint 属性，所以不会
        // 触发重排；它写出的 PATH_DATA / OPACITY 由后面的 diff 对账送到 DisplayList。
        if let (Some(hook), Some(node)) = (self.post_diff.as_mut(), self.node.as_mut()) {
            hook(node);
        }

        // 把这一帧所有来源（diff / apply / post_diff）写下的布局脏标记归并成
        // 祖先上的 O(1) 聚合计数。`apply` 是逐节点直接标脏、没有父上下文，
        // 所以 `subtree_needs_layout()` 的计数必须在这里整树重算一次（O(N)），
        // 否则 `measure()` 里每个节点各做一次 O(子树) 递归 ⇒ 全树 O(N²)。
        if let Some(node) = self.node.as_mut() {
            recompute_layout_descendants(node);
        }

        // ---- 1.7 tooltip 延迟判定 ----
        //
        // 只对「真的带 tooltip 的悬停元素」计时；气泡出现 / 消失是独立的一帧，
        // 靠 `forced` 保证即便树里没有任何脏节点也会被画出来。
        let tooltip_ready = {
            let has_target = self
                .hovered
                .as_ref()
                .and_then(|key| self.node.as_ref().and_then(|node| node.find(key)))
                .is_some_and(tooltip::tooltip_text_is_some);
            self.tooltip_has_target = has_target;
            let ready = has_target
                && self
                    .tooltip_since
                    .is_some_and(|at| at.elapsed() >= self.tooltip_delay);
            let changed = ready != self.tooltip_visible;
            self.tooltip_visible = ready;
            changed
        };

        // ---- 2. 要不要重排 ----
        //
        // 四个来源：首帧、视口变了、**样式刚写了布局键**、`diff` 说要重排。
        //
        // ⚠ 第三项是本节新增的，也正是「为什么只有 resize 才重排」的答案：
        //
        // `apply` 排在 **diff 之后**（硬契约，见 `zephyra-style/src/apply.rs`
        // 模块文档），所以 `stats.needs_layout()` 算的是 apply **之前**的树 ——
        // 它对「hover/press 改了 padding / width / collapsed」一无所知。
        //
        // 于是这类几何变化走的是：`apply` 写出新值 ⇒ `set_styled_prop` 标
        // `Dirty::Layout` ⇒ 第 3 步的 `scan` 看到有脏 ⇒ **重绘**，但**没重排**。
        // 症状是「hover 改了尺寸，而布局盒还是旧的」—— 字形按新 padding 画、
        // 命中测试按旧矩形判，两者都对不上。鼠标移动只翻分类名，所以这条路径
        // 以前只能靠 resize 或整树改动来触发。
        //
        // 判据改成直接读树上的脏标记：谁标了 `Dirty::Layout` 就要重排，
        // 不问它是 diff 标的还是 apply 标的。
        let resized = !first && self.viewport != viewport;
        // 脏矩形暂存**跨帧复用**（[`Self::dirty_rects`]）：稳态下这一段每帧都跑，
        // 每帧新建一个 `Vec` 就是一次堆分配。
        self.dirty_rects.clear();
        let mut force_full = false;
        let t0 = std::time::Instant::now();
        let (need_layout, some_dirty) = match self.node.as_ref() {
            // 首帧 / 视口变了 ⇒ 一定重排，也就不必再遍历。
            Some(_) if first || resized => (true, true),
            Some(node) => {
                let layout_dirty = tree_needs_layout(node);
                (
                    layout_dirty || stats.needs_layout(),
                    scan(
                        node,
                        ctx,
                        crate::visual::VisualState::ROOT,
                        &mut self.dirty_rects,
                        &mut force_full,
                    ) || layout_dirty,
                )
            }
            // 树建不起来（`element` 与 `Node::from_element` 抛不出东西，纯防御）。
            None => (true, true),
        };
        timings.scan_us = t0.elapsed().as_micros() as u32;
        if need_layout {
            let t0 = std::time::Instant::now();
            if let Some(node) = self.node.as_mut() {
                crate::layout::layout(node, Rect::new(0.0, 0.0, viewport.0, viewport.1), ctx);
            }
            timings.layout_us = t0.elapsed().as_micros() as u32;
        }

        // ---- 3. 能不能整帧跳过 ----
        //
        // ⚠ 判据**不是** `stats.is_noop()`。那条判据漏掉一条路径：
        // `Node::children_mut()` 明确允许宿主直接改子树、绕过 diff，那种改动
        // 不留痕，除非调用方自己 `mark_dirty`。
        //
        // 所以真实判据是「树里有没有节点的 dirty 不是 None」。`Dirty` 派生自
        // `Ord` 且 `None` 是最小值，所以 `!= None` 等价于 `>= Dirty::Paint`。
        let forced = std::mem::take(&mut self.forced) || tooltip_ready;

        if !forced && !some_dirty {
            // 稳态：树没变、列表还是上次那份。宿主可整帧跳过，连 present 都省。
            //
            // ⚠ 分段耗时**照样记**：稳态帧同样跑了 diff / 样式 / 脏区扫描三段，
            // 而那三段正是稳态下的全部成本。不记的话，调试桥读到的永远是
            // 「上一次真的重画了」的那一帧 —— 排查「静止时为什么还吃 CPU」时
            // 看到的会是重画帧的数字，答非所问。
            timings.total_us = frame_started.elapsed().as_micros() as u32;
            self.timings = timings;
            return FrameOutcome::Unchanged;
        }

        // ---- 4. 脏区 ----
        //
        // 收窄只在**确定没东西被移走**时才是对的：脏矩形之外的像素必须已经被
        // 上一帧画对，否则就会留下残影。所以这些情况一律退让成 `Full`：
        //
        // | 情况 | 为什么不能收窄 |
        // |---|---|
        // | `forced` | 宿主显式要求可靠重画（主题切换 / present 恢复等），即便树上
        //   只有局部脏节点，清屏色与全局解析上下文也可能已变，必须整帧重来 |
        // | 重排过 | 节点会移动/收缩，**旧**位置必须重画而我们没有旧矩形快照 |
        // | 结构增删/移动 | 被删节点留下的像素没人负责重画 |
        // | 有脏节点被折叠/变换移走 | 折叠或绘制变换让旧位置必须重画而我们没有旧矩形快照 |
        //
        // 「重排 → Full」省掉的是整个「布局前给每节点快照绝对矩形」的机制。
        // 代价是窗口内任何重排都退化成整帧 —— 而重排本来就意味着大面积变化，
        // 那时脏矩形也帮不上多少。真正受益的是纯交互帧（hover / 按下 / 改色），
        // 它们不重排。
        let structural = stats.inserted > 0 || stats.removed > 0 || stats.moved > 0;
        // `force_full`：有脏节点的**绘制变换**变过（translate / scale）。
        // 这类节点会「移走」——旧位置的像素得有人清，但我们没有上一帧的旧矩形
        // 快照。不整帧重来就会在旧位置留残影（长按把手续涨到 1.5 时最明显）。
        let damage =
            if forced || need_layout || structural || force_full || self.dirty_rects.is_empty() {
                Damage::Full
            } else {
                Damage::Rect(union(&self.dirty_rects))
            };

        // ---- 5. 降级 + 清脏 ----
        //
        // 顺序不能反：脏标记是 `damage` 的**输入**，清掉了就再也算不出矩形。
        let t0 = std::time::Instant::now();
        // tooltip 的目标在绘制趟之前取好（只读树），随后作为浮层 overlay 交给
        // 绘制趟：它的字形与主树共用同一趟图集收敛，不会跨 revision 串位。
        let tooltip_target = if self.tooltip_visible {
            self.hovered
                .as_ref()
                .and_then(|key| self.node.as_ref().and_then(|node| node.find(key)))
                .and_then(tooltip::target_for)
        } else {
            None
        };
        let overlay = |out: &mut DisplayList, pass_ctx: Context<'_>| {
            if let Some(target) = &tooltip_target {
                tooltip::append(out, target, pass_ctx, viewport);
            }
        };
        if let Some(node) = self.node.as_mut() {
            crate::paint::render_with_overlay(node, ctx, &mut self.list, &overlay);
            #[cfg(debug_assertions)]
            if self.debug_paint_oracle {
                let mut oracle = DisplayList::default();
                crate::paint::render_with_overlay(node, ctx, &mut oracle, &overlay);
                debug_assert_eq!(
                    self.list, oracle,
                    "P2b paint oracle: DisplayList diverged from full repaint"
                );
            }
            clear_dirty(node);
        }
        timings.paint_us = t0.elapsed().as_micros() as u32;
        timings.total_us = frame_started.elapsed().as_micros() as u32;
        self.timings = timings;
        self.viewport = viewport;

        FrameOutcome::Updated {
            list: &self.list,
            stats,
            damage,
        }
    }

    /// 上一帧的分段耗时。
    ///
    /// 宿主与调试桥据此回答「这一帧慢在哪一段」—— 这是**读出来的**，不用猜。
    ///
    /// ⚠ 稳态帧（宿主走了 `Unchanged` 分支）只跑了 diff / 样式 / 脏区扫描三段，
    /// 于是 `layout_us` 与 `paint_us` 是 **0**。这不是「那两段不花钱」，而是
    /// 「那两段**没跑**」—— 读的人要按「没画 = 没花」理解。
    pub fn timings(&self) -> StageTimings {
        self.timings
    }
}

/// 悬停状态分类名。
///
/// 命中测试选中的元素在帧生成时自动带上这个名字，于是 `.zstyle` 里
/// `control.some-button.hovered { … }` 之类的规则可以直接命中。
pub const HOVERED_CLASS: &str = "hovered";

/// 给 key 匹配的节点补上 [`HOVERED_CLASS`]。已有时不重复追加。
fn apply_hover_class(node: &mut Node, key: &ElementKey) {
    if node.key() == Some(key) {
        if !node.styles.contains(&HOVERED_CLASS) {
            node.styles.push(HOVERED_CLASS);
        }
        return;
    }
    for child in node.children_mut() {
        apply_hover_class(child, key);
    }
}

/// 树上**任一**节点是否标了 `Dirty::Layout` 及以上。
///
/// # 为什么需要它 —— 「为什么只有 resize 才更新布局」的答案
///
/// `FrameCache::frame` 的重排判据原先只有三项：首帧、视口变了、`diff` 说要重排。
/// 而 `apply` 排在 diff **之后**，它写出的布局键（`padding` / `width` /
/// `collapsed`…）会经 [`Node::set_styled_prop`] 标上 `Dirty::Layout`，
/// 但那个判据**不读树上的脏标记**，于是只重绘、不重排。
///
/// 鼠标移动只翻分类名 ⇒ hover 改了 padding 而布局盒还是旧的 ⇒ 字形按新 padding
/// 画、命中测试按旧矩形判，两套几何。改成直接读树之后，任何来源标了
/// `Dirty::Layout` 都会重排 —— 包括 hover / press 驱动的几何变化。
///
/// 不提前返回：与 [`scan`] 同理，早退会漏掉兄弟子树里的布局脏节点。
fn tree_needs_layout(node: &Node) -> bool {
    node.subtree_needs_layout()
}

fn scan(
    node: &Node,
    ctx: Context<'_>,
    parent: crate::visual::VisualState,
    out: &mut Vec<Rect>,
    force_full: &mut bool,
) -> bool {
    let dirty = node.dirty() != Dirty::None;
    if node.is_collapsed(ctx) {
        return dirty;
    }
    // D11: root clears ancestor accumulated translate; own translate still applies.
    // D2/D8/D17: damage uses visual bounds + filter/decoration outsets and unions text.
    let (state, own_translate) = crate::visual::enter(node, ctx, parent);
    if dirty {
        let bounds = crate::visual::damage_bounds(node, ctx, own_translate);
        out.push(bounds);
        // 绘制变换**变过**的脏节点会「移走」：新位置清得掉，旧位置的像素却没人
        // 负责清（没有旧矩形快照）=> 只能整帧重来，否则留下把手/投影的残影。
        //
        // ⚠ 判据是「变过」（`moved`），**不是**「当前变换非恒等」：
        // 把手从 20px 滑回 0 时，落点那一帧的变换恰好是恒等 —— 按「非恒等」判
        // 会漏掉它，于是脏区收窄成把手的新矩形，旧位置的把手就留在屏幕上
        // （两个把手并排）。见 `damage_falls_back_to_full_when_a_dirty_node_returns_to_identity_transform`。
        if node.moved()
            || node.translate_x(ctx) != 0.0
            || node.translate_y(ctx) != 0.0
            || node.scale_x(ctx) != 1.0
            || node.scale_y(ctx) != 1.0
        {
            *force_full = true;
        }
    }
    // 不能在这里提前返回：早退会漏掉后面兄弟子树里的脏节点，于是脏矩形偏小。
    let mut any = dirty;
    for child in node.children() {
        any |= scan(child, ctx, state, out, force_full);
    }
    any
}

/// 矩形并集。
fn union(rects: &[Rect]) -> Rect {
    let mut it = rects.iter();
    let first = it.next().expect("union 的入参非空（调用点已判）");
    let (mut x0, mut y0) = (first.x, first.y);
    let (mut x1, mut y1) = (first.right(), first.bottom());
    for r in it {
        x0 = x0.min(r.x);
        y0 = y0.min(r.y);
        x1 = x1.max(r.right());
        y1 = y1.max(r.bottom());
    }
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}
