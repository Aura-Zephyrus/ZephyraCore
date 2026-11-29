//! 动画的时钟与缓动 —— 时长/曲线全部来自官方规范。
//!
//! # 出处
//!
//! `https://learn.microsoft.com/zh-cn/windows/apps/design/motion/` 的「动画属性」表。
//! 每个常量都在 `docs/developer/animation.md` §1 有逐字抄录，改之前先回查原文。
//!
//! # 为什么本模块只有纯函数
//!
//! 动画 = **缓动后的进度**，而进度要映射到外观值。本仓的规矩是源码零外观，
//! 所以进度在这里算完就停，量化成档位（`step`）交给 zstyle 给值。
//! 见 `docs/developer/animation.md` §3。
//!
//! 纯函数还带来一件实质好处：不依赖 GPU、不依赖窗口，
//! 于是「缓动算得对不对」可以在 CI 里逐点断言，而不是只能靠肉眼。
//!
//! # 求值内核在 `zephyra-bezier`
//!
//! 本模块只管「官方档位 → 进度」，而三次方贝塞尔的牛顿迭代住在
//! [`Bezier`]。拆开的理由：那条求值是**与官方表格无关**的通用数学，
//! 而 extra 正是放这类东西的地方。
//!
//! # 为什么这一层住在 `zephyra-style` 而不是 `zephyra-core`
//!
//! core 的外部依赖是硬门禁（`cargo tree -p zephyra-core --depth 1` 恰好出现三行：
//! `zephyra-core` / `zephyra-vector` / `rayon`；`forbid(unsafe_code)` 不变——rayon 是安全依赖，
//! 我们的源码仍零 unsafe），所以 core **不能**依赖 `zephyra-bezier`。而 `anim`
//! 必须依赖它 —— 于是这条边落在 core 之上的纯 CPU 声明层。
//!
//! 顺带一提：从职责上它也属于这一层 —— `anim` 的产物是「档位」，而档位
//! 最终变成 `.enter-1` … `.enter-8` 那些**分类名**，正是声明层的东西。

use zephyra_bezier::Bezier;

/// 官方「最低限度」档的时长：淡入 + 淡出，**83 ms**。
///
/// 官方原文：「最低限度 | 淡入 + 淡出 | 线性 | 83 毫秒 | 不透明度」。
/// 注意 83 **只配不透明度** —— 它不是一个"通用短动画"时长。
pub const FADE_MS: f32 = 83.0;

/// 官方 167 ms 一档（快入 / 快出 / 软出共用）。
pub const MS_167: f32 = 167.0;

/// 官方 250 ms 一档。
pub const MS_250: f32 = 250.0;

/// 官方 333 ms 一档（最长档）。
pub const MS_333: f32 = 333.0;

/// 官方「弹性入」的三段时长之和：167 + 167 + 333。
pub const BOUNCE_MS: f32 = MS_167 + MS_167 + MS_333;

/// 本仓的**入场**时长（页面切换的默认节奏）。
///
/// 取官方动效表「直接入口 / 现有元素」的**最长档** 333 ms。
///
/// # 为什么选 333 而不是 83
///
/// 官方表里 83 ms 是「淡入 + 淡出」那一档，而且**只配不透明度**。本仓的入场
/// 同时动不透明度与位置（官方页面刷新 = 「向上滑动 + 淡入」），位置那一类动作
/// 在表里对应的是 167 / 250 / **333** 三档，取最长档是因为内容区的位移距离小、
/// 时长短会让"闪一下就没了"，而时长长不会让人觉得卡（位移只有 8 px，见
/// `docs/dev-log/task-anim-wire.md`）。
///
/// ⚠️ 这 333 ms 与 [`MS_333`] 是同一个数字但**不同的用途**：`MS_333` 是表里的
/// 原始档位，而 `ENTER_MS` 是"本仓选了哪一档"的决定。分开命名是为了让
/// "这是官方数字"与"这是我们的选择"在代码里看得见。
pub const ENTER_MS: f32 = MS_333;

/// 入场起点的不透明度。
///
/// 官方「页面刷新」=「向上滑动动画和对传入内容的**淡入**动画的组合」
/// （`motion/page-transitions`）。淡入的起点就是全透明。
pub const ENTER_START_ALPHA: f32 = 0.0;

/// 入场起点的**位移**（DIP，向上为正 ⇒ 起点在下方）。
///
/// # ⚠️ 这个数字**不是**官方的
///
/// 官方材料给了两样东西：动效表给**时长与缓动**，`page-transitions` 给
/// **方向**（向上滑动 + 淡入）。**像素距离两处都没有**。
///
/// 所以取值是本仓的决定，理由是：位移越大越容易在不重排（`TRANSLATE_*` 是
/// 纯绘制属性）之外的地方露出破绽，而 8 DIP 在 1159 宽的内容区上是看不出来的
/// 量级 —— 动画要的是"有响应"，不是"看得见的位移"。
/// `docs/dev-log/task-anim-wire.md` 记了同一笔账。
pub const ENTER_START_RISE: f32 = 8.0;

/// 档位数。8 档 × 83ms 时每档约 10.4ms，仍在官方"至少 60 fps"内。
///
/// 档位是取舍：越多越平滑，但每档都是一个分类名，而分类名必须在 zstyle 里
/// 有对应规则（`every_class_name_the_source_emits_exists_in_the_stylesheet` 会查）。
pub const STEPS: u32 = 8;

/// 缓动曲线。
///
/// # ⚠️ 命名按**官方用途**，形状与名字相反（这是官方措辞，不是笔误）
///
/// 官方表格里「直接入口」与「直接退出」**共用** `cubic-bezier(0,0,0,1)`，
/// 「平缓退出」是 `cubic-bezier(1,0,1,1)`。实测两条的形状是：
///
/// | 官方用途 | 曲线 | t=0.5 处 | 实际形状 |
/// |---|---|---|---|
/// | 直接入口 / 直接退出 | (0,0,0,1) | **0.89** | 先快后慢 |
/// | 平缓退出（软出） | (1,0,1,1) | **0.11** | 先慢后快 |
///
/// 也就是说官方把先快后慢那条叫做"快入"。这里**照抄官方用途名**而不改文档 ——
/// 但每个常量的注释都写明实际形状，免得后来者按名字反推曲线。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Easing {
    /// 官方「最低限度」：不透明度用，**线性**。
    #[default]
    Linear,
    /// 官方「直接入口 / 直接退出」：`cubic-bezier(0, 0, 0, 1)`。
    ///
    /// 实际形状是**先快后慢**（t=0.5 处 0.89）。
    Direct,
    /// 官方「点到点」（现有元素）：`cubic-bezier(0.55, 0.55, 0, 1)`。
    ///
    /// 两头都快、中间匀（t=0.5 处约 0.5）。
    PointToPoint,
    /// 官方「平缓退出」：`cubic-bezier(1, 0, 1, 1)`。
    ///
    /// 实际形状是**先慢后快**（t=0.5 处 0.11）。
    SoftExit,
    /// iOS 风格的连续流畅曲线：`cubic-bezier(0.22, 1.0, 0.36, 1.0)`。
    ///
    /// # 它不是微软 motion 表里的一条
    ///
    /// 应用层为菜单开合选的曲线，模仿 iOS 的平滑减速感：起步即有动量、
    /// 全程连续、尾段细腻收束，无回弹。它不替代上面四条官方曲线，
    /// 也不用于页面切换 —— 需要官方动效语义的地方仍按 `docs/developer/animation.md`
    /// §1 取 `Direct` / `PointToPoint` / `SoftExit`。
    ///
    /// 实测形状：t=0.5 处约 0.94，前段平滑加速进入、后段长而连续地收敛到 1。
    AppleMenu,
}

impl Easing {
    /// 本曲线的控制点（`Linear` 为 `None`）。
    ///
    /// # 形状的**唯一**真源在 `zephyra-bezier`
    ///
    /// 以前控制点写在 [`Easing::at`] 的 `match` 里，于是"这条曲线长什么样"
    /// 只有一个地方能回答，而**外部无法查询**—— 想在界面上画出曲线预览、
    /// 或做逐点对照测试，都只能把它复制一份，那必然漂移。
    ///
    /// 现在三条官方形状由 [`Bezier::direct`] / [`Bezier::point_to_point`] /
    /// [`Bezier::soft_exit`] 在 bezier crate 单点定义（出处仍是官方动效表，
    /// 改之前先改 `docs/developer/animation.md` §1）。本方法只把「官方档位」
    /// 映射到那三条曲线，[`Self::at`] 只负责求值；**不要**在这里写
    /// `Bezier::new(...)` 字面量。
    pub const fn curve(self) -> Option<Bezier> {
        match self {
            // 官方明确"线性"，不是省事 —— 对应原文。所以它没有控制点。
            Self::Linear => None,
            // 官方「直接入口 / 直接退出」cubic-bezier(0,0,0,1)
            Self::Direct => Some(Bezier::direct()),
            // 官方「点到点」cubic-bezier(0.55,0.55,0,1)
            Self::PointToPoint => Some(Bezier::point_to_point()),
            // 官方「平缓退出」cubic-bezier(1,0,1,1)
            Self::SoftExit => Some(Bezier::soft_exit()),
            // 应用层菜单曲线：iOS 风格连续流畅减速 0.22,1.0,0.36,1.0（见枚举文档）
            Self::AppleMenu => Some(Bezier::new(0.22, 1.0, 0.36, 1.0)),
        }
    }

    /// 曲线在 `t` 处的值（`t` 已夹到 0..1）。
    ///
    /// 线性直返 `t`（零误差、不迭代）；其余交给 [`Self::curve`] 的求值。
    ///
    /// 非有限输入的方向与 [`Bezier::at`] 一致：`+∞` ⇒ 1（动画已结束），
    /// `-∞` / `NaN` ⇒ 0。所以这里只挡 `NaN`（`clamp` 遇 NaN 会返回 NaN），
    /// ±∞ 交给 `clamp` / `Bezier::at` 夹到端点。
    pub fn at(self, t: f32) -> f32 {
        if t.is_nan() {
            return 0.0;
        }
        match self.curve() {
            None => t.clamp(0.0, 1.0),
            Some(b) => b.at(t),
        }
    }
}

/// 把「已过去的毫秒数」换算成缓动后的进度（0..1）。
///
/// `elapsed` 已夹满 `dur` 以上就算是 1.0 —— 这一步很关键：
/// 动画的**任何**消费方都不必自己判"放完了没"，否则到处都会漏一次。
/// `elapsed = +∞` 同义（远超终点 ⇒ 1）；`-∞` / `NaN` / 非正 ⇒ 从 0 开始。
pub fn progress(elapsed: f32, dur: f32, easing: Easing) -> f32 {
    if !(dur.is_finite() && dur > 0.0) {
        // 时长非法时视为立即完成：返回 1 比返回 0 安全 ——
        // 0 会让动画永远不结束，而那通常表现为"停在初始外观"。
        return 1.0;
    }
    // 只挡 NaN 与非正的有穷数；+∞ 必须原样传给 easing.at（见其文档），
    // 写成 `is_finite()` 会把 +∞ 吞成 0，表现为"时钟坏了反而回到起点"。
    let raw = if elapsed.is_nan() || elapsed <= 0.0 {
        0.0
    } else {
        elapsed / dur
    };
    easing.at(raw)
}

/// 进度 → 档位（`0..=STEPS`）。未完成时落在 `1..STEPS`，完成时是 [`STEPS`]。
///
/// 消费方拿它发分类名。返回 `Option`：进度恰为 0 时返回 `None`，
/// 意思是"这一档没有任何外观差异，不要白发一个分类名" ——
/// 多发一个分类名会让样式表多一条永不命中的规则，而门禁会要求它存在。
pub fn step(p: f32) -> Option<u32> {
    step_with(p, STEPS)
}

/// 与 [`step`] 相同，但档位数由调用方给。
///
/// # 为什么需要第二个档位密度
///
/// [`STEPS`] 是页面入场用的密度（333 ms ÷ 8 ≈ 41 ms/档）。短动画
/// （例如 200 ms 上下的菜单开合）按同一个 8 档量化会出现明显的
/// 阶梯，而把全局 `STEPS` 改大又会改变 `.enter-N` 的既有规则数量。
/// 于是这里只给调用方一个**局部**密度，默认密度仍是 [`STEPS`]。
///
/// `steps == 0` 与 `p <= 0` 都返回 `None`（没有档位可发）；
/// 合法输入的范围恒为 `1..=steps`。
pub fn step_with(p: f32, steps: u32) -> Option<u32> {
    if steps == 0 || !p.is_finite() || p <= 0.0 {
        return None;
    }
    let n = (p * steps as f32).ceil() as u32;
    Some(n.clamp(1, steps))
}

// ===========================================================================
// 动画渲染缓存安全契约（ANIM-CACHE）
// ===========================================================================
//
// 问题：缓存是「输入 → 结果」的映射，而动画的输入里**一定有时钟**。如果缓存
// 键只看「静态外观输入」（样式类、主题、身份、图集 revision），那么同一份
// 静态输入在两个不同相位上会命中同一条结果 —— 表现就是转圈停住、颜色不渐变、
// 换主题后重放上一主题的帧、热重载后相位回不来。
//
// 本节的契约只有一条硬规矩：**任何可能随动画变化的结果，键里必须有 epoch
// 与 phase，而且二者都不允许被量化掉**。epoch 覆盖「语义突变」（主题 / 悬停 /
// 热重载 / 暂停后恢复 / replay），phase 覆盖「同一条时间线内的连续推进」。
// 二者合起来构成 [`AnimCacheKey`]；[`NoCrossPhaseCache`] 只接受精确相等的键，
// [`AnimationOracle`] 每帧把缓存结果与全量重算逐字节对照。

use std::collections::VecDeque;

/// 动画世代。任何让时间线「不再是原来那条」的事件都必须 +1。
///
/// 与 `Node::epoch` 的区别：节点世代描述 DOM/样式输入的突变，动画世代描述
/// **同一节点上时间线的突变**。换主题、replay、reload、pause→resume 都不会
/// 改变 DOM 身份，却必须让旧帧失效。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct AnimEpoch(u64);

impl AnimEpoch {
    /// 起点。
    pub const ZERO: Self = Self(0);

    /// 从原始计数构造（测试 / 宿主已有世代时）。
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// 原始计数。
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// 递增一代。u64 回绕在本框架寿命内不可达，仍用饱和加法避免 0 碰撞。
    pub fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// 动画相位：时间线的**精确**位置，不是样式档位。
///
/// `step` 给声明层发分类名用，但**绝不能只拿 step 当缓存键**：同一档里
/// progress 仍连续变化，拿 step 当键会把 60 帧压成 8 帧，正是"动画冻结"
/// 的典型成因。所以键同时保存 tick 与 progress 的 f32 位型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AnimPhase {
    tick: u64,
    progress_bits: u32,
    step: u16,
}

impl AnimPhase {
    /// 静止相位（tick 0、progress +0.0、无档位）。
    pub const ZERO: Self = Self {
        tick: 0,
        progress_bits: 0,
        step: 0,
    };

    /// 由帧计数与 progress 构造。`steps` 只影响档位，不影响键的精度。
    pub fn new(tick: u64, progress: f32, steps: u32) -> Self {
        let finite = if progress.is_finite() {
            progress.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Self {
            tick,
            progress_bits: finite.to_bits(),
            step: step_with(finite, steps.max(1)).unwrap_or(0) as u16,
        }
    }

    /// 本相位所在的帧序号。
    pub const fn tick(self) -> u64 {
        self.tick
    }

    /// 量化档位（只给分类名用，不参与相等性的简化）。
    pub const fn step(self) -> u16 {
        self.step
    }

    /// progress 的位型（保证 +0/-0 与相邻浮点值都不串位）。
    pub const fn progress_bits(self) -> u32 {
        self.progress_bits
    }
}

/// 易变输入指纹。FNV-1a 64，稳定跨构建，不依赖 `DefaultHasher` 的种子。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct VolatileFingerprint(u64);

impl VolatileFingerprint {
    /// 起始种子（与 core 的 FNV 族保持一致）。
    const SEED: u64 = 0xcbf2_9ce4_8422_2325;

    fn mix(h: u64, bytes: impl Iterator<Item = u8>) -> u64 {
        let mut h = h;
        for b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    /// 用一组 `(属性名, 位型)` 算指纹；顺序参与哈希。
    pub fn from_bits(entries: &[(&'static str, u64)]) -> Self {
        let mut h = Self::SEED;
        for (name, bits) in entries {
            h = Self::mix(h, name.as_bytes().iter().copied());
            h ^= 0xff;
            h = Self::mix(h, bits.to_le_bytes().iter().copied());
            h = Self::mix(h, [0xffu8].iter().copied());
        }
        Self(h)
    }

    /// 浮点便捷入口：按位比较，避免 NaN 被 `PartialEq` 吞掉。
    pub fn from_floats(entries: &[(&'static str, f32)]) -> Self {
        let bits: Vec<(&'static str, u64)> = entries
            .iter()
            .map(|(name, value)| (*name, value.to_bits() as u64))
            .collect();
        Self::from_bits(&bits)
    }

    /// 原始 64 位值。
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// 会随动画变化的属性。全部标为 volatile：它们的值不允许从跨帧缓存读取。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimatedProperty {
    /// 不透明度（淡入淡出）。
    Opacity,
    /// 颜色 / 笔刷（主题切换与颜色动画）。
    Color,
    /// 位移（入场滑动、spinner 轨道）。
    Translate,
    /// 缩放（press-scale）。
    Scale,
    /// 旋转（spinner）。
    Rotate,
    /// 动画进度本身（`animation-progress`）。
    Progress,
    /// 路径形变（morph / check-draw）。
    Path,
}

impl AnimatedProperty {
    /// 所有动画属性；新增属性时必须同步这里，门禁才能发现漏标。
    pub const ALL: [Self; 7] = [
        Self::Opacity,
        Self::Color,
        Self::Translate,
        Self::Scale,
        Self::Rotate,
        Self::Progress,
        Self::Path,
    ];

    /// 无例外：动画属性一律易变。
    pub const fn is_volatile(self) -> bool {
        true
    }

    /// 稳定属性名（进入指纹的键）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Opacity => "animation.opacity",
            Self::Color => "animation.color",
            Self::Translate => "animation.translate",
            Self::Scale => "animation.scale",
            Self::Rotate => "animation.rotate",
            Self::Progress => "animation.progress",
            Self::Path => "animation.path",
        }
    }
}

/// 动画感知的缓存键。四个维度缺一不可：
/// 世代（语义突变）+ 相位（连续推进）+ 易变值（同相位内的属性变化）+ 通道
/// （同一节点多个动画互不串台）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AnimCacheKey {
    epoch: AnimEpoch,
    phase: AnimPhase,
    volatile: VolatileFingerprint,
    channel: u16,
}

impl AnimCacheKey {
    /// 构造键。
    pub const fn new(
        epoch: AnimEpoch,
        phase: AnimPhase,
        volatile: VolatileFingerprint,
        channel: u16,
    ) -> Self {
        Self {
            epoch,
            phase,
            volatile,
            channel,
        }
    }

    /// 世代。
    pub const fn epoch(self) -> AnimEpoch {
        self.epoch
    }

    /// 相位。
    pub const fn phase(self) -> AnimPhase {
        self.phase
    }

    /// 这是否是给定世代下的结果（晚到的旧世代结果必须被拒绝）。
    pub const fn belongs_to(self, epoch: AnimEpoch) -> bool {
        self.epoch.raw() == epoch.raw()
    }

    /// 只换相位、保留其它维度 —— 动画每帧构造下一帧键的唯一入口。
    pub const fn with_phase(self, phase: AnimPhase) -> Self {
        Self { phase, ..self }
    }
}

/// 显式标记「不得跨相位复用」的单值缓存。
///
/// 容量有界（默认 8），避免长动画每帧一条把缓存撑爆；命中要求键**逐字段**
/// 相等，因此相位变一代、主题换一次、replay 一次都必然 miss。
#[derive(Debug)]
pub struct NoCrossPhaseCache<V> {
    entries: VecDeque<(AnimCacheKey, V)>,
    capacity: usize,
    hits: u64,
    misses: u64,
    stale_rejected: u64,
}

impl<V> Default for NoCrossPhaseCache<V> {
    fn default() -> Self {
        Self::with_capacity(8)
    }
}

impl<V> NoCrossPhaseCache<V> {
    /// 指定容量的空缓存（`capacity == 0` 等价于永久旁路）。
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            capacity,
            hits: 0,
            misses: 0,
            stale_rejected: 0,
        }
    }

    /// 当前缓存项数（永远不超过 `capacity`）。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 容量。
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// 命中次数。
    pub const fn hits(&self) -> u64 {
        self.hits
    }

    /// 未命中次数。
    pub const fn misses(&self) -> u64 {
        self.misses
    }

    /// 被世代守卫拒绝的写入次数。
    pub const fn stale_rejected(&self) -> u64 {
        self.stale_rejected
    }

    /// 查缓存。只有键完全相同才允许复用；相位变化必然 miss。
    pub fn get(&mut self, key: &AnimCacheKey) -> Option<&V> {
        let found = self.entries.iter().position(|(k, _)| k == key);
        match found {
            Some(i) => {
                self.hits += 1;
                // 命中项移到队尾，容量淘汰最旧的（LRU）。
                if let Some(entry) = self.entries.remove(i) {
                    self.entries.push_back(entry);
                }
                self.entries.back().map(|(_, v)| v)
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    /// 发布结果。世代不符的结果一律拒收（异步/并行计算晚到的旧帧）。
    pub fn publish(&mut self, key: AnimCacheKey, value: V, current: AnimEpoch) -> bool {
        if !key.belongs_to(current) {
            self.stale_rejected += 1;
            return false;
        }
        if self.capacity == 0 {
            return true;
        }
        self.entries.push_back((key, value));
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
        }
        true
    }

    /// 丢弃所有不属于当前世代的条目（reload / 主题切换 / replay 后调用）。
    pub fn drop_other_epochs(&mut self, current: AnimEpoch) -> usize {
        let before = self.entries.len();
        self.entries.retain(|(k, _)| k.belongs_to(current));
        before - self.entries.len()
    }
}

/// 一条动画时间线。所有会"打断时间线"的事件都显式 bump epoch。
#[derive(Debug, Clone, Copy)]
pub struct AnimationTimeline {
    epoch: AnimEpoch,
    tick: u64,
    paused: bool,
    period_ticks: u64,
    theme: VolatileFingerprint,
}

impl AnimationTimeline {
    /// 以 `period_ticks` 为周期建时间线（必须 > 0，0 视作 1）。
    pub const fn new(period_ticks: u64) -> Self {
        Self {
            epoch: AnimEpoch::ZERO,
            tick: 0,
            paused: false,
            period_ticks: if period_ticks == 0 { 1 } else { period_ticks },
            theme: VolatileFingerprint(0),
        }
    }

    /// 当前世代。
    pub const fn epoch(&self) -> AnimEpoch {
        self.epoch
    }

    /// 当前帧计数。
    pub const fn tick(&self) -> u64 {
        self.tick
    }

    /// 是否暂停。
    pub const fn is_paused(&self) -> bool {
        self.paused
    }

    /// 当前 progress（0..1，按周期回绕）。
    pub fn progress(&self) -> f32 {
        (self.tick % self.period_ticks) as f32 / self.period_ticks as f32
    }

    /// 当前相位（8 档，与页面入场同密度）。
    pub fn phase(&self) -> AnimPhase {
        AnimPhase::new(self.tick, self.progress(), STEPS)
    }

    /// 推进一帧。暂停时**不**推进相位，但也不复用跨世代结果。
    pub fn advance(&mut self) -> AnimPhase {
        if !self.paused {
            self.tick = self.tick.wrapping_add(1);
        }
        self.phase()
    }

    /// 暂停：相位冻结（此时重复帧是合法的）。
    pub fn pause(&mut self) {
        self.paused = true;
    }

    /// 恢复：世代 +1，旧相位的缓存结果全部作废。
    pub fn resume(&mut self) -> AnimEpoch {
        self.paused = false;
        self.epoch = self.epoch.next();
        self.epoch
    }

    /// 重放：回到相位 0，世代 +1。
    pub fn replay(&mut self) -> AnimEpoch {
        self.tick = 0;
        self.paused = false;
        self.epoch = self.epoch.next();
        self.epoch
    }

    /// 主题切换：世代 +1，主题指纹进易变键。
    pub fn set_theme(&mut self, theme: VolatileFingerprint) -> AnimEpoch {
        self.theme = theme;
        self.epoch = self.epoch.next();
        self.epoch
    }

    /// 当前主题指纹。
    pub const fn theme(&self) -> VolatileFingerprint {
        self.theme
    }

    /// 热重载 / 保留状态恢复：相位必须重置到 0，旧世代结果一律作废。
    /// 即便宿主交回了一个"保留的 tick"，也不允许恢复它 —— 那是 stale phase
    /// replay 的经典来源。
    pub fn reload(&mut self, _retained_tick: Option<u64>) -> AnimEpoch {
        self.tick = 0;
        self.paused = false;
        self.epoch = self.epoch.next();
        self.epoch
    }

    /// 用当前时间线构造缓存键。
    pub fn key(&self, volatile: VolatileFingerprint, channel: u16) -> AnimCacheKey {
        AnimCacheKey::new(
            self.epoch,
            self.phase(),
            volatile.merge(self.theme),
            channel,
        )
    }
}

impl VolatileFingerprint {
    /// 并入另一个指纹（顺序敏感）。
    pub fn merge(self, other: Self) -> Self {
        Self(Self::mix(self.0, other.0.to_le_bytes().iter().copied()))
    }
}

/// 逐帧对照结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameVerdict {
    /// 缓存与全量重算逐字节相同，且相位推进时确实换了画面。
    Match,
    /// 字节不同 —— 缓存发布了错误结果。
    ByteMismatch,
    /// 相位推进了但画面没变 —— 冻结帧。
    Frozen,
    /// 结果属于旧世代。
    StaleEpoch,
}

/// 调试 oracle：每帧把「缓存结果」与「全量重算」逐字节对照，并额外检查
/// 「相位推进 ⇒ 像素必须变化」（暂停帧除外）。只在诊断/测试构建中使用，
/// 但它是纯 CPU 的，release 打开也不会引入 unsafe 或全局状态。
#[derive(Debug, Default)]
pub struct AnimationOracle {
    frames: Vec<(u64, AnimPhase, u64)>,
    mismatches: usize,
    frozen: usize,
    stale: usize,
    last_phase_tick: Option<u64>,
    last_hash: u64,
}

impl AnimationOracle {
    /// 空 oracle。
    pub fn new() -> Self {
        Self::default()
    }

    /// 稳定字节哈希（FNV-1a 64），用于逐帧指纹与差异定位。
    pub fn hash(bytes: &[u8]) -> u64 {
        VolatileFingerprint::mix(VolatileFingerprint::SEED, bytes.iter().copied())
    }

    /// 记录一帧。`current` 必须与键的世代一致，否则直接判 `StaleEpoch`。
    pub fn compare_frame(
        &mut self,
        index: u64,
        key: AnimCacheKey,
        current: AnimEpoch,
        cached: &[u8],
        uncached: &[u8],
    ) -> FrameVerdict {
        if !key.belongs_to(current) {
            self.stale += 1;
            return FrameVerdict::StaleEpoch;
        }
        let hash = Self::hash(cached);
        let verdict = if cached != uncached {
            self.mismatches += 1;
            FrameVerdict::ByteMismatch
        } else if let Some(prev_tick) = self.last_phase_tick {
            if key.phase().tick() > prev_tick && hash == self.last_hash {
                self.frozen += 1;
                FrameVerdict::Frozen
            } else {
                FrameVerdict::Match
            }
        } else {
            FrameVerdict::Match
        };
        self.last_phase_tick = Some(key.phase().tick());
        self.last_hash = hash;
        self.frames.push((index, key.phase(), hash));
        verdict
    }

    /// 记录的帧数。
    pub fn frames(&self) -> usize {
        self.frames.len()
    }

    /// 字节不一致帧数。
    pub const fn mismatches(&self) -> usize {
        self.mismatches
    }

    /// 冻结帧数。
    pub const fn frozen_frames(&self) -> usize {
        self.frozen
    }

    /// 旧世代结果数。
    pub const fn stale_rejections(&self) -> usize {
        self.stale
    }

    /// 完整通过（无差异、无冻结、无旧结果）。
    pub fn all_ok(&self) -> bool {
        self.mismatches == 0 && self.frozen == 0 && self.stale == 0
    }

    /// 逐帧哈希快照（测试与诊断用）。
    pub fn hashes(&self) -> Vec<(u64, u64)> {
        self.frames.iter().map(|(i, _, h)| (*i, *h)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_is_the_single_source_of_control_points() {
        assert_eq!(Easing::Linear.curve(), None);
        assert_eq!(
            Easing::Direct.curve().unwrap().control_points(),
            (0.0, 0.0, 0.0, 1.0)
        );
        assert_eq!(
            Easing::PointToPoint.curve().unwrap().control_points(),
            (0.55, 0.55, 0.0, 1.0)
        );
        assert_eq!(
            Easing::SoftExit.curve().unwrap().control_points(),
            (1.0, 0.0, 1.0, 1.0)
        );
        assert_eq!(
            Easing::AppleMenu.curve().unwrap().control_points(),
            (0.22, 1.0, 0.36, 1.0)
        );
    }

    #[test]
    fn at_maps_positive_infinity_to_end_and_negative_infinity_nan_to_start() {
        for e in [
            Easing::Linear,
            Easing::Direct,
            Easing::PointToPoint,
            Easing::SoftExit,
            Easing::AppleMenu,
        ] {
            assert_eq!(e.at(f32::NAN), 0.0, "{e:?} NaN");
            assert_eq!(e.at(f32::INFINITY), 1.0, "{e:?} +inf ⇒ 已结束");
            assert_eq!(e.at(f32::NEG_INFINITY), 0.0, "{e:?} -inf");
        }
        // 线性分支不迭代，直接夹到 0..1（零误差）。
        assert_eq!(Easing::Linear.at(0.375), 0.375);
        assert_eq!(Easing::Linear.at(-0.25), 0.0);
        assert_eq!(Easing::Linear.at(1.5), 1.0);
    }

    #[test]
    fn progress_folds_invalid_duration_elapsed_and_normal_time() {
        // 时长非法 ⇒ 立即完成（返回 1 比 0 安全：0 会让动画永不结束）。
        for dur in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(progress(0.0, dur, Easing::Linear), 1.0, "dur={dur}");
        }
        // elapsed = +∞ ⇒ 已结束（1）；NaN / -∞ / 非正 ⇒ 从 0 开始。
        assert_eq!(progress(f32::INFINITY, 100.0, Easing::SoftExit), 1.0);
        assert_eq!(progress(f32::INFINITY, 100.0, Easing::Linear), 1.0);
        assert_eq!(progress(f32::NAN, 100.0, Easing::Direct), 0.0);
        assert_eq!(progress(f32::NEG_INFINITY, 100.0, Easing::Direct), 0.0);
        assert_eq!(progress(-1.0, 100.0, Easing::AppleMenu), 0.0);
        assert_eq!(progress(0.0, 100.0, Easing::Linear), 0.0);

        // 正常路径：先算 raw = elapsed / dur，再过缓动。
        assert_eq!(progress(25.0, 100.0, Easing::Linear), 0.25);
        assert_eq!(progress(50.0, 100.0, Easing::Linear), 0.5);
        assert_eq!(progress(150.0, 100.0, Easing::Linear), 1.0);
    }

    #[test]
    fn step_with_clamps_to_literal_tiers() {
        assert_eq!(step_with(0.0, 8), None);
        assert_eq!(step_with(-0.1, 8), None);
        assert_eq!(step_with(f32::NAN, 8), None);
        assert_eq!(step_with(0.5, 0), None, "0 档没有可发的分类名");

        assert_eq!(step_with(0.01, 8), Some(1));
        assert_eq!(step_with(0.125, 8), Some(1));
        assert_eq!(step_with(0.126, 8), Some(2));
        assert_eq!(step_with(0.5, 8), Some(4));
        assert_eq!(step_with(1.0, 8), Some(8));
        assert_eq!(step_with(2.0, 8), Some(8), "超过 1 也不能越界");
        assert_eq!(step_with(f32::INFINITY, 8), None, "非有限输入不发档位");
        assert_eq!(step(0.5), Some(4), "默认密度就是 8 档");
    }
}
