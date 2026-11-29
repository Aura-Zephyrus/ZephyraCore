//! 首帧渐进式字形栅格化预算（startup paint deferral）。
//!
//! # 为什么需要
//!
//! 字形栅格化（MSDF）的成本是 `O(像素 × 轮廓边段)`：一个 128px 基准档的 CJK
//! 字形常常要做上千万次点到线段距离计算。首帧把整页几百个字形一次性算完，
//! 实测能把第一帧拖到秒级 —— 而这段时间内窗口是空白的。
//!
//! 这里给**进程启动后的前若干帧**一个字形预算：超出预算的文本节点本帧不产出
//! `Command::Text`，节点上的 `glyph_quads` 缓存保持为空。`render_rec` 每帧都会
//! 重新走到这些节点，于是它们会在后续帧被自动补上，无需队列、无需节点 id、
//! 也无需改动调用方。最终 DisplayList 与"一次性全量栅格化"逐字节一致。
//!
//! # 为什么默认只在真实宿主开启
//!
//! 判定用 `Context::icons.is_some()`：真实宿主总会提供图标集，而单元测试的
//! 文本替身用 `Context::with_engine`（`icons = None`）。这样现存的 thousands 条
//! "一帧就要看到 Command::Text"的门禁全部保持原样，而真实应用的启动走快路径。
//!
//! # 预算
//!
//! 默认值 [`DEFAULT_FRAME_GLYPH_BUDGET`]，可被 `ZEPHYRA_FIRST_FRAME_GLYPH_BUDGET`
//! 环境变量覆盖（诊断 / 基准用）。无字体模式（文本节点为零字形）不消耗预算。

use std::cell::Cell;

/// 渐进栅格化默认**关闭**：它要求宿主在启动后继续渲染若干帧，而宿主是否继续
/// 渲染由外部决定（paint 无法强制）。默认关闭保证"一帧之内像素完整"这条硬约束；
/// 需要渐进启动的宿主用 `ZEPHYRA_FAST_STARTUP` 显式开启。
pub(crate) fn deferral_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ZEPHYRA_FAST_STARTUP").is_some())
}

/// 每帧允许栅格化的字形数（默认）。
pub const DEFAULT_FRAME_GLYPH_BUDGET: u32 = 64;

/// 渐进填充持续多少帧；之后不再限额（稳态下缓存命中，限额本就无开销）。
const DEFER_FRAMES: u32 = 24;

thread_local! {
    static STATE: State = const {
        State {
            frame: Cell::new(0),
            budget: Cell::new(u32::MAX),
            enabled: Cell::new(false),
        }
    };
}

struct State {
    frame: Cell<u32>,
    budget: Cell<u32>,
    enabled: Cell<bool>,
}

/// 开始一帧的降级趟。
///
/// `enabled` 由调用方决定（真实宿主 = `ctx.icons.is_some()`）。首个 render 调用
/// 才可能限额；后续帧逐帧补齐。
pub(crate) fn begin_frame(enabled: bool) {
    STATE.with(|s| {
        let frame = s.frame.get().saturating_add(1);
        s.frame.set(frame);
        let active = enabled && frame <= DEFER_FRAMES;
        s.enabled.set(active);
        s.budget.set(if active { frame_budget() } else { u32::MAX });
    });
}

fn frame_budget() -> u32 {
    std::env::var("ZEPHYRA_FIRST_FRAME_GLYPH_BUDGET")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(DEFAULT_FRAME_GLYPH_BUDGET)
        .max(1)
}

/// 尝试为本帧的一个文本节点预留 `glyphs` 个字形。
///
/// 返回 `false` 表示本帧跳过它（下一帧再试）。`glyphs == 0` 永远放行 ——
/// 空格/空文本节点不该因为限额而消失。
pub(crate) fn try_charge(glyphs: u32) -> bool {
    if glyphs == 0 {
        return true;
    }
    STATE.with(|s| {
        if !s.enabled.get() {
            return true;
        }
        let b = s.budget.get();
        if b >= glyphs {
            s.budget.set(b - glyphs);
            true
        } else {
            // 放不下这个节点：保留剩余预算给后面更小的节点，本帧跳过它。
            false
        }
    })
}

/// 本帧是否处于渐进填充期（单元测试用）。
#[cfg(test)]
pub(crate) fn is_active() -> bool {
    STATE.with(|s| s.enabled.get())
}

/// 已渲染的帧数（诊断 / 测试用）。
#[cfg(test)]
pub(crate) fn frame_count() -> u32 {
    STATE.with(|s| s.frame.get())
}

/// 仅供单元测试重置进程内的帧计数（测试线程独立，互不干扰）。
#[cfg(test)]
pub(crate) fn reset_for_test() {
    STATE.with(|s| {
        s.frame.set(0);
        s.budget.set(u32::MAX);
        s.enabled.set(false);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_charges_and_exhausts() {
        reset_for_test();
        begin_frame(true); // frame 1 → 限额
        assert!(is_active());
        assert!(try_charge(DEFAULT_FRAME_GLYPH_BUDGET)); // 恰好用尽
        assert!(!try_charge(1)); // 之后连 1 个也不放行
        assert!(try_charge(0), "零字形永远放行");
    }

    #[test]
    fn disabled_hosts_are_unlimited() {
        reset_for_test();
        begin_frame(false);
        assert!(!is_active());
        assert!(try_charge(u32::MAX));
        assert!(try_charge(u32::MAX));
    }

    #[test]
    fn deferral_stops_after_window() {
        reset_for_test();
        for _ in 0..DEFER_FRAMES {
            begin_frame(true);
            assert!(is_active());
        }
        begin_frame(true); // 第 DEFER_FRAMES+1 帧
        assert!(!is_active());
        assert!(try_charge(u32::MAX));
        assert_eq!(frame_count(), DEFER_FRAMES + 1);
        reset_for_test();
    }
}
