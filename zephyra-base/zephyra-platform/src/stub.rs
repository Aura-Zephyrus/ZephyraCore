//! 空实现：**没有专属实现的目标上的兜底**（以及测试里的可预测实现）。
//!
//! Windows / Linux / macOS 分别有 `zephyra_platform_win` /
//! `zephyra_platform_linux` / `zephyra_platform_macos`，[`crate::current`]
//! 会按 `target_os` 分派到它们（Windows 由 win crate 自己的 `current()` 提供）。
//! 只有其它目标才落到这里。本模块是**公开 API**，不随分派移除。
//!
//! Linux 早期确实以这里为接入点；如今真实实现独立成 crate，源码在 Linux 目标下
//! 由 `#[path]` 编进 `zephyra-platform`（见 crate 根文档）。这里保留全 `false`
//! 的诚实降级语义：能力位缺失不是错误。
//!
//! # 为什么这里返回 `false` 而不是 `todo!()`
//!
//! `todo!()` 会让任何跑到这里的测试直接 panic，而"平台不支持"是**正常运行路径**
//! —— Linux 上没有 DWM 是常态。把它做成 panic，等于逼着上层到处写
//! `cfg` 绕过抽象，而那正是本层要消灭的东西。

use crate::{ApplyOutcome, Capabilities, Platform, ThemePreference, WindowChrome, WindowHandle};

/// 空实现。
#[derive(Debug, Clone, Copy, Default)]
pub struct Stub;

impl Platform for Stub {
    fn name(&self) -> &'static str {
        "stub"
    }

    fn version(&self) -> Option<(u32, u32, u32)> {
        // 拿不到就报"拿不到"。**不返回 `(0,0,0)`** —— 那是个看起来合法的版本号，
        // 而"版本未知"与"版本是 0"在能力判定上的差别很大：0 会让所有
        // `build >= 22000` 的门槛判定为 false（保守、正确），
        // 但会让调用方以为"探测成功且版本很低"。
        None
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::none()
    }

    fn system_theme(&self) -> Option<ThemePreference> {
        None
    }

    fn system_languages(&self) -> Vec<String> {
        // 空表 = 读不到。上层据此回落默认语言，而不是把界面钉在某一门语言上。
        Vec::new()
    }

    fn apply_window_chrome(&self, window: WindowHandle, chrome: WindowChrome) -> ApplyOutcome {
        // 不支持就是不支持；**不读 window、不写 window**，连句柄都不碰。
        // （万一将来有人把 stub 接到 Windows 上，至少不会碰 0 号地址。）
        let _ = (window, chrome);
        ApplyOutcome {
            dark: false,
            corner: false,
            caption_color: false,
            border_color: false,
        }
    }
}

static STUB: Stub = Stub;

/// 取 [`Stub`] 单例。
///
/// # 为什么是 `static` 而不是 `Box::leak`
///
/// `Box::leak` 每次调用泄漏一份 —— 而 `current()` 会被热路径（每帧问能力）
/// 调用，那是最糟的泄漏位置。
pub fn platform() -> &'static dyn Platform {
    &STUB
}
