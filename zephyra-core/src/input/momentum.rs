//! 惯性动量（自 JS `main_momentum_tick` 移植，f32 重写）。
//!
//! - **帧率无关**：摩擦系数按实际帧间隔折算（基准 60Hz/16ms），
//!   掉帧时惯性不忽快忽慢；
//! - **静止零开销**：未激活时 [`Momentum::tick`] 立即返回 `None`，
//!   不做任何数学运算；
//! - **立即收敛**：速度低于停止阈值即停，不留长尾空转（省电）。

/// 低速摩擦基准（60Hz 每帧速度保留比例）。
const FRICTION_BASE: f32 = 0.65;
/// 高速摩擦上限。
const FRICTION_MAX: f32 = 0.85;
/// 速度 → 摩擦的平滑尺度（px/帧）。
const SPEED_SMOOTH: f32 = 8.0;
/// 停止阈值（px/帧）：任一分量低于即收敛。
const STOP_THRESHOLD: f32 = 0.5;
/// 基准帧时长（秒）。
const BASE_FRAME_SECS: f32 = 16.0 / 1000.0;

/// 惯性动量状态（`Copy`，12 字节）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Momentum {
    vx: f32,
    vy: f32,
    active: bool,
}

impl Momentum {
    pub fn new() -> Self {
        Self::default()
    }

    /// 是否正在惯性滚动。
    #[inline]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// 以释放瞬间的速度（px/帧）启动惯性。
    #[inline]
    pub fn start(&mut self, vx: f32, vy: f32) {
        // 非有限初速会让 `speed` / `frame_friction` 变成 NaN 或 ∞：
        // NaN 恰好在阈值判断里收敛，∞ 则永远 `abs() > STOP_THRESHOLD`，
        // 每帧吐出 ∞ 位移且惯性永不停止。两者都不是有效手势速度。
        if !vx.is_finite() || !vy.is_finite() {
            self.stop();
            return;
        }
        self.vx = vx;
        self.vy = vy;
        self.active = true;
    }

    /// 立即停止惯性。
    #[inline]
    pub fn stop(&mut self) {
        self.vx = 0.0;
        self.vy = 0.0;
        self.active = false;
    }

    /// 每帧积分：返回本帧位移 `(dx, dy)`；已静止或已收敛时返回 `None`
    /// （无任何数学运算，空闲零开销）。
    ///
    /// 速度单位为 px/16ms；位移按实际帧间隔积分（`dt_units` 折算），
    /// 摩擦同样按帧间隔折算——tick 节拍变化（高刷 / 掉帧）时滚动速度与
    /// 总位移保持一致，实现真正的帧率无关。
    pub fn tick(&mut self, dt_secs: f32) -> Option<(f32, f32)> {
        if !self.active {
            return None;
        }
        // NaN 的 dt 会让 `dt_units` / 摩擦 / 位移全部变成 NaN；本帧不推进，
        // 但保留状态，下一个有限 dt 仍可继续惯性。
        if !dt_secs.is_finite() {
            return None;
        }

        let dt_units = (dt_secs / BASE_FRAME_SECS).clamp(0.1, 8.0);
        let speed = (self.vx * self.vx + self.vy * self.vy).sqrt();
        // 摩擦随速度平滑：慢 → FRICTION_BASE，快 → FRICTION_MAX
        let friction =
            FRICTION_MAX - (FRICTION_MAX - FRICTION_BASE) * (-speed / SPEED_SMOOTH).exp();
        let frame_friction = friction.powf(dt_units);

        self.vx *= frame_friction;
        self.vy *= frame_friction;

        if self.vx.abs() > STOP_THRESHOLD || self.vy.abs() > STOP_THRESHOLD {
            // 位移按实际帧间隔积分（速度 × 时间），而非每 tick 固定一步
            Some((self.vx * dt_units, self.vy * dt_units))
        } else {
            self.active = false;
            self.vx = 0.0;
            self.vy = 0.0;
            None
        }
    }
}

/// `ManipulationEnded` 的速度单位（px/秒）→ [`Momentum`] 的单位（px/16ms）。
///
/// 操作层按「位移 / 时间」给出 px/秒，而 [`Momentum`] 是按 16ms 基准帧积分的；
/// 不换算的话惯性初速会被放大 62.5 倍（一甩就飞出屏幕）。
const MANIPULATION_VELOCITY_SCALE: f32 = 1000.0 / 16.0;

/// 可复用的惯性状态（框架半）：`ManipulationEnded` 的速度在此转成
/// [`Momentum`]，宿主/应用每帧调用 [`Self::tick`] 得到位移。
///
/// # 边界在哪
///
/// 这里只做**框架能做的**：摩擦积分、静止收敛、速度快照。边界反弹/弹性
/// （overscroll）是 OS / 视图层的事，不在本类型里 —— 框架不知道内容边界。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct InertiaState {
    momentum: Momentum,
    /// 交接瞬间的速度（px/秒），供 `InputState` / 桥回读。
    velocity_x: f32,
    velocity_y: f32,
}

impl InertiaState {
    /// 无惯性。
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// 从 `ManipulationEnded { velocity_x, velocity_y }`（px/秒）建立惯性。
    pub fn from_manipulation_end(velocity_x: f32, velocity_y: f32) -> Self {
        let mut momentum = Momentum::new();
        // 非有限速度由 Momentum::start 拒绝（它自己会 stop），这里不做假数。
        momentum.start(
            velocity_x / MANIPULATION_VELOCITY_SCALE,
            velocity_y / MANIPULATION_VELOCITY_SCALE,
        );
        Self {
            momentum,
            velocity_x,
            velocity_y,
        }
    }

    /// 交接速度（px/秒）。
    #[inline]
    pub fn velocity_x(&self) -> f32 {
        self.velocity_x
    }

    #[inline]
    pub fn velocity_y(&self) -> f32 {
        self.velocity_y
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.momentum.is_active()
    }

    /// 每帧位移（px）。静止 / 非有限 dt ⇒ `None`，空闲零开销。
    #[inline]
    pub fn tick(&mut self, dt_secs: f32) -> Option<(f32, f32)> {
        self.momentum.tick(dt_secs)
    }

    /// 立即停止（用户重新按下 / 窗口失焦）。
    #[inline]
    pub fn stop(&mut self) {
        self.momentum.stop();
    }

    /// 暴露底层动量给需要自行积分的视图层。
    #[inline]
    pub fn momentum(&self) -> &Momentum {
        &self.momentum
    }
}

#[cfg(test)]
#[path = "../../tests/unit/momentum.rs"]
mod tests;

#[cfg(test)]
mod finite_input_regression_tests {
    use super::*;

    #[test]
    fn non_finite_velocity_does_not_start_inertia() {
        for (vx, vy) in [
            (f32::INFINITY, 0.0),
            (f32::NAN, 0.0),
            (0.0, f32::NEG_INFINITY),
        ] {
            let mut m = Momentum::new();
            m.start(vx, vy);
            assert!(!m.is_active(), "非有限速度不得启动惯性");
            assert!(m.tick(1.0 / 60.0).is_none());
        }
    }

    #[test]
    fn non_finite_dt_yields_no_motion_and_keeps_inertia() {
        let mut m = Momentum::new();
        m.start(10.0, 0.0);
        assert!(m.tick(f32::NAN).is_none());
        assert!(m.is_active(), "非法 dt 不应杀掉一次合法手势");
        assert!(m.tick(0.0).is_some(), "下一个合法 dt 必须继续推进");
    }
}
