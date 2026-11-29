//! 静态手势识别：轻点（Tap）/ 双击（DoubleTap）/ 长按（Holding）。
//!
//! # 官方指南里的位置
//!
//! 触控指南把手势分成三档：
//!
//! | 档 | 事件 | 本模块 |
//! |---|---|---|
//! | 静态手势 | Tap / DoubleTap / RightTap / Holding | ✅ 本模块（RightTap 见下） |
//! | 指针事件 | Pressed / Released / Moved / … | [`super::pointer`] |
//! | 操作事件 | ManipulationStarted / Delta / Inertia / Completed | [`super::manipulation`] |
//!
//! # 计时判据的取舍
//!
//! 指南说「尽量不要使用计时交互（适当用例：**长按**）」，同时又明确把
//! Tap / DoubleTap / Holding 列进 Windows 的标准手势集。所以：
//!
//! - **轻点**（Tap）不是「计时交互」—— 它是「按下与抬起落在同一处」的
//!   **空间**判据；时长只是**上限**（按住不动超过上限就不再是轻点）。
//! - **双击**（DoubleTap）天然是计时的 —— 两次轻点的间隔窗口。
//! - **长按**（Holding）是指南明确认可的计时交互。
//!
//! # 为什么不按「手指数量」区分
//!
//! 指南：「不应按所用手指数来区分操作。」所以本模块**只跟踪一根**主指针
//! （最先按下的那根），多指时**不**产生轻点 —— 但也**不**因为「多指」而
//! 改变判据；多指的操作数据走 [`super::manipulation`]。
//!
//! # 阈值
//!
//! 数值取自 WinUI 的默认手势参数（那是 Windows 平台自己认的数）：
//!
//! - 轻点位移容差 **10 px**：指尖抖动不该让轻点变成「拖」。
//! - 轻点时长上限 **500 ms**：与长按阈值同值（超过就不是轻点了）。
//! - 长按时长 **500 ms**。
//! - 双击间隔 **300 ms**，双击位移容差 **24 px**（比轻点宽 ——
//!   两次轻点之间手会抖得更厉害）。
//!
//! ⚠️ 阈值是**物理像素**。指南的「接触几何」一节指出：指尖的接触区域
//! 大于单一 x-y 坐标 —— 所以容差就是那圈「手指比针尖粗」的补偿。

use super::pointer::{PointerEvent, PointerPhase, PointerSource};

/// 轻点位移容差（物理 px）。
pub const TAP_SLOP_PX: f32 = 10.0;

/// 轻点时长上限（ms）；超过即不是轻点。
pub const TAP_MAX_DURATION_MS: u64 = 500;

/// 长按时长（ms）。
pub const HOLD_DURATION_MS: u64 = 500;

/// 双击间隔窗口（ms）。
pub const DOUBLE_TAP_INTERVAL_MS: u64 = 300;

/// 双击两次落点之间的最大距离（px）。
pub const DOUBLE_TAP_SLOP_PX: f32 = 24.0;

/// 双指轻点（RightTap）两次抬起之间的最大间隔（ms）。
///
/// 两根手指要几乎是「同时抬」才算一次右键，而不是两次独立的轻点。100 ms
/// 比 [`DOUBLE_TAP_INTERVAL_MS`] 更紧：前者是**同一时刻的两根手指**，后者是
/// **先后两次点击**。
pub const RIGHT_TAP_MAX_GAP_MS: u64 = 100;

/// 一次静态手势的产出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticGesture {
    /// 轻点（按下与抬起落在同一处，且未超时）。
    Tapped,
    /// 双击（两次轻点，间隔与距离都在窗口内）。
    DoubleTapped,
    /// 双指轻点（两根手指同时按下、几乎同时干净抬起）—— 触控版的右键。
    ///
    /// 与单指轻点互斥：构成 RightTap 的两根手指**都不**产出 `Tapped`。
    RightTap,
    /// 长按（按住超过 [`HOLD_DURATION_MS`] 且没挪动）。
    Holding,
}

/// 静态手势状态机。
#[derive(Clone, Default)]
pub(crate) struct StaticGestures {
    /// 主指针按下时的状态。
    active: Option<Active>,
    /// 第二根**同时按下**的手指（仅触摸来源）。它让「两根手指一起轻点」
    /// 成为 RightTap 候选；不参与单指轻点判据。
    secondary: Option<Active>,
    /// 一根已干净抬起、等待另一根抬起以判定 RightTap。
    right: Option<RightTapCandidate>,
    /// 上一次轻点（用于双击判定）。
    last_tap: Option<TapRecord>,
    /// 本次按下已经报过长按（长按只报一次）。
    held_reported: bool,
}

#[derive(Clone, Copy)]
struct Active {
    id: u64,
    x: f32,
    y: f32,
    down_ms: u64,
    /// 是否已经挪出了容差（挪出后不再是轻点/长按候选）。
    moved: bool,
}

#[derive(Clone, Copy)]
struct TapRecord {
    x: f32,
    y: f32,
    up_ms: u64,
}

/// 双指轻点的「先抬一根、等后一根」状态。
#[derive(Clone, Copy)]
struct RightTapCandidate {
    /// 先抬起那一根的落点与时刻。
    first: TapRecord,
    /// 仍在下的那一根；它的 Move 仍要能毁掉这次轻点。
    remaining: Active,
}

impl StaticGestures {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 喂一个指针事件，返回它产出的静态手势（至多一个）。
    pub(crate) fn on_pointer(&mut self, ev: PointerEvent) -> Option<StaticGesture> {
        match ev.phase {
            PointerPhase::Down => {
                // 新按下开始跟踪。⚠ **已有主指针时不换**：多指场景下第二根手指
                // 不能顶掉第一根 —— 否则「第一根按住、第二根点了别处」会把
                // 主指针换掉，第一根的轻点就丢了。
                if self.active.is_none() {
                    self.active = Some(Active {
                        id: ev.id,
                        x: ev.x,
                        y: ev.y,
                        down_ms: ev.time_ms,
                        moved: false,
                    });
                } else if self.secondary.is_none()
                    && ev.source == PointerSource::Touch
                    && self.active.map(|a| a.id != ev.id).unwrap_or(false)
                {
                    // 第二根**同时按下**的触摸手指 ⇒ RightTap 候选。
                    // 单指轻点策略（本文件头的「不按手指数区分操作」）不变：
                    // 只有构成一个干净的双指轻点时才会产出新变体。
                    self.secondary = Some(Active {
                        id: ev.id,
                        x: ev.x,
                        y: ev.y,
                        down_ms: ev.time_ms,
                        moved: false,
                    });
                }
                self.held_reported = false;
                None
            }
            PointerPhase::Move => {
                if let Some(active) = self.active.as_mut() {
                    mark_moved(active, ev);
                }
                if let Some(sec) = self.secondary.as_mut() {
                    mark_moved(sec, ev);
                }
                if let Some(right) = self.right.as_mut() {
                    mark_moved(&mut right.remaining, ev);
                }
                None
            }
            PointerPhase::Up => {
                // 候选已成形：等待中的那根抬起 ⇒ 判定 RightTap。
                if let Some(right) = self.right.take() {
                    if right.remaining.id == ev.id {
                        let gap = ev.time_ms.saturating_sub(right.first.up_ms);
                        let clean = !right.remaining.moved
                            && ev.time_ms.saturating_sub(right.remaining.down_ms)
                                <= TAP_MAX_DURATION_MS
                            && gap <= RIGHT_TAP_MAX_GAP_MS;
                        // 双指轻点不喂单指双击窗口。
                        self.last_tap = None;
                        return if clean {
                            Some(StaticGesture::RightTap)
                        } else {
                            None
                        };
                    }
                    // 不是等待中的手指：恢复候选，别把它弄丢。
                    self.right = Some(right);
                }

                let active = self.active.take()?;
                if active.id != ev.id {
                    // **第二根先抬**：主键还在，交给 RightTap 候选收口。
                    if let Some(sec) = self.secondary.take() {
                        if sec.id == ev.id {
                            if both_clean(&active, &sec, ev.time_ms) {
                                self.right = Some(RightTapCandidate {
                                    first: TapRecord {
                                        x: ev.x,
                                        y: ev.y,
                                        up_ms: ev.time_ms,
                                    },
                                    remaining: active,
                                });
                            } else {
                                self.last_tap = None;
                                self.active = Some(active);
                            }
                            return None;
                        }
                        self.secondary = Some(sec);
                    }
                    self.active = Some(active);
                    return None;
                }
                // **主指针先抬**：第二根还在，同样交给 RightTap 候选。
                if let Some(sec) = self.secondary.take() {
                    if both_clean(&active, &sec, ev.time_ms) {
                        self.right = Some(RightTapCandidate {
                            first: TapRecord {
                                x: ev.x,
                                y: ev.y,
                                up_ms: ev.time_ms,
                            },
                            remaining: sec,
                        });
                    } else {
                        self.last_tap = None;
                    }
                    return None;
                }
                // 单指策略（保持不变）。
                if active.moved {
                    self.last_tap = None;
                    return None;
                }
                let duration = ev.time_ms.saturating_sub(active.down_ms);
                if duration > TAP_MAX_DURATION_MS {
                    // 按太久 ⇒ 这是长按，不是轻点。双击窗口也要断掉。
                    self.last_tap = None;
                    return None;
                }
                // 双击判定：上一次轻点存在、间隔在窗口内、两次落点够近。
                let is_double = match self.last_tap {
                    Some(prev) => {
                        let dt = ev.time_ms.saturating_sub(prev.up_ms);
                        let dx = ev.x - prev.x;
                        let dy = ev.y - prev.y;
                        dt <= DOUBLE_TAP_INTERVAL_MS
                            && (dx * dx + dy * dy).sqrt() <= DOUBLE_TAP_SLOP_PX
                    }
                    None => false,
                };
                if is_double {
                    // 双击吃掉这次轻点 —— 不重复报两次。
                    self.last_tap = None;
                    Some(StaticGesture::DoubleTapped)
                } else {
                    self.last_tap = Some(TapRecord {
                        x: ev.x,
                        y: ev.y,
                        up_ms: ev.time_ms,
                    });
                    Some(StaticGesture::Tapped)
                }
            }
            PointerPhase::Cancel | PointerPhase::CaptureLost => {
                // 取消 / 捕获丢失 ⇒ 这一下**不算数**：清掉轻点窗口（用户是被
                // 系统抢走的，后续的轻点与它无关）。两者都按 Cancel 语义回滚，
                // 但路由层会给出不同的事件（见 RoutedEvent::CaptureLost）。
                let tracked = self.active.map(|a| a.id == ev.id).unwrap_or(false)
                    || self.secondary.map(|a| a.id == ev.id).unwrap_or(false)
                    || self.right.map(|r| r.remaining.id == ev.id).unwrap_or(false);
                if tracked {
                    self.active = None;
                    self.secondary = None;
                    self.right = None;
                    self.held_reported = false;
                    self.last_tap = None;
                }
                None
            }
        }
    }

    /// 掌面命中时清掉全部轻点状态：这一轮接触**一律不算** Tap / DoubleTap。
    pub(crate) fn clear_tap_state(&mut self) {
        self.active = None;
        self.secondary = None;
        self.right = None;
        self.last_tap = None;
        // 防止掌面按住不动时 tick 报出长按。
        self.held_reported = true;
    }

    /// 每帧调用：检查主指针是否已经按住够久，够久则报一次长按。
    ///
    /// # 为什么要有这个「每帧」入口
    ///
    /// 长按是**时间到了**才发生的事，而「时间到了」那一刻**没有任何输入事件**
    /// —— 用户的手指一动不动。所以它不能靠事件驱动，只能靠**时钟**驱动。
    ///
    /// 宿主每帧调一次（零成本：没按下时立刻返回）。
    pub(crate) fn tick(&mut self, time_ms: u64) -> Option<StaticGesture> {
        if self.held_reported {
            return None;
        }
        // 两根手指同时按着是 RightTap 候选（或一次操作），不是长按。
        if self.secondary.is_some() || self.right.is_some() {
            return None;
        }
        let active = self.active.as_ref()?;
        if active.moved {
            return None;
        }
        if time_ms.saturating_sub(active.down_ms) < HOLD_DURATION_MS {
            return None;
        }
        self.held_reported = true;
        Some(StaticGesture::Holding)
    }
}

/// 位移超出轻点容差 ⇒ 这根手指不再是轻点候选。
fn mark_moved(active: &mut Active, ev: PointerEvent) {
    if active.id != ev.id || active.moved {
        return;
    }
    let dx = ev.x - active.x;
    let dy = ev.y - active.y;
    if (dx * dx + dy * dy).sqrt() > TAP_SLOP_PX {
        active.moved = true;
    }
}

/// 两根手指都干净地按下/停留 ⇒ 可以进入 RightTap 候选。
fn both_clean(a: &Active, b: &Active, up_ms: u64) -> bool {
    !a.moved
        && !b.moved
        && up_ms.saturating_sub(a.down_ms) <= TAP_MAX_DURATION_MS
        && up_ms.saturating_sub(b.down_ms) <= TAP_MAX_DURATION_MS
}

#[cfg(test)]
#[path = "../../tests/unit/gesture.rs"]
mod tests;
