//! 拖动窗口边时的**逐帧跟随** —— 在窗口过程里同步处理 `WM_SIZE`。
//!
//! # 要解决的问题（以及官方怎么做的）
//!
//! 拖动窗口边框时，Windows 在 `DefWindowProc(WM_NCLBUTTONDOWN)` 内部跑一个
//! **模态循环**。该模态循环**会**把 `WM_SIZE` 派发到我们的窗口过程，但 winit 的
//! 主循环此时被阻塞在 `DefWindowProc` 里面，于是 winit 的 `WndProc` 只是
//! `userdata.send_event(Resized(..))` **入队**（winit-0.30.13
//! `platform_impl/windows/event_loop.rs:1397-1418`），主循环取不出来 ——
//! **拖完才重绘**。
//!
//! 参照 XAML：`E:\microsoft-ui-xaml` **不**解决这个问题，也没有任何定时器。
//! 它的 `WM_ENTERSIZEMOVE`/`WM_EXITSIZEMOVE` 处理器只有 10 行
//! （`dxaml/xcp/dxaml/lib/DesktopWindowImpl.cpp:1403-1411`），只置一个
//! `m_inSizeMove` 来**抑制**一次记账写；全仓零 `WM_NCLBUTTONDOWN`、零
//! `WM_SIZING`、零 `DeferWindowPos`。它把 resize 转成**一次帧请求**
//! （`dxaml/xcp/host/win/browserdesktop/WinBrowserHost.cpp:1547`），
//! 而帧请求靠应用的消息泵投递。
//!
//! XAML 真正**同步**处理尺寸的地方是窗口过程里的链条：
//! `WM_SIZE` → `CWindowChrome::UpdateContainerSize` →
//! `UpdateBridgeWindowSizePosition` → `::SetWindowPos`
//! （`dxaml/xcp/components/WindowChrome/CWindowChrome.cpp:338-343, 388`）。
//! **本模块照的就是这一条**：在窗口过程里收到 `WM_SIZE` 就同步把渲染做掉。
//!
//! # 为什么不用定时器（官方明确反对的那条路）
//!
//! 直觉方案是「`WM_ENTERSIZEMOVE` 起一个 16 ms 定时器，`WM_TIMER` 里重绘」。
//! 本模块**不**这么做，理由来自官方代码里的两条硬证据：
//!
//! 1. XAML 侧**零** resize 定时器（`SetTimer` 只出现在 TSF 文本服务、`TimelineTimer`、
//!    `FlipView`、`CTimer`），所以那条路没有官方先例可抄；
//! 2. 更要紧：XAML 对「渲染过程中意外泵消息」是 **fail-fast** 的 ——
//!    `dxaml/xcp/core/dll/xcpcore.cpp:6338-6345` 的 `m_pDrawReentrancyCheck`
//!    注释原文是「防止渲染循环里不小心泵了消息、导致又一次 paint 进来而弄坏状态」。
//!    定时器方案恰恰是在拖动期间**反复**进入渲染，等于主动制造它最怕的重入。
//!
//! 同步处理 `WM_SIZE` 没有这个问题：它不泵消息，只是在模态循环把消息交给我们时
//! 把该画的画掉。
//!
//! # 为什么不用 `WM_NCLBUTTONDOWN` 自己写 sizing 循环
//!
//! 那要重写 Windows 的拖动逻辑（吸边、网格、CJK 双击最大化、无障碍…），
//! 而且官方**完全不这么做**。本模块只在窗口过程里加一层，别的都转给原过程。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, SetWindowLongPtrW, GWLP_WNDPROC, WNDPROC,
};

/// 渲染回调。
///
/// # 契约（违反会怎样）
///
/// - **必须**是同步、不泵消息的：它在窗口过程里被调用，期间不能
///   `PeekMessage`/`GetMessage`。理由见模块文档里 XAML 的 fail-fast 那条。
/// - **必须**容忍"没画成"：宿主在设备丢失、窗口最小化时可以不画，返回 `false`。
/// - **不得**重入：实现里要能挡住"渲染中又来一个 `WM_SIZE`"。
pub type RenderHook = std::sync::Arc<dyn Fn() -> bool + Send + Sync + 'static>;

/// 一个窗口的钩子条目。
///
/// `in_hook` 是**每窗口**的重入标记。进程级单标记在多窗口下是错的：窗口 A 的
/// 渲染期间窗口 B 的 `WM_SIZE` 会被当成 A 的重入而丢掉，B 就停在旧尺寸上。
struct HookEntry {
    hook: RenderHook,
    /// 这个窗口的回调正在执行。
    in_hook: bool,
}

/// 按 HWND 存的钩子表。
///
/// # 为什么从进程级单例改成表
///
/// 原实现只有 `static HOOK: Mutex<Option<RenderHook>>`，注释里写着"真要支持多窗口，
/// 得改成 `HashMap<isize, ...>`"。多窗口不是可选项之后，那个前提就成立了：
/// 两个窗口同时拖动时，后装的钩子会把先装的顶掉，症状是**一个窗口拖边时画面
/// 不跟手**，而另一个完全正常 —— 看起来像那个窗口的交换链坏了。
///
/// 窗口数量是个位数，线性查表比哈希更省（也不必处理 `HashMap` 的 const 初始化）。
static HOOKS: Mutex<Vec<(isize, HookEntry)>> = Mutex::new(Vec::new());
/// `WM_SIZE` 被处理的次数。只给 trace 与门禁用。
static WM_SIZE_SEEN: AtomicU64 = AtomicU64::new(0);
/// 被跳过的次数（回调正在渲染中）。用来发现"回调重入"。
static WM_SIZE_SKIPPED: AtomicU64 = AtomicU64::new(0);

/// 给某个窗口安装渲染回调。
///
/// 二次安装会替换该窗口的旧钩子 —— 顺序只要求在第一次 `WM_SIZE` 之前。
pub fn set_render_hook(hwnd: isize, hook: RenderHook) {
    let mut table = HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    match table.iter_mut().find(|(k, _)| *k == hwnd) {
        Some((_, entry)) => {
            entry.hook = hook;
        }
        None => table.push((
            hwnd,
            HookEntry {
                hook,
                in_hook: false,
            },
        )),
    }
}

/// 摘掉某个窗口的渲染回调。
///
/// 必须与 [`restore`] 一起在窗口销毁前调用：钩子闭包通常持有指向宿主的裸指针，
/// 窗口没了还留着它，下一次 `WM_SIZE` 就是 use-after-free。
pub fn remove_render_hook(hwnd: isize) {
    let mut table = HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    table.retain(|(k, _)| *k != hwnd);
}

/// `WM_SIZE` 处理次数（trace / 门禁）。
pub fn wm_size_count() -> u64 {
    WM_SIZE_SEEN.load(Ordering::Relaxed)
}

/// 因重入被跳过的次数。
pub fn wm_size_skipped() -> u64 {
    WM_SIZE_SKIPPED.load(Ordering::Relaxed)
}

/// 我们的窗口过程。
///
/// unsafe extern "system" fn（窗口过程必须是这个 ABI）。
///
/// # SAFETY
///
/// 由 [`install`] 把它设到窗口上，且由 [`restore`] 在销毁前摘掉。
/// 除了 `WM_SIZE` 之外一律转给原过程，所以原过程的返回值语义不变。
unsafe extern "system" fn live_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_SIZE {
        WM_SIZE_SEEN.fetch_add(1, Ordering::Relaxed);
        // 拖动期间模态循环会把一串 `WM_SIZE` 依次交给这里，所以这一段是**热路径**。
        // 先同步画一帧（本模块存在的理由），再**必须**把消息转给原过程：
        // winit 的 `WndProc` 正是在这条转发里更新 `inner_size` 的。吞掉它的
        // 后果是画面跟手了、但 winit 记着的尺寸还是旧的 —— 布局、交换链、
        // `HostWindow::client_size()` 全停在拖动前的尺寸上。
        render_once(hwnd.0 as isize);
        return CallWindowProcW(previous_proc(hwnd), hwnd, msg, wparam, lparam);
    }
    // CallWindowProcW 的第一个参数是 Option<WNDPROC>：传 None 时它内部
    // 直接走 DefWindowProcW，所以下面**不需要**自己再分支一次。
    CallWindowProcW(previous_proc(hwnd), hwnd, msg, wparam, lparam)
}

/// `in_hook` 的 RAII 复位器。
///
/// 正常返回与 **panic unwind** 都会复位：早先写成 `let _ = hook();` 再手动清，
/// 回调一 panic，标志就永远留在 `true` —— 之后该窗口的每一个 `WM_SIZE` 都被
/// 当成「重入」无声跳过，画面冻在旧尺寸上，而日志里一个错都没有。
struct InHookGuard(isize);

impl Drop for InHookGuard {
    fn drop(&mut self) {
        if let Some((_, entry)) = HOOKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter_mut()
            .find(|(k, _)| *k == self.0)
        {
            entry.in_hook = false;
        }
    }
}

/// 调一次 `hwnd` 的渲染回调，跳过该窗口的重入。
///
/// # 重入从哪来
///
/// `WM_SIZE` 到达时如果上一次渲染还没结束（例如 GPU 提交里触发了同步等待，
/// 又来了一个 `WM_SIZE`），就会重入。用**每窗口**一个标记挡住 —— 那不是理论问题，
/// `present()` 里若有同步点就会发生。用全局标记会顺带挡掉别的窗口，那是错的。
fn render_once(hwnd: isize) {
    // 先取回调并把 `in_hook` 置位；克隆一个 Arc 再放锁 —— 回调里要拿宿主的锁，
    // 持着 HOOKS 的锁去调就是锁序倒置。
    let hook = {
        let mut table = HOOKS.lock().unwrap_or_else(|e| e.into_inner());
        let Some((_, entry)) = table.iter_mut().find(|(k, _)| *k == hwnd) else {
            return;
        };
        if entry.in_hook {
            WM_SIZE_SKIPPED.fetch_add(1, Ordering::Relaxed);
            return;
        }
        entry.in_hook = true;
        entry.hook.clone()
    };
    // 守卫先建好：panic 发生在 `hook()` 里面时它也会跑，标志不会卡死。
    let _guard = InHookGuard(hwnd);
    // `extern "system"` 的窗口过程**绝不能**让 panic 穿出去（跨 FFI unwind 是
    // UB / abort）。`Arc<dyn Fn>` 本身不保证 `UnwindSafe`，所以显式断言一次：
    // 回调是无共享可变状态的渲染闭包，panic 只会带着栈帧退出。
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook()));
}

/// 每个窗口的原过程。
///
/// # 为什么不是 `SetWindowLongPtrW(GWL_USERDATA)`
///
/// `GWL_USERDATA` 已经被 winit 用着（它把 `WindowData` 挂在那儿，见
/// winit `event_loop.rs` 的 `WM_NCCREATE`），抢它会直接把 winit 的状态踩坏。
///
/// 窗口过程必须从任意线程被调用（模态循环在 UI 线程，但 WM_SIZE 派发也在 UI 线程），
/// 而"当前挂着的原过程"是**每窗口**的。这里用一张表按 hwnd 查。
/// 每窗口的原窗口过程。**直接存 `WNDPROC`** 而不是 `isize`。
///
/// 存 `isize` 再转回来会得到 `Option<WNDPROC>` = `Option<Option<fn>>`，
/// 与返回类型差一层 —— 那种"套娃"要么加 `.flatten()` 糊过去，要么就是把
/// `WNDPROC` 本来就是 `Option<fn ptr_of>` 这件事忘掉。直接存最省事。
static PREV: Mutex<Vec<(isize, WNDPROC)>> = Mutex::new(Vec::new());

fn previous_proc(hwnd: HWND) -> WNDPROC {
    let key = hwnd.0 as isize;
    let table = PREV.lock().unwrap_or_else(|e| e.into_inner());
    table
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| *v)
        .unwrap_or(None)
}

/// 把窗口挂上我们的窗口过程。
///
/// # 失败怎么办
///
/// `SetWindowLongPtrW` 返回 0 既可能是"成功且原过程就是 0"，也可能是失败。
/// 判据用 `GetLastError`：文档说成功时它**不**被重置，所以要先清再调。
pub fn install(hwnd: isize) -> Result<(), LiveResizeError> {
    let h = HWND(hwnd as *mut std::ffi::c_void);
    // SAFETY：`hwnd` 由调用方保证是一个活着的窗口句柄。
    unsafe {
        windows::Win32::Foundation::SetLastError(windows::Win32::Foundation::WIN32_ERROR(0));
        let prev = SetWindowLongPtrW(h, GWLP_WNDPROC, live_proc as *const () as isize);
        if prev == 0 {
            let err = windows::Win32::Foundation::GetLastError();
            if err.0 != 0 {
                return Err(LiveResizeError::SetWindowLong(err.0));
            }
        }
        // `isize -> fn ptr_of` 不是"非原始类型转换"，Rust 不允许 `as`。
        //
        // SAFETY：上面那个 `SetWindowLongPtrW` 的返回值按文档就是窗口过程地址，
        // 而 `WNDPROC` 正是 `Option<fn ptr_of>`。
        let prev = std::mem::transmute::<isize, WNDPROC>(prev);
        let mut table = PREV.lock().unwrap_or_else(|e| e.into_inner());
        table.retain(|(k, _)| *k != hwnd);
        table.push((hwnd, prev));
    }
    Ok(())
}

/// 摘掉窗口过程（窗口销毁前调用）。
///
/// 同时摘掉该窗口的渲染回调：钩子闭包通常持有指向宿主的裸指针，窗口没了还留着
/// 它，下一次 `WM_SIZE` 就是 use-after-free。
pub fn restore(hwnd: isize) {
    remove_render_hook(hwnd);
    let prev = {
        let mut table = PREV.lock().unwrap_or_else(|e| e.into_inner());
        table
            .iter()
            .position(|(k, _)| *k == hwnd)
            .map(|i| table.remove(i).1)
    };
    if let Some(p) = prev {
        if p.is_some() {
            let h = HWND(hwnd as *mut std::ffi::c_void);
            // SAFETY：`p` 是 `install` 时记下的原过程。
            unsafe {
                let raw = std::mem::transmute::<WNDPROC, isize>(p);
                SetWindowLongPtrW(h, GWLP_WNDPROC, raw);
            }
        }
    }
}

use windows::Win32::UI::WindowsAndMessaging::WM_SIZE;

/// 安装失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveResizeError {
    /// `SetWindowLongPtrW(GWLP_WNDPROC)` 失败，携带 `GetLastError` 的值。
    SetWindowLong(u32),
}

impl std::fmt::Display for LiveResizeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LiveResizeError::SetWindowLong(e) => {
                write!(f, "SetWindowLongPtrW(GWLP_WNDPROC) 失败，GetLastError={e}")
            }
        }
    }
}

impl std::error::Error for LiveResizeError {}

#[cfg(test)]
#[path = "tests/live_resize_tests.rs"]
mod tests;
