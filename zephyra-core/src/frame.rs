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
use crate::core::{Point, Rect};
use crate::diff::{diff, DiffStats};
use crate::element::Element;
use crate::id::ElementKey;
use crate::node::{clear_dirty, recompute_layout_descendants, Dirty, Node};
use crate::paint::DisplayList;
use crate::parallel::{ParallelOptions, ParallelRuntime};
use crate::tooltip;

pub use parallel_pipeline::ParallelFault;

// R2：增量样式应用（干净子树不重新匹配规则）。实现放在 `frame/` 子模块，
// 本文件只负责接线与帧内时序。
#[path = "frame/style_cache.rs"]
mod style_cache;

// R3：增量绘制脏度分析。
#[path = "frame/incremental_paint.rs"]
mod incremental_paint;

// WP3-CORE：两阶段并行帧管线。只在本文件里接线；paint/parallel 的私有实现
// 一个字都不改。
#[path = "frame/parallel_pipeline.rs"]
mod parallel_pipeline;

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

/// 近期帧耗时环的容量（[`FrameTimingRing`] 的样本上限）。
///
/// 20 帧约等于 60 FPS 下的三分之一秒：足够滤掉单帧毛刺，又不至于让 p95
/// 滞后到失去诊断价值。容量是编译期常量，backing `Vec` 因此只分配一次。
pub const TIMING_RING_CAPACITY: usize = 20;

/// 近期帧总耗时（`total_us`）的**定容环**。
///
/// # 为什么是独立类型而不是 [`StageTimings`] 的字段
///
/// [`StageTimings`] 是「上一帧」的快照，被宿主按值拷贝（它派生 `Copy`，
/// 本仓既有的结构体字面量也直接构造它）。给它塞一个会增长的容器会同时
/// 破坏这两点。于是「环 + 计数器」单独成为 [`RenderFrame`] 的字段，
/// 而 [`StageTimings`] 只新增不占空间的百分位快捷方法。
///
/// # 零分配
///
/// 构造时按 [`TIMING_RING_CAPACITY`] 预留一次容量；写满之后只覆盖最旧样本，
/// 所以 [`Self::push`] 在稳态下不分配。百分位计算走栈上定长数组，也不分配。
#[derive(Debug, Clone)]
pub struct FrameTimingRing {
    /// 已写入的样本（长度不超过容量；写满后按 `next` 环形覆盖）。
    samples: Vec<u32>,
    /// 下一个覆盖位置（未写满时无意义）。
    next: usize,
}

impl Default for FrameTimingRing {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameTimingRing {
    /// 预留容量的空环。
    pub fn new() -> Self {
        Self {
            samples: Vec::with_capacity(TIMING_RING_CAPACITY),
            next: 0,
        }
    }

    /// 写入一帧的总耗时；写满后覆盖最旧样本。
    pub fn push(&mut self, total_us: u32) {
        if self.samples.len() < TIMING_RING_CAPACITY {
            self.samples.push(total_us);
        } else {
            self.samples[self.next] = total_us;
            self.next = (self.next + 1) % TIMING_RING_CAPACITY;
        }
    }

    /// 当前样本数。
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// 是否还没有样本。
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// backing `Vec` 的已分配容量（零分配测试的观测点）。
    pub fn backing_capacity(&self) -> usize {
        self.samples.capacity()
    }

    /// 当前样本（诊断 / 测试用，顺序为写入顺序）。
    pub fn samples(&self) -> &[u32] {
        &self.samples
    }

    /// 清空样本；容量保留。
    pub fn clear(&mut self) {
        self.samples.clear();
        self.next = 0;
    }

    /// 整数百分位（0..=100），忽略值为 0 的样本。
    ///
    /// # 定义（必须写死，否则「p95 会不会被单个离群值挪动」没有判据）
    ///
    /// 取非零样本排序后的第 `ceil(pct * n / 100)` 个（**零基**下标，钳到
    /// `n - 1`）。20 帧里若有 19 个 100 µs 与 1 个 10 000 µs：
    /// p50 下标 `ceil(10) = 10` ⇒ 100 µs（没被离群值挪动）；
    /// p95 下标 `ceil(19) = 19` ⇒ 10 000 µs（被挪动）。全程整数运算，
    /// 无浮点、无插值。
    pub fn percentile_us(&self, pct: u32) -> u32 {
        let mut buf = [0u32; TIMING_RING_CAPACITY];
        let mut n = 0usize;
        for &sample in &self.samples {
            if sample != 0 {
                buf[n] = sample;
                n += 1;
            }
        }
        if n == 0 {
            return 0;
        }
        buf[..n].sort_unstable();
        let pct = pct.min(100) as usize;
        let index = (pct * n).div_ceil(100).min(n - 1);
        buf[index]
    }

    /// 第 50 百分位（非零样本）。
    pub fn p50_us(&self) -> u32 {
        self.percentile_us(50)
    }

    /// 第 95 百分位（非零样本）。
    pub fn p95_us(&self) -> u32 {
        self.percentile_us(95)
    }
}

impl StageTimings {
    /// 近期帧总耗时的 p50（非零样本，整数运算）。
    ///
    /// 这是 [`StageTimings`] 的纯扩展点：分段耗时本身按帧拷贝，百分位只能
    /// 从跨帧的 [`FrameTimingRing`] 读。
    pub fn p50_us(ring: &FrameTimingRing) -> u32 {
        ring.p50_us()
    }

    /// 近期帧总耗时的 p95（非零样本，整数运算）。
    pub fn p95_us(ring: &FrameTimingRing) -> u32 {
        ring.p95_us()
    }
}

/// 一帧交给后端的**批次提示**（纯数据，不是渲染指令）。
///
/// 后端据此决定要不要把相邻命令合成一次 draw；批次是否合法仍由
/// `DisplayList` 的排序与相邻同纹理约束决定 —— 核心不替后端做决定。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatchHint {
    /// 本帧命令条数。
    pub command_count: u32,
    /// 本帧用到的合成层数量。
    pub layer_count: u32,
}

/// 从 [`DisplayList`] 推导批次提示，**不分配**。
///
/// `DisplayList::layers()` 每次都会新建一个 `Vec`；稳态帧每帧调它就会破坏
/// 零分配承诺。合成层只有四种（见 `zephyra-vector` 的 `Layer`），用定长
/// 布尔表去重即可。
pub fn batch_hint(list: &DisplayList) -> BatchHint {
    let mut present = [false; 4];
    let mut command_count = 0u32;
    for item in list.iter() {
        command_count = command_count.saturating_add(1);
        let layer = item.key.layer as usize;
        if let Some(slot) = present.get_mut(layer) {
            *slot = true;
        }
    }
    BatchHint {
        command_count,
        layer_count: present.iter().filter(|&&seen| seen).count() as u32,
    }
}

/// 跨帧的**纯计数器**：缓存命中、跳过绘制与批次提示。
///
/// 全部用 `u64` + `saturating_add`：长时间运行的宿主里计数器溢出回绕成 0，
/// 会让「帧数」这类单调量突然倒退，比停下来更误导。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameCounters {
    /// 累计处理的帧数。
    pub frames_total: u64,
    /// 与上一帧逐字节相同、整帧跳过的帧数。
    pub frames_unchanged: u64,
    /// 产出新列表的帧数。
    pub frames_updated: u64,
    /// 真正跑过 paint 的帧数。
    pub paint_runs: u64,
    /// 跳过 paint（与 present）的帧数。
    pub paint_skips: u64,
    /// 走两阶段并行管线的 `Updated` 帧数。
    pub frames_parallel: u64,
    /// 走原始串行绘制的 `Updated` 帧数（含 worker panic 后的串行回退）。
    pub frames_serial: u64,
    /// 最近一次真正绘制的批次提示。
    pub batch_hint: BatchHint,
}

impl FrameCounters {
    /// 记录一帧「缓存命中」：不增加 [`Self::paint_runs`]。
    pub fn record_unchanged(&mut self) {
        self.frames_total = self.frames_total.saturating_add(1);
        self.frames_unchanged = self.frames_unchanged.saturating_add(1);
        self.paint_skips = self.paint_skips.saturating_add(1);
    }

    /// 记录一帧「真的绘制了」，并附上本帧批次提示（串行路径）。
    pub fn record_updated(&mut self, hint: BatchHint) {
        self.record_updated_with(hint, false);
    }

    /// 记录一帧「并行管线绘制了」。
    pub fn record_parallel_updated(&mut self, hint: BatchHint) {
        self.record_updated_with(hint, true);
    }

    /// 按路径记录一帧已更新；`parallel` 为真时计入 `frames_parallel`。
    pub fn record_updated_with(&mut self, hint: BatchHint, parallel: bool) {
        self.frames_total = self.frames_total.saturating_add(1);
        self.frames_updated = self.frames_updated.saturating_add(1);
        self.paint_runs = self.paint_runs.saturating_add(1);
        if parallel {
            self.frames_parallel = self.frames_parallel.saturating_add(1);
        } else {
            self.frames_serial = self.frames_serial.saturating_add(1);
        }
        self.batch_hint = hint;
    }

    /// 缓存命中帧数（调试桥口径）。
    pub fn cached_frames(&self) -> u64 {
        self.frames_unchanged
    }

    /// 并行帧占全部已更新帧的比例；没有更新帧时为 0。
    pub fn parallel_ratio(&self) -> f64 {
        if self.frames_updated == 0 {
            return 0.0;
        }
        self.frames_parallel as f64 / self.frames_updated as f64
    }
}

/// 确定性的**要不要 present** 判据。
///
/// # 核心只暴露决定，不执行它
///
/// 本函数是纯函数：不读墙上时钟、不碰交换链、不产生副作用。宿主把当前
/// 时刻、`dirty` / `visible`、上次 present 时刻与最小间隔喂进来，拿走一个
/// `bool` —— 真正调用 `Present` 的仍是宿主（见 AGENTS.md:161-164）。
///
/// `now` 与 `last_present_at` 由调用方注入，所以测试可以用固定的 [`Instant`]
/// 精确覆盖「间隔刚好到点」这类边界，不依赖真实时间流逝。
pub fn should_present(
    now: Instant,
    dirty: bool,
    visible: bool,
    last_present_at: Option<Instant>,
    interval: Duration,
) -> bool {
    if !dirty || !visible {
        return false;
    }
    match last_present_at {
        // 首帧没有「上次」可比：只要脏且可见就该推一帧出去。
        None => true,
        Some(last) => now
            .checked_duration_since(last)
            .is_some_and(|elapsed| elapsed >= interval),
    }
}

/// 宿主侧并行顶点展开器的接缝。
///
/// # 为什么 core 只定义 trait
///
/// 顶点展开住在 `zephyra-fx`，而 `zephyra-fx` 依赖 core；让 core 反向依赖 fx
/// 会形成环。因此这里只定义接缝，宿主实现它并在帧提交后调用
/// [`RenderFrame::expand_vertices_parallel`]。实现方应当把
/// `zephyra_fx::quad::expand_parallel` / `expand_translated_parallel` 接到
/// [`Self::expand_parallel`]，把 `zephyra_vector::quad::expand_translated`
/// 接到 [`Self::expand_serial`]；fx 侧已经处理了「运行时关闭 / 长度不足
/// `min_nodes` / 出现 `PushClip` `PopClip` 时串行回退」三种情形。
pub trait ParallelVertexExpander {
    /// 展开产物（宿主定义，例如 `zephyra_fx::quad::QuadBatch`）。
    type Batch: std::fmt::Debug + Send;

    /// 串行权威实现，供 oracle 逐字节对照。
    fn expand_serial(&self, list: &DisplayList, size: (u32, u32), translate: Point) -> Self::Batch;

    /// 并行实现（内部按需回退串行）。
    fn expand_parallel(
        &self,
        list: &DisplayList,
        size: (u32, u32),
        translate: Point,
        runtime: &ParallelRuntime,
    ) -> Self::Batch;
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
    /// 近期帧总耗时环（百分位用；容量固定，稳态零分配）。
    timing_ring: FrameTimingRing,
    /// 跨帧纯计数器（缓存命中 / 跳过绘制 / 批次提示）。
    counters: FrameCounters,
    /// R2：跨帧的样式输入指纹 + 本帧的增量判据暂存。
    style_cache: style_cache::StyleCache,
    /// R2：增量样式应用时临时摘下的干净子树（跨帧复用容量）。
    detached: Vec<style_cache::Detached>,
    /// R2：下一帧必须整树重新匹配样式（换 styler / 外部显式 invalidate）。
    style_full: bool,
    /// R3：增量绘制脏度缓存（跨帧复用）。
    paint_dirty_cache: incremental_paint::PaintDirtyCache,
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
    /// 字节等价硬门开关：一旦打开，release 构建里也会逐帧做全量串行对照。
    debug_paint_oracle: bool,
    /// WP3-CORE：并行运行时的构造选项（默认关闭）。即使没有创建线程池也保留
    /// 快照，供调试桥读出 worker 数。
    parallel_options: ParallelOptions,
    /// 启用时持有一个独占线程池；`None` 表示严格走原始串行路径。
    parallel_runtime: Option<ParallelRuntime>,
    /// 故障注入载荷（正式构建里不存在这个入口）。
    #[cfg(debug_assertions)]
    debug_parallel_fault: ParallelFault,
    /// 最近一次并行帧 prepare 结束时的图集修订号（commit 阶段记录）。
    parallel_atlas_revision: u64,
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
        // ⚠ 只标「必须重画」，**不**动样式缓存。宿主在字形图集修订号变化
        // （含字形的页面必然触发）、device recovery、theme 切换时都会调这里；
        // 那里树与样式规则都没变，强制整树重匹配就是实测 33 ms 的来源。
        // 真正「样式规则换了」只由 [`Self::set_styler`] 负责，见 style_full。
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
        // 悬停只改一个节点的分类名 ⇒ 它的样式输入指纹必然变化，增量样式会
        // 命中那条路径。这里只要求「本帧一定要画」，不能顺手 style_full，
        // 否则每次鼠标划过一个按钮都退化成整树规则匹配（实测 39 ms）。
        self.forced = true;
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
        // 换注入点意味着上一帧的匹配结果不再可信（可能是另一张样式表）。
        // 这是**唯一**需要整树重匹配的外部入口。
        self.style_full = true;
    }

    /// 装一个应用侧后处理钩子（每帧 diff + 样式之后、布局之前调用）。
    /// 动画接入走这条路：钩子读 `animation-progress` 写 paint 属性，不碰布局盒。
    pub fn set_post_diff(&mut self, hook: PostBuildHook) {
        self.post_diff = Some(hook);
        self.invalidate();
    }

    /// P2b：开启后，每个 `Updated` 帧都与全量重绘 oracle 比较 `DisplayList`。
    ///
    /// WP3-CORE 起这是**硬门**：并行路径产出的列表必须与一次全新的全量串行
    /// 重绘逐字节相同，否则本帧直接 panic —— release 构建同样生效（用
    /// `assert_eq!` 而非 `debug_assert_eq!`）。任何“看起来等价”的并行改写都会
    /// 在这里当场暴露。
    pub fn set_debug_paint_oracle(&mut self, enabled: bool) {
        self.debug_paint_oracle = enabled;
    }

    /// 配置两阶段并行管线。默认 `ParallelOptions::default()`（关闭）。
    ///
    /// 宿主 WP1-config 把配置段落转成 `ParallelOptions` 后在构造窗口时调用。
    /// 传 `enabled = false` 会掉线程池并恢复**逐字相同**的串行路径。
    pub fn set_parallel(&mut self, options: ParallelOptions) {
        self.parallel_runtime = if options.enabled {
            Some(ParallelRuntime::new(options))
        } else {
            None
        };
        self.parallel_options = options;
    }

    /// 当前并行选项快照（调试桥 / 宿主诊断用）。
    pub fn parallel_options(&self) -> ParallelOptions {
        self.parallel_options
    }

    /// 是否真的创建了线程池。
    pub fn parallel_enabled(&self) -> bool {
        self.parallel_runtime.is_some()
    }

    /// 交给 worker 的线程数（关闭时也返回“若启用会用的数量”）。
    pub fn parallel_workers(&self) -> usize {
        self.parallel_options.effective_workers()
    }

    /// 并行帧在已更新帧中的占比（调试桥口径）。
    pub fn parallel_ratio(&self) -> f64 {
        self.counters.parallel_ratio()
    }

    /// 最近一次并行帧 prepare 收敛后的图集修订号。
    pub fn atlas_revision(&self) -> u64 {
        self.parallel_atlas_revision
    }

    /// 并行运行时的诊断快照；未启用时为 `None`。
    pub fn parallel_report(&self) -> Option<crate::parallel::ParallelReport> {
        self.parallel_runtime.as_ref().map(|rt| rt.report())
    }

    /// 本帧持有的并行运行时；未启用时为 `None`。
    ///
    /// WP1-config 的宿主在顶点展开阶段可以把它交给
    /// `zephyra_fx::quad::expand_parallel`，与帧管线共用同一个线程池。
    pub fn parallel_runtime(&self) -> Option<&ParallelRuntime> {
        self.parallel_runtime.as_ref()
    }

    /// 提交之后、顶点阶段的可选并行展开接缝（`set_debug_paint_oracle` 覆盖它）。
    ///
    /// 未启用并行时返回 `None`，宿主应走自己的串行展开入口。启用时在 debug
    /// oracle 打开的前提下会把并行产物与串行权威实现做逐字段（派生 `Debug`）
    /// 对照，不一致直接 panic —— 与 DisplayList oracle 同一条硬门纪律。
    pub fn expand_vertices_parallel<E: ParallelVertexExpander>(
        &self,
        expander: &E,
        size: (u32, u32),
        translate: Point,
    ) -> Option<E::Batch> {
        let runtime = self.parallel_runtime.as_ref()?;
        let parallel = expander.expand_parallel(&self.list, size, translate, runtime);
        if self.debug_paint_oracle {
            let serial = expander.expand_serial(&self.list, size, translate);
            assert_eq!(
                format!("{parallel:?}"),
                format!("{serial:?}"),
                "WP3-CORE vertex oracle: parallel quad batch diverged from serial expansion"
            );
        }
        Some(parallel)
    }

    /// 推进并行请求纪元（高级宿主用；本帧管线内部也会用）。
    ///
    /// 返回当前纪元。之后可用 [`Self::parallel_request_is_stale`] 判定迟到结果。
    pub fn begin_parallel_request(&self) -> u64 {
        match &self.parallel_runtime {
            Some(rt) => rt.begin_request(),
            None => 0,
        }
    }

    /// 观察到的并行请求是否已经迟到。
    pub fn parallel_request_is_stale(&self, epoch: u64) -> bool {
        match &self.parallel_runtime {
            Some(rt) => rt.is_stale(epoch),
            None => epoch != 0,
        }
    }

    /// 注入一次 worker 故障，仅用于验证 panic 回退与 oracle 硬门。
    #[cfg(debug_assertions)]
    pub fn set_debug_parallel_fault(&mut self, fault: ParallelFault) {
        self.debug_parallel_fault = fault;
    }

    /// 当前故障注入载荷（正式构建恒为 `None`）。
    fn parallel_fault(&self) -> ParallelFault {
        #[cfg(debug_assertions)]
        {
            self.debug_parallel_fault
        }
        #[cfg(not(debug_assertions))]
        {
            ParallelFault::None
        }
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
        // R2：只重匹配输入变了的子树。首帧 / resize / 外部 invalidate 一律整树。
        let style_full = std::mem::take(&mut self.style_full) || first || self.viewport != viewport;
        if let (Some(styler), Some(node)) = (self.styler.as_mut(), self.node.as_mut()) {
            self.style_cache.analyze(node, style_full);
            style_cache::apply_incremental(
                node,
                styler.as_mut(),
                &self.style_cache,
                &mut self.detached,
            );
            self.style_cache.commit();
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
        // R3a：先判定「这次要不要重排」。若答案是「要」，damage 必然是 Full，
        // `scan` 产出的脏矩形一个都用不上 —— 而实测翻页帧 scan 本身要 ~70 ms
        // （逐脏节点算 damage_bounds）。这种帧直接跳过整树扫描。
        let (need_layout, some_dirty) = match self.node.as_ref() {
            // 首帧 / 视口变了 ⇒ 一定重排，也就不必再遍历。
            Some(_) if first || resized => (true, true),
            Some(node) => {
                let layout_dirty = tree_needs_layout(node);
                let need_layout = layout_dirty || stats.needs_layout();
                if need_layout {
                    (true, true)
                } else {
                    // 不重排的帧才需要脏矩形（纯 hover / 改色 ⇒ 帧内 scissor）。
                    let some_dirty = scan(
                        node,
                        ctx,
                        crate::visual::VisualState::ROOT,
                        &mut self.dirty_rects,
                        &mut force_full,
                    );
                    (false, some_dirty)
                }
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

        // R3：绘制脏度分析必须早于「整帧跳过」判据。它除了普通脏标记，还认
        // `animation_in_flight()` —— 宿主绕过 diff 直接写 progress 的那种帧，
        // `some_dirty` / `has_active_animation` 都看不见，只能靠这里的结论拦住。
        if let Some(node) = self.node.as_ref() {
            self.paint_dirty_cache.analyze(node);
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

        if !forced
            && !self.paint_dirty_cache.needs_repaint(0)
            && !some_dirty
            && !self.node.as_ref().is_some_and(has_active_animation)
        {
            // 稳态：树没变、列表还是上次那份。宿主可整帧跳过，连 present 都省。
            //
            // ⚠ 分段耗时**照样记**：稳态帧同样跑了 diff / 样式 / 脏区扫描三段，
            // 而那三段正是稳态下的全部成本。不记的话，调试桥读到的永远是
            // 「上一次真的重画了」的那一帧 —— 排查「静止时为什么还吃 CPU」时
            // 看到的会是重画帧的数字，答非所问。
            timings.total_us = frame_started.elapsed().as_micros() as u32;
            self.timings = timings;
            self.timing_ring.push(timings.total_us);
            self.counters.record_unchanged();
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
        let mut parallel_used = false;
        // 先取纯 Copy 的故障载荷，避免在借用 `self.node` 时再借 `self`。
        let parallel_fault = self.parallel_fault();
        if let Some(node) = self.node.as_mut() {
            // R3：分析已在整帧跳过判据前完成；这里只消费结果。
            #[cfg(debug_assertions)]
            {
                let ratio = self.paint_dirty_cache.dirty_ratio();
                let nodes = self.paint_dirty_cache.subtree_len(0);
                if ratio < 0.1 && nodes > 10 {
                    // 脏节点很少但节点总数较多：适合增量绘制
                    eprintln!("[zephyra-core] paint dirty ratio: {:.1}% ({}/{} nodes) - candidate for incremental paint",
                        ratio * 100.0, self.paint_dirty_cache.dirty_node_count(), nodes);
                }
            }

            // WP3-CORE 两阶段管线。owner 只有这里：prepare 用 `&Node`（主线程），
            // 并行阶段只读 `FramePlan`，commit 在主线程按序拼接。
            if let Some(runtime) = self.parallel_runtime.as_ref() {
                let plan = parallel_pipeline::build_plan(
                    node,
                    ctx,
                    tooltip_target.as_ref(),
                    viewport,
                    runtime.min_nodes(),
                    runtime.workers(),
                    parallel_fault,
                );
                // commit 阶段记录 prepare 收敛后的图集修订号；worker 不写图集。
                self.parallel_atlas_revision = plan.atlas_revision();
                let use_serial = plan.use_serial();
                let epoch = runtime.begin_request();
                if use_serial {
                    // 计划内串行（低于 min_nodes）：直接走唯一一次全量绘制。
                    // 旧路径先展开+提交片段，再因 `fell_back = use_serial` 把
                    // 刚提交的结果清掉重画一遍 —— paint.rs 开头会 clear，
                    // 像素不重复但整棵树白画两次。这里跳过片段阶段，输出仍
                    // 是与碎片提交逐字节相同的那一份 DisplayList。
                    crate::paint::render_with_overlay(node, ctx, &mut self.list, &overlay);
                } else {
                    // 交给 rayon 严格有序映射，panic 由运行时回退串行。
                    let fallbacks_before = runtime.report().serial_fallbacks;
                    let fragments = runtime.par_map_ordered(plan.task_count(), |index| {
                        parallel_pipeline::expand_one(&plan, index)
                    });
                    let fell_back = runtime.report().serial_fallbacks > fallbacks_before;
                    let published = runtime.publish(epoch, fragments, |fragments| {
                        parallel_pipeline::commit(&mut self.list, fragments);
                    });
                    if published && !fell_back {
                        parallel_used = true;
                    } else {
                        // 迟到结果 / worker panic 回退：串行全量重算，保证这一帧
                        // 一定被画出来，且列表与串行路径逐字节相同。
                        crate::paint::render_with_overlay(node, ctx, &mut self.list, &overlay);
                    }
                }
            } else {
                // 默认（ParallelOptions::enabled == false）：原始串行路径，一字未改。
                crate::paint::render_with_overlay(node, ctx, &mut self.list, &overlay);
            }

            if self.debug_paint_oracle {
                // 硬门：并行结果必须与全新的一次全量串行重绘逐字节相同。
                let mut oracle = DisplayList::default();
                crate::paint::render_with_overlay(node, ctx, &mut oracle, &overlay);
                assert_eq!(
                    self.list, oracle,
                    "WP3-CORE paint oracle: parallel DisplayList diverged from full serial repaint"
                );
            }
            clear_dirty(node);
        }
        timings.paint_us = t0.elapsed().as_micros() as u32;
        timings.total_us = frame_started.elapsed().as_micros() as u32;
        self.timings = timings;
        // 批次提示从刚生成的列表推导（不分配），随后才把列表借给返回值。
        let hint = batch_hint(&self.list);
        self.timing_ring.push(timings.total_us);
        self.counters.record_updated_with(hint, parallel_used);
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

    /// 近期帧总耗时环（p50 / p95 的数据源）。
    pub fn timing_ring(&self) -> &FrameTimingRing {
        &self.timing_ring
    }

    /// 跨帧纯计数器（缓存命中 / 跳过绘制 / 批次提示）。
    pub fn counters(&self) -> &FrameCounters {
        &self.counters
    }

    /// 最近一帧真正绘制时的批次提示。
    pub fn batch_hint(&self) -> BatchHint {
        self.counters.batch_hint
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

/// 树上是否还有正在推进的动画。progress ∈ (0,1) 且 play-state 为真 ⇒ 这一帧
/// 即便没有任何脏标记也不能整帧跳过，否则宿主不 present，转圈会冻在某一帧。
/// 没有动画的树恒返回 false，稳态跳过行为与改动前逐字节一致。
fn has_active_animation(node: &Node) -> bool {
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
    (playing && progress > 0.0 && progress < 1.0)
        || node.children().iter().any(has_active_animation)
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

// ==================================================================
// WP3 — 帧计数器、百分位与 present 策略（纯 CPU，无 GPU）
//
// 说明：AGENTS.md 的通用约定把测试体放在 `tests/unit/`；本工作包的所有权
// 边界明确限定为仅本文件，故测试内联于此，且不修改 lib.rs 的挂载表。
// ==================================================================
#[cfg(test)]
mod wp3_tests {
    use super::*;
    use crate::context::Context;
    use crate::core::Color;
    use crate::element::Element;
    use crate::id::NodeTag;
    use crate::property::PropertyValue;
    use crate::props;
    use crate::theme::Theme;

    /// 固定 120×60 的纯色块（给稳态帧一个确定的非空 DisplayList）。
    fn solid_chip(color: Color) -> Element {
        Element::new(NodeTag::Box)
            .with(&props::WIDTH, PropertyValue::float(120.0))
            .with(&props::HEIGHT, PropertyValue::float(60.0))
            .with(&props::BACKGROUND, PropertyValue::color(color))
    }

    #[test]
    fn percentiles_ignore_zero_and_are_monotonic() {
        let mut ring = FrameTimingRing::new();
        assert_eq!(ring.p50_us(), 0);
        assert_eq!(ring.p95_us(), 0);

        // 20 帧环：19 个 100 µs + 1 个 10 000 µs 离群值。
        for _ in 0..19 {
            ring.push(100);
        }
        ring.push(10_000);
        assert_eq!(ring.len(), TIMING_RING_CAPACITY);
        assert_eq!(StageTimings::p50_us(&ring), 100);
        assert_eq!(StageTimings::p95_us(&ring), 10_000);
        assert!(ring.p50_us() <= ring.p95_us());

        // 0 样本被忽略：只剩一个 50 µs 样本时两档都应是 50。
        let mut with_zeros = FrameTimingRing::new();
        with_zeros.push(0);
        with_zeros.push(50);
        with_zeros.push(0);
        assert_eq!(with_zeros.p50_us(), 50);
        assert_eq!(with_zeros.p95_us(), 50);

        // 全零环：没有有效样本，两档都是 0，仍满足单调。
        let mut zeros = FrameTimingRing::new();
        for _ in 0..TIMING_RING_CAPACITY {
            zeros.push(0);
        }
        assert_eq!(zeros.p50_us(), 0);
        assert_eq!(zeros.p95_us(), 0);
        assert!(zeros.p50_us() <= zeros.p95_us());
    }

    #[test]
    fn unchanged_frame_does_not_increment_paint_count() {
        let theme = Theme::dark();
        let ctx = Context::new(&theme);
        let mut cache = RenderFrame::new();
        let el = solid_chip(Color::rgb(0.9, 0.2, 0.2));

        let first = cache.frame(&el, ctx, (400.0, 300.0));
        assert!(matches!(first, FrameOutcome::Updated { .. }));
        assert_eq!(cache.counters().paint_runs, 1);
        assert_eq!(cache.counters().frames_updated, 1);
        assert_eq!(cache.counters().paint_skips, 0);

        let second = cache.frame(&el, ctx, (400.0, 300.0));
        assert!(matches!(second, FrameOutcome::Unchanged));
        assert_eq!(cache.counters().paint_runs, 1, "Unchanged 不该再跑 paint");
        assert_eq!(cache.counters().paint_skips, 1);
        assert_eq!(cache.counters().cached_frames(), 1);
        assert_eq!(cache.counters().frames_total, 2);
    }

    #[test]
    fn counters_saturate_not_wrap() {
        let mut c = FrameCounters {
            frames_total: u64::MAX,
            frames_unchanged: u64::MAX,
            frames_updated: u64::MAX,
            paint_runs: u64::MAX,
            paint_skips: u64::MAX,
            frames_parallel: u64::MAX,
            frames_serial: u64::MAX,
            batch_hint: BatchHint::default(),
        };

        c.record_unchanged();
        assert_eq!(c.frames_total, u64::MAX);
        assert_eq!(c.frames_unchanged, u64::MAX);
        assert_eq!(c.paint_skips, u64::MAX);
        assert_eq!(c.paint_runs, u64::MAX);

        c.record_updated(BatchHint {
            command_count: 3,
            layer_count: 2,
        });
        assert_eq!(c.frames_total, u64::MAX);
        assert_eq!(c.frames_updated, u64::MAX);
        assert_eq!(c.paint_runs, u64::MAX);
        assert_eq!(c.batch_hint.command_count, 3);
        assert_eq!(c.batch_hint.layer_count, 2);
    }

    #[test]
    fn should_present_respects_interval_and_visibility() {
        let base = Instant::now();
        let interval = Duration::from_millis(16);
        let later = base + interval;
        let half = base + Duration::from_millis(8);

        // 干净帧：即便可见也不 present。
        assert!(!should_present(later, false, true, Some(base), interval));
        // 被遮挡：脏也不 present。
        assert!(!should_present(later, true, false, Some(base), interval));
        // 首帧没有「上次」：脏且可见即推。
        assert!(should_present(base, true, true, None, interval));
        // 间隔未到。
        assert!(!should_present(half, true, true, Some(base), interval));
        // 间隔刚好到点。
        assert!(should_present(later, true, true, Some(base), interval));
        // 注入的 now 早于 last：不能 panic，也不能 present。
        assert!(!should_present(base, true, true, Some(later), interval));
        // 纯函数：同输入重复求值结果一致。
        assert_eq!(
            should_present(later, true, true, Some(base), interval),
            should_present(later, true, true, Some(base), interval)
        );
    }

    #[test]
    fn stage_timings_sum_stays_consistent_with_ring() {
        let t = StageTimings {
            diff_us: 1,
            style_us: 2,
            scan_us: 3,
            layout_us: 4,
            paint_us: 5,
            total_us: 999,
        };
        assert_eq!(t.sum_us(), 15);

        let mut ring = FrameTimingRing::new();
        ring.push(t.total_us);
        ring.push(0); // 0 样本不参与百分位
        assert_eq!(t.sum_us(), 15, "ring 不能改写分段之和");
        assert_eq!(ring.p50_us(), 999);
        assert_eq!(StageTimings::p50_us(&ring), 999);
        assert_eq!(StageTimings::p95_us(&ring), 999);
    }

    #[test]
    fn zero_allocation_steady_state_counter_vec_does_not_grow() {
        let theme = Theme::dark();
        let ctx = Context::new(&theme);
        let mut cache = RenderFrame::new();
        let el = solid_chip(Color::rgb(0.2, 0.7, 0.4));

        // 跑满两圈环：写满后只覆盖最旧样本，backing Vec 不应再增长。
        for _ in 0..(TIMING_RING_CAPACITY * 2 + 5) {
            let _outcome = cache.frame(&el, ctx, (400.0, 300.0));
        }
        assert_eq!(cache.timing_ring().backing_capacity(), TIMING_RING_CAPACITY);
        assert_eq!(cache.timing_ring().len(), TIMING_RING_CAPACITY);
        let warm = cache.timing_ring().backing_capacity();
        let list_capacity = cache.list().capacity_hint();

        for _ in 0..50 {
            let _outcome = cache.frame(&el, ctx, (400.0, 300.0));
        }
        assert_eq!(cache.timing_ring().backing_capacity(), warm);
        assert_eq!(cache.list().capacity_hint(), list_capacity);
        assert!(cache.counters().paint_skips >= 50);
    }

    #[test]
    fn batch_hint_derives_command_and_layer_counts_without_allocation() {
        let theme = Theme::dark();
        let ctx = Context::new(&theme);
        let mut cache = RenderFrame::new();
        let el = solid_chip(Color::rgb(0.3, 0.4, 0.5));

        let _outcome = cache.frame(&el, ctx, (400.0, 300.0));
        let hint = cache.batch_hint();
        assert_eq!(hint.command_count, cache.list().len() as u32);
        assert!(hint.command_count > 0);
        assert!(hint.layer_count >= 1 && hint.layer_count <= 4);

        // 直接对空列表求值也必须给出零提示（纯函数）。
        let empty = DisplayList::new();
        assert_eq!(batch_hint(&empty), BatchHint::default());
    }
}

// ==================================================================
// R2/R3 — 增量与全量等价性测试。
//
// 参照物永远是「新建的 RenderFrame + 同一元素树」：首帧必然整树应用样式、
// 整树 scan/layout/paint，因此它是真正的全量重算 oracle。
// ==================================================================
#[cfg(test)]
mod incremental_tests {
    use super::*;
    use crate::core::Color;
    use crate::element::Element;
    use crate::id::{ElementKey, NodeTag};
    use crate::property::{PropertyKey, PropertyValue};
    use crate::props;
    use crate::styler::Styler;
    use crate::theme::{Theme, ThemeVariant};

    /// 简化的规则集：按分类名写 `Styled` 层，写法与真实 `apply` 一致
    /// （先 retain 再写入，所以旧分类的样式会被拆掉）。
    #[derive(Default)]
    struct TreeStyler {
        visits: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
    }

    impl Styler for TreeStyler {
        fn apply(&mut self, root: &mut Node) {
            fn walk(node: &mut Node, visits: &mut Vec<String>) {
                if let Some(k) = node.key() {
                    visits.push(k.to_string());
                }
                let names = node.style_names();
                let mut decls: Vec<(&'static PropertyKey, PropertyValue)> = Vec::new();
                if names.contains(&"hot") || names.contains(&"hovered") {
                    decls.push((
                        &props::BACKGROUND,
                        PropertyValue::color(Color::rgb(0.9, 0.1, 0.1)),
                    ));
                } else if names.contains(&"cold") {
                    decls.push((
                        &props::BACKGROUND,
                        PropertyValue::color(Color::rgb(0.1, 0.1, 0.9)),
                    ));
                } else if names.contains(&"themed") {
                    decls.push((
                        &props::BACKGROUND,
                        PropertyValue::Resource(crate::theme::roles::SURFACE.into()),
                    ));
                }
                if names.contains(&"wide") {
                    decls.push((&props::WIDTH, PropertyValue::float(120.0)));
                    decls.push((
                        &props::BACKGROUND,
                        PropertyValue::color(Color::rgb(0.1, 0.8, 0.2)),
                    ));
                }
                node.retain_styled_props(|k| decls.iter().any(|(d, _)| std::ptr::eq(*d, k)));
                for (k, v) in decls {
                    node.set_styled_prop(k, v);
                }
                for child in node.children_mut() {
                    walk(child, visits);
                }
            }
            let mut visits = self.visits.borrow_mut();
            visits.clear();
            walk(root, &mut visits);
        }
    }

    fn chip(class: &'static str) -> Element {
        Element::new(NodeTag::Control)
            .with_key("target")
            .with(&props::HEIGHT, PropertyValue::float(30.0))
            .style(class)
    }

    /// 两页结构相同、分类不同（等价于翻页时整块内容区被替换）。
    fn tree(target_class: &'static str, right_width: f32) -> Element {
        Element::new(NodeTag::Box)
            .with_key("root")
            .with(&props::WIDTH, PropertyValue::float(400.0))
            .with(&props::HEIGHT, PropertyValue::float(300.0))
            .with(
                &props::BACKGROUND,
                PropertyValue::color(Color::rgb(0.2, 0.2, 0.2)),
            )
            .with_children([
                Element::new(NodeTag::Box)
                    .with_key("left")
                    .with_children([chip(target_class)]),
                Element::new(NodeTag::Box)
                    .with_key("right")
                    .with_children([Element::new(NodeTag::Control)
                        .with_key("other")
                        .with(&props::WIDTH, PropertyValue::float(right_width))
                        .with(&props::HEIGHT, PropertyValue::float(30.0))]),
            ])
    }

    fn rendered(el: &Element, theme: &Theme, hovered: Option<ElementKey>) -> DisplayList {
        let ctx = Context::new(theme);
        let mut cache = RenderFrame::new();
        cache.set_styler(Box::new(TreeStyler::default()));
        if let Some(key) = hovered {
            cache.set_hovered(Some(key));
        }
        match cache.frame(el, ctx, (400.0, 300.0)) {
            FrameOutcome::Updated { list, .. } => list.clone(),
            FrameOutcome::Unchanged => DisplayList::new(),
        }
    }

    #[test]
    fn hover_matches_full_recompute_and_skips_unrelated_subtrees() {
        let dark = Theme::dark();
        let el = tree("rest", 40.0);
        let visits = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let ctx = Context::new(&dark);
        let mut cache = RenderFrame::new();
        cache.set_styler(Box::new(TreeStyler {
            visits: visits.clone(),
        }));
        let _ = cache.frame(&el, ctx, (400.0, 300.0));

        cache.set_hovered(Some(ElementKey::Name("target")));
        let got = match cache.frame(&el, ctx, (400.0, 300.0)) {
            FrameOutcome::Updated { list, .. } => list.clone(),
            FrameOutcome::Unchanged => DisplayList::new(),
        };
        let oracle = rendered(&el, &dark, Some(ElementKey::Name("target")));
        assert_eq!(got, oracle, "悬停增量结果必须与全量重算逐字节相同");
        let seen = visits.borrow();
        assert!(seen.iter().any(|s| s == "target"), "悬停节点必须重匹配");
        assert!(
            !seen.iter().any(|s| s == "other"),
            "未变化的兄弟子树不该被 styler 访问: {seen:?}"
        );
    }

    #[test]
    fn theme_switch_matches_full_recompute() {
        let dark = Theme::dark();
        let light = Theme::light();
        let el = tree("themed", 40.0);
        let ctx = Context::new(&dark);
        let mut cache = RenderFrame::new();
        cache.set_styler(Box::new(TreeStyler::default()));
        let dark_list = match cache.frame(&el, ctx, (400.0, 300.0)) {
            FrameOutcome::Updated { list, .. } => list.clone(),
            FrameOutcome::Unchanged => DisplayList::new(),
        };

        // 换 Context 的主题（宿主 set_theme 会同时 invalidate，这里照做）。
        // Styled 层仍存资源键，增量应用不能把它提前折成旧主题的字面色。
        let ctx2 = Context::new(&light);
        cache.invalidate();
        let got = match cache.frame(&el, ctx2, (400.0, 300.0)) {
            FrameOutcome::Updated { list, .. } => list.clone(),
            FrameOutcome::Unchanged => DisplayList::new(),
        };
        let oracle = rendered(&el, &light, None);
        assert_eq!(got, oracle, "切主题后的增量结果必须等于全量重算");
        assert_ne!(dark_list, got, "主题真的换了色，否则测试没有意义");
    }

    #[test]
    fn page_flip_matches_full_recompute() {
        let theme = Theme::dark();
        let mut cache = RenderFrame::new();
        cache.set_styler(Box::new(TreeStyler::default()));
        let a = tree("cold", 40.0);
        let b = tree("hot", 60.0);
        let ctx = Context::new(&theme);
        let _ = cache.frame(&a, ctx, (400.0, 300.0));
        let got = match cache.frame(&b, ctx, (400.0, 300.0)) {
            FrameOutcome::Updated { list, .. } => list.clone(),
            FrameOutcome::Unchanged => DisplayList::new(),
        };
        assert_eq!(got, rendered(&b, &theme, None));
    }

    #[test]
    fn dirty_children_match_full_recompute() {
        let theme = Theme::dark();
        let ctx = Context::new(&theme);
        let mut cache = RenderFrame::new();
        cache.set_styler(Box::new(TreeStyler::default()));
        let before = tree("rest", 40.0);
        let _ = cache.frame(&before, ctx, (400.0, 300.0));

        // 同时改分类（Paint 脏）与宽度（Layout 脏），覆盖两条标脏路径。
        let after = tree("wide", 90.0);
        let got = match cache.frame(&after, ctx, (400.0, 300.0)) {
            FrameOutcome::Updated { list, .. } => list.clone(),
            FrameOutcome::Unchanged => DisplayList::new(),
        };
        assert_eq!(got, rendered(&after, &theme, None));
        assert_ne!(got, rendered(&before, &theme, None));
    }

    #[test]
    fn set_styler_forces_full_style_then_incremental_resumes() {
        let theme = Theme::dark();
        let ctx = Context::new(&theme);
        let el = tree("cold", 40.0);
        let visits = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut cache = RenderFrame::new();
        cache.set_styler(Box::new(TreeStyler {
            visits: visits.clone(),
        }));
        let _ = cache.frame(&el, ctx, (400.0, 300.0));
        assert_eq!(visits.borrow().len(), 5);

        // 换 styler（新的样式规则集）⇒ 整树重新匹配。
        cache.set_styler(Box::new(TreeStyler {
            visits: visits.clone(),
        }));
        let got = match cache.frame(&el, ctx, (400.0, 300.0)) {
            FrameOutcome::Updated { list, .. } => list.clone(),
            FrameOutcome::Unchanged => DisplayList::new(),
        };
        assert_eq!(got, rendered(&el, &theme, None));
        assert_eq!(visits.borrow().len(), 5, "set_styler 必须覆盖整树");

        // 下一帧恢复增量：没有任何脏节点 ⇒ styler 根本不该被调用。
        let _ = cache.frame(&el, ctx, (400.0, 300.0));
        // 根节点是 Styler 的入口，必然被访问一次；其余子树全部摘下。
        assert_eq!(
            visits.borrow().as_slice(),
            &["root".to_string()],
            "干净帧不该再匹配业务节点"
        );
        // `invalidate()`（图集修订变化 / device recovery）只要求重画，不该
        // 退化成整树样式匹配 —— 页面翻页时每帧都会走这条路。
        cache.invalidate();
        let _ = cache.frame(&el, ctx, (400.0, 300.0));
        assert_eq!(
            visits.borrow().as_slice(),
            &["root".to_string()],
            "invalidate 不该把整树样式拉回来"
        );
        assert_eq!(theme.variant, ThemeVariant::Dark);
    }
}

// ==================================================================
// C/D — 分析接线 + 计划内串行的单次绘制。
// ==================================================================
#[cfg(test)]
mod paint_decision_tests {
    use super::*;
    use crate::core::Color;
    use crate::id::NodeTag;
    use crate::property::PropertyValue;
    use crate::props;
    use crate::theme::Theme;

    fn tree() -> Element {
        Element::new(NodeTag::Box)
            .with_key("root")
            .with(&props::WIDTH, PropertyValue::float(80.0))
            .with(
                &props::BACKGROUND,
                PropertyValue::color(Color::rgb(0.2, 0.4, 0.6)),
            )
            .with_children([Element::new(NodeTag::Text)
                .with_key("label")
                .with(&props::TEXT, PropertyValue::static_str("single paint"))
                .with(&props::HEIGHT, PropertyValue::float(20.0))])
    }

    fn painted(frame: &mut RenderFrame, ctx: Context<'_>) -> DisplayList {
        match frame.frame(&tree(), ctx, (200.0, 100.0)) {
            FrameOutcome::Updated { list, .. } => list.clone(),
            FrameOutcome::Unchanged => panic!("首帧必须真的绘制"),
        }
    }

    #[test]
    fn planned_serial_single_paint_is_byte_identical() {
        let theme = Theme::dark();
        let ctx = Context::new(&theme);
        let expected = painted(&mut RenderFrame::new(), ctx);

        let mut planned = RenderFrame::new();
        planned.set_parallel(ParallelOptions {
            enabled: true,
            workers: Some(2),
            min_nodes: 10_000, // 必然 use_serial
        });
        planned.set_debug_paint_oracle(true);
        let actual = painted(&mut planned, ctx);

        assert_eq!(actual, expected, "计划内串行必须逐字节等于纯串行参照");
        assert_eq!(planned.counters().frames_serial, 1);
        assert_eq!(planned.counters().frames_parallel, 0);
        assert_eq!(
            planned
                .parallel_runtime()
                .unwrap()
                .report()
                .serial_fallbacks,
            0,
            "计划内串行不是 worker 回退"
        );
    }
}
