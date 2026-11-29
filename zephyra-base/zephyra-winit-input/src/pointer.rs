//! 指针翻译：winit 的指针事件 → core 的 [`PointerEvent`]。
//!
//! # 为什么在这里
//!
//! 三个宿主（D3D11 / D3D12 / Vulkan）**互不依赖** —— 那是仓库的硬边界。
//! 但「winit 的 `WindowEvent::Touch` 怎么变成 core 的 `PointerEvent`」与
//! 后端**无关**，抄三份就意味着三份会漂移（键盘那条路已经漂移过一次：
//! Vulkan 宿主把 `key_events` 写死成空值，Linux 上键盘从未接通过，
//! 而没有任何东西会报错）。
//!
//! 触控这条路的漂移后果更严重：**触控完全不通**（三个宿主都不处理
//! `WindowEvent::Touch`），而 winit 又已经 `RegisterTouchWindow` ——
//! 那会**关掉 Windows 的「触摸提升为鼠标」**，于是触摸事件**既不是触摸
//! 也不是鼠标**，被整个丢掉。
//!
//! # 时刻从哪来
//!
//! winit 的 `Touch` 事件**不带时间戳**（`KeyboardInput` 才有）。
//! 而静态手势（轻点 / 双击 / 长按）是**计时**的 —— 所以翻译器自带一个
//! **单调**时钟（[`std::time::Instant`]）。
//!
//! 为什么不用系统时间：系统时间被改（对时、时区切换、夏令时）会让手势
//! 判据突然失效（「轻点」变成「双击」或反过来）。单调时钟没有这个问题。

use std::time::Instant;

use zephyra_core::input::pointer::{DEFAULT_POINTER_PRESSURE, UNKNOWN_CONTACT_SIZE};
use zephyra_core::input::{PointerEvent, PointerPhase, PointerSource};

/// 指针翻译器：winit 事件 → core 指针事件。
///
/// # 零分配
///
/// 它只持一个 [`Instant`] 与两个标量，构造一次之后**不再分配**。
#[derive(Debug, Clone)]
pub struct PointerTranslator {
    /// 单调时钟的起点（构造时刻）。
    start: Instant,
}

impl Default for PointerTranslator {
    fn default() -> Self {
        Self::new()
    }
}

impl PointerTranslator {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }

    /// 当前时刻（**单调**毫秒，自构造起算）。
    #[inline]
    pub fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    /// winit 的 `Touch::force` → 0.0..=1.0 的归一化压力。
    ///
    /// # 平台事实（winit 0.30.13 / Windows）
    ///
    /// - `WM_POINTER` 路径：`GetPointerTouchInfo` / `GetPointerPenInfo` 给出真实
    ///   压力，winit 包成 `Force::Normalized(pressure / 1024.0)`（`event_loop.rs`
    ///   的 `normalize_pointer_pressure`）。这里取 `Force::normalized()` 即可。
    /// - 旧 `WM_TOUCH` 路径：winit 明确写 `force: None`（源码注释：
    ///   "WM_TOUCH doesn't support pressure information"）→ 返回默认 0.5。
    ///
    /// 鼠标与任何没有压力的外设同理返回 [`DEFAULT_POINTER_PRESSURE`]。真实值
    /// 钳到 0.0..=1.0，非有限值退回默认。
    #[inline]
    pub fn pressure_from_force(force: Option<winit::event::Force>) -> f32 {
        match force {
            Some(f) => {
                let p = f.normalized() as f32;
                if p.is_finite() {
                    p.clamp(0.0, 1.0)
                } else {
                    DEFAULT_POINTER_PRESSURE
                }
            }
            None => DEFAULT_POINTER_PRESSURE,
        }
    }

    /// 一次触摸事件 → core 指针事件（没有压力 / 接触几何时的便捷入口）。
    ///
    /// 等价于 [`Self::touch_with_details`] 传默认压力与未知接触尺寸；测试与
    /// 注入路径用它，真实触摸请用带详情的版本以保留 OS 给的压力。
    #[inline]
    pub fn touch(&self, phase: winit::event::TouchPhase, id: u64, x: f32, y: f32) -> PointerEvent {
        self.touch_with_details(
            phase,
            id,
            x,
            y,
            DEFAULT_POINTER_PRESSURE,
            UNKNOWN_CONTACT_SIZE,
            UNKNOWN_CONTACT_SIZE,
        )
    }

    /// 一次触摸事件 → core 指针事件，**保留压力与接触几何**。
    ///
    /// `pressure` 应由 [`Self::pressure_from_force`] 从 `Touch::force` 得到。
    /// `contact_width` / `contact_height` 在 winit 0.30 里无来源（`Touch` 结构
    /// 没有接触区字段），宿主一律传 [`UNKNOWN_CONTACT_SIZE`]；参数留在这里是
    /// 为了让未来的宿主 / 原生后端能填真实值而不必再改核心类型。
    ///
    /// # 相位映射
    ///
    /// | winit | core | 含义 |
    /// |---|---|---|
    /// | `Started` | [`PointerPhase::Down`] | 手指落下 |
    /// | `Moved` | [`PointerPhase::Move`] | 手指移动 |
    /// | `Ended` | [`PointerPhase::Up`] | 手指抬起 |
    /// | `Cancelled` | [`PointerPhase::Cancel`] | **被系统抢走**（异常结束）|
    ///
    /// ⚠ `Cancelled` **不是** `Ended`：系统接管手势时应用收到取消，核心清按下态、
    /// **不提交点击**（否则用户还在按着就误触发一次点击）。
    ///
    /// winit 0.30 没有捕获丢失相位，所以上表**不含** `CaptureLost`；那一路走
    /// [`Self::capture_lost`]（桥 `capturelost <id>` / 未来的原生钩子）。
    ///
    /// # 保真度边界
    ///
    /// `contact_width` / `contact_height` 恒为 [`UNKNOWN_CONTACT_SIZE`]（0.0）：
    /// winit 0.30 的 `Touch` 不暴露接触几何，宿主层**无法**提高这项保真度；
    /// 掌面拒绝只能用多点 id 回退启发式。压力来自 `Touch::force`（旧 WM_TOUCH
    /// 路径为 None → 默认 0.5），同样无法在这里补出 OS 未报告的真实值。
    ///
    /// # 坐标单位
    ///
    /// `x` / `y` 是**物理像素**（与 core 里其它坐标同一套）。
    ///
    /// 这是公开的触摸输入 API，签名跨后端保持稳定；参数个数是有意设计的。
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn touch_with_details(
        &self,
        phase: winit::event::TouchPhase,
        id: u64,
        x: f32,
        y: f32,
        pressure: f32,
        contact_width: f32,
        contact_height: f32,
    ) -> PointerEvent {
        let phase = match phase {
            winit::event::TouchPhase::Started => PointerPhase::Down,
            winit::event::TouchPhase::Moved => PointerPhase::Move,
            winit::event::TouchPhase::Ended => PointerPhase::Up,
            winit::event::TouchPhase::Cancelled => PointerPhase::Cancel,
        };
        PointerEvent {
            id,
            x,
            y,
            phase,
            source: PointerSource::Touch,
            time_ms: self.now_ms(),
            pressure: pressure.clamp(0.0, 1.0),
            contact_width,
            contact_height,
        }
    }

    /// 指针**捕获丢失**（A06）→ core `PointerPhase::CaptureLost`。
    ///
    /// # 为什么单独一个入口
    ///
    /// winit 0.30 的 `TouchPhase` 只有 Started / Moved / Ended / Cancelled，
    /// **没有**捕获丢失相位，所以 [`Self::touch_with_details`] 无法翻译它。
    /// 桥命令 `capturelost <id>`（G4）与未来的原生 `WM_POINTERCAPTURECHANGED`
    /// 钩子（G3）直接调本方法，走 core 的专用通道：
    ///
    /// - 与 `Cancelled`（A19）一样回滚按下态、**不**合成 `Click`；
    /// - 但 `capture_lost_count` 与 `RoutedEvent::CaptureLost` 独立计数 / 派发，
    ///   不冒充一次「系统抢走手势」。
    ///
    /// 坐标取调用方给的最后一处指针位置（捕获丢失事件本身不带坐标）；压力与
    /// 接触几何填 winit 能给的默认值，不伪造 OS 没有提供的测量值。
    #[inline]
    pub fn capture_lost(&self, id: u64, x: f32, y: f32) -> PointerEvent {
        PointerEvent {
            id,
            x,
            y,
            phase: PointerPhase::CaptureLost,
            source: PointerSource::Touch,
            time_ms: self.now_ms(),
            pressure: DEFAULT_POINTER_PRESSURE,
            contact_width: UNKNOWN_CONTACT_SIZE,
            contact_height: UNKNOWN_CONTACT_SIZE,
        }
    }

    /// 鼠标移动 → core 指针事件。
    #[inline]
    pub fn mouse_move(&self, x: f32, y: f32) -> PointerEvent {
        PointerEvent {
            // 鼠标只有一个指针 —— id 恒为 0。
            id: 0,
            x,
            y,
            phase: PointerPhase::Move,
            source: PointerSource::Mouse,
            time_ms: self.now_ms(),
            // 鼠标没有压力 / 接触几何概念 —— 用哨兵值，不做假测量。
            pressure: DEFAULT_POINTER_PRESSURE,
            contact_width: UNKNOWN_CONTACT_SIZE,
            contact_height: UNKNOWN_CONTACT_SIZE,
        }
    }

    /// 鼠标按键（按下 / 抬起）→ core 指针事件。
    #[inline]
    pub fn mouse_button(&self, pressed: bool, x: f32, y: f32) -> PointerEvent {
        PointerEvent {
            id: 0,
            x,
            y,
            phase: if pressed {
                PointerPhase::Down
            } else {
                PointerPhase::Up
            },
            source: PointerSource::Mouse,
            time_ms: self.now_ms(),
            pressure: DEFAULT_POINTER_PRESSURE,
            contact_width: UNKNOWN_CONTACT_SIZE,
            contact_height: UNKNOWN_CONTACT_SIZE,
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/pointer.rs"]
mod tests;
