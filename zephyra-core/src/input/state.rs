//! 核心侧输入可观测状态（G4 桥 `stats` 字段的真实数据源）。
//!
//! # 为什么住在核心
//!
//! 桥字段的语义是「框架**实际看到**了什么」，不是应用猜出来的。计数器必须在
//! 事件路径上、与按下态/手势状态**同一处**更新，否则就会出现「点击计数器
//! 变了但 pressed 没清」这类自相矛盾的读数。宿主只需把这些值抄进应用面
//! `InputState`（`zephyra-fx`），桥再读 `InputState` —— 全链路没有一处假值。
//!
//! # 零分配
//!
//! 手势名与操作名以**类型**（`StaticGesture` / `ManipulationDelta`）保存，
//! 不存 `String`：Up / Move 是热路径，每次 `format!` 都会在帧时间上留尖峰。
//! 需要文本形式（桥的 `Debug` 字符串）的那一侧在**序列化时**再格式化。

use crate::id::ElementKey;

use super::gesture::StaticGesture;
use super::manipulation::ManipulationDelta;
use super::momentum::InertiaState;

/// 与 G4 `PointerObservability` 八个字段一一对应的**真实**状态。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InputObservability {
    /// 活跃指针数（直接来自 8 槽指针表，不是缓存的近似值）。
    pub active_pointers: usize,
    /// `Cancel` 事件累计数（A19；与捕获丢失**分开**计）。
    pub cancelled_count: usize,
    /// 终态 `CaptureLost` 事件累计数（A06；`Cancel` **不**计入）。
    pub capture_lost_count: usize,
    /// 最近一次静态手势（`None` = 本轮还没有）。
    pub last_gesture: Option<StaticGesture>,
    /// 最近一次操作增量（非空闲）—— 文本形式由桥在序列化时 `Debug` 化。
    pub last_manipulation: Option<ManipulationDelta>,
    /// 最近一次 `ManipulationEnded` 交接出的惯性状态（含速度 px/秒）。
    pub last_inertia: Option<InertiaState>,
    /// 当前**行为**焦点 key。由 Group 2 的宿主在焦点变化时通过
    /// [`InputRouter::set_focused_key`](super::router::InputRouter::set_focused_key) 写入 ——
    /// 核心不猜焦点，所以默认是 `None`（桥报 `null`，不伪造）。
    pub focused_key: Option<ElementKey>,
    /// 掌面启发式压掉的接触点数（在**首次锁存**时按当时的活跃触摸点数计一次）。
    pub palm_rejected_count: usize,
}

impl InputObservability {
    /// 新建空状态。
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前焦点 key（`None` = 宿主还没接这一路）。
    #[inline]
    pub fn focused_key(&self) -> Option<&ElementKey> {
        self.focused_key.as_ref()
    }

    /// 惯性速度（px/秒）。仅在惯性**有效**时给出，否则 `None` —— 桥不会把
    /// 「从未甩过」伪装成 `(0, 0)`。
    #[inline]
    pub fn inertia_velocity(&self) -> Option<(f32, f32)> {
        self.last_inertia
            .filter(|i| i.is_active())
            .map(|i| (i.velocity_x(), i.velocity_y()))
    }

    /// 全量复位（窗口失焦等异常恢复）：计数器**保留**（它们是累计诊断量），
    /// 瞬时状态清空。
    pub fn reset_transient(&mut self) {
        self.active_pointers = 0;
        self.last_gesture = None;
        self.last_manipulation = None;
        self.last_inertia = None;
        self.focused_key = None;
    }
}
