#![deny(rustdoc::broken_intra_doc_links)]
//! macOS 实现 [`zephyra_platform::Platform`] —— 与 `zephyra-platform-win` /
//! `zephyra-platform-linux` **同级**，三个平台互不认识。
//!
//! # 三条 crate 边界（与另外两个实现逐条相同）
//!
//! 1. **不碰渲染**：`DisplayList` / 交换链 / damage 一个都不管，那是宿主的事；
//! 2. **不决定 UI**：深浅色、圆角由应用给，能力层只回答「能不能」；
//! 3. **不引控件层**：只依赖 `zephyra-platform`。
//!
//! # 与 Windows 实现的**真实差别**，以及为什么能力位大半是 `false`
//!
//! | 能力 | Windows | macOS | 原因 |
//! |---|---|---|---|
//! | 暗色（**按窗口**） | DWM 属性 | ❌ | AppKit 的 `NSAppearance` 是**进程/视图级**的，不是按窗口句柄可移植设置的 `DWM` 式属性；std 更没有对应接口 |
//! | 圆角（按窗口） | `DWMWCP_*` | ❌ | 圆角由 `CALayer.cornerRadius` / CSD 决定，没有「按原生窗口句柄请求圆角」的可移植 API |
//! | 标题栏 / 边框配色 | DWM 属性 | ❌ | 需 AppKit / CSD 自绘，没有 std 层的逐窗口入口 |
//! | **查**系统深浅色 | 注册表 | ✅ | `defaults read -g AppleInterfaceStyle` == `Dark` |
//! | **查**语言偏好 | `GetUserPreferredUILanguages` | ✅ | `defaults read -g AppleLanguages`（有序 plist 数组）|
//!
//! 「按请求设置」这一列在 macOS 上全是 `false`，而「查询」两列都是 `true`。
//! 这不是偷懒，是本层契约写明的形状：**能力位缺失必须是降级，不能是报错**
//! （见 `zephyra-platform` 的模块文档）。应用该做的是「界面退回实色 / 自绘
//! 标题栏」，而那正是本 crate 返回 `false` 时它拿到的答案。
//!
//! # 暗色 / 圆角以后往哪接（本 crate 故意不做）
//!
//! macOS 上想要逐窗口的暗色标题栏与圆角，正确路线是宿主走 **CSD +
//! AppKit**：`NSWindow.titleBarStyle`、`NSAppearance`、`contentView.layer.cornerRadius`
//! 等都在 `zephyra-winit` / 宿主层，而不在这条只回答「平台支持什么」的能力层。
//! 本 crate 不引 `objc` / `cocoa` 之类重型依赖，也不做 FFI —— 保持与 Linux 实现
//! 同样的「纯 std」形状。
//!
//! # 提问方式：只用 `std`，不引依赖
//!
//! - 版本：`sw_vers -productVersion`（解析 `major.minor.patch`），失败 → `None`；
//! - 深浅色：`defaults read -g AppleInterfaceStyle`，`Dark` → 深色，其它/失败 → `None`；
//! - 语言：`defaults read -g AppleLanguages` 的 plist 数组，退化到 `LC_ALL` → `LANG`。
//!
//! 拉 `sw_vers` / `defaults` 都是**子进程**，所以结果**只在首次查询后缓存**
//! （[`current`] 的单例里）。这是刻意的：主题与语言在进程存活期间不会变，而每帧
//! 拉一次子进程会把「问一次事实」变成「每帧 fork 一次」。
//!
//! # 跨平台编译
//!
//! 子进程调用被 `cfg(target_os = "macos")` 框住；上面这些**解析函数**是纯 std，
//! 因此在 Windows 宿主上也能 `cargo test -p zephyra-platform-macos` 验证解析规则。
//! 运行时语义则需 macOS 机器验证。

#![deny(missing_debug_implementations)]

mod macos;

pub use macos::Macos;

/// 取 [`Macos`] 单例。
///
/// 与 `zephyra_platform_win::current()` / `zephyra_platform_linux::current()`
/// 同一形状：返回 `&'static dyn Platform`，应用因此**只调 trait 方法**，
/// 不需要知道底下是哪个平台。
///
/// # 为什么内部是 `OnceLock` 而这里能返回 `&'static`
///
/// 探测（拉 `sw_vers` / `defaults`）不是 `const` 能做的事，所以单例用 `OnceLock`
/// 懒初始化，取出来的引用天然是 `&'static`（内容永不释放）。每次 `current()`
/// 重拉一遍子进程、或用 `Box::leak` 每次泄漏一份，都是把代价放在一个**会被反复
/// 调用**的位置 —— 详见 [`Macos::new`] 的说明。
pub fn current() -> &'static dyn zephyra_platform::Platform {
    macos::current()
}

#[cfg(test)]
#[path = "tests/lib_tests.rs"]
mod tests;
