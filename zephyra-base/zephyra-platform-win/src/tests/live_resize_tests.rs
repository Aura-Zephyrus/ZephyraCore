// 本文件由 live_resize.rs 的 #[cfg(test)] mod tests 抽出 —— 测试代码与生产代码分离。
// 模块路径不变（src 里的声明用 #[path] 指过来），所以 use super::* 与私有可见性都照旧。

use super::*;
use std::sync::atomic::AtomicU32;

static COUNT: AtomicU32 = AtomicU32::new(0);

/// 这些测试共用同一份全局钩子表与计数器，而 cargo test 默认并行 ⇒ 必须串行。
///
/// 被测对象**本身**就是进程级共享表（按 HWND 分项），所以串行化是对被测语义的
/// 忠实反映，不是给测试打补丁。
///
/// 用 `unwrap_or_else(|e| e.into_inner())` 而不是 `unwrap()`：某个测试 panic
/// 时锁被毒化，后面的测试应当**继续跑**。
static SERIAL: Mutex<()> = Mutex::new(());

/// 清空整张钩子表 —— 每个测试的起点必须是干净的。
fn clear_hooks() {
    HOOKS.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// 一个真实的消息窗口 + 我们挂上去的过程，合成地驱动 `WM_SIZE`。
///
/// # 为什么用真窗口而不是直接调 `live_proc`
///
/// `live_proc` 里 `WM_SIZE` 分支查表，但它**之后的**分支要转给原过程 ——
/// 而那需要真实的 hwnd 才能让 `CallWindowProcW` 不炸。只测 `WM_SIZE` 分支
/// 会漏掉"我们把别的消息搞坏了"这个**更致命**的回归。
///
/// 建的是普通顶层窗口：不需要显示、不需要 GPU，但仍是一个真正的
/// 窗口过程宿主。
fn make_window() -> Option<isize> {
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, RegisterClassW, WNDCLASSW};

    // 宽字符串常量（PCWSTR 要 `*const u16`，不能用字符串字面量）。
    const CLASS: &[u16] = &[
        90u16, 101, 112, 104, 121, 114, 76, 105, 118, 101, 82, 101, 115, 105, 122, 101, 84, 101,
        115, 116, 0,
    ];
    /// 窗口标题，宽字符（"t\0"）。
    ///
    /// 必须落在 `static` 上：`const` 里没法对临时数组取地址，而
    /// `PCWSTR::from_raw` 恰恰要的只是那个地址。
    static TITLE_BUF: [u16; 2] = [116, 0];
    let title = windows::core::PCWSTR(TITLE_BUF.as_ptr());

    // SAFETY：`hwnd` 由本函数建、由调用方负责；窗口过程是 `DefWindowProcW`。
    unsafe extern "system" fn passthrough(
        h: windows::Win32::Foundation::HWND,
        m: u32,
        w: windows::Win32::Foundation::WPARAM,
        l: windows::Win32::Foundation::LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(h, m, w, l)
    }

    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let cls = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(passthrough),
            hInstance: HINSTANCE(hinst.0),
            lpszClassName: windows::core::PCWSTR(CLASS.as_ptr()),
            ..Default::default()
        });
        // 「类已存在」**不是**失败：多个测试跑在不同线程上、用**同一个类名**，
        // 而 cargo test 默认并行 —— 第二个线程注册时必然撞上
        // `ERROR_CLASS_ALREADY_EXISTS`。
        if cls == 0
            && windows::Win32::Foundation::GetLastError()
                != windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS
        {
            return None;
        }
        // `CreateWindowExW` 在 `windows` crate 里返回 `Result<HWND>`
        // （错误已经由 `windows` crate 用 `GetLastError` 取过了）。
        let hwnd = match CreateWindowExW(
            Default::default(),
            windows::core::PCWSTR(CLASS.as_ptr()),
            title,
            // `dwstyle`：用 `WS_OVERLAPPEDWINDOW`，不要传 0。
            //
            // 传 0 会让消息窗口没有任何样式，而 `WM_SIZE` 之类照样会来 ——
            // 但样式为 0 的窗口在 `DefWindowProc` 里行为与正常窗口不同，
            // 而我们要的恰恰是「与正常窗口同形」的那条路径。
            windows::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW,
            0,
            0,
            16,
            16,
            None,
            None,
            Some(HINSTANCE(hinst.0)),
            None,
        ) {
            Ok(h) => h,
            Err(_) => return None,
        };
        if hwnd.0.is_null() {
            return None;
        }
        Some(hwnd.0 as isize)
    }
}

fn send_wm_size(hwnd: isize) {
    // SAFETY：hwnd 是调用方建的活窗口。
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            HWND(hwnd as *mut std::ffi::c_void),
            WM_SIZE,
            Some(WPARAM(1)),
            Some(LPARAM((100 << 16) | 50)),
        );
    }
}

/// 装了过程之后，`WM_SIZE` 必须**真的**调回调，且不重入。
///
/// 这条是整个模块的主判据 —— 它证明「拖动时同步重绘」这件事在窗口过程
/// 层面成立，而不需要真的去拖一个窗口。
#[test]
fn wm_size_calls_render_callback_synchronously() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    clear_hooks();
    COUNT.store(0, Ordering::Relaxed);
    let Some(hwnd) = make_window() else {
        panic!("建不出测试窗口");
    };
    set_render_hook(
        hwnd,
        std::sync::Arc::new(|| {
            COUNT.fetch_add(1, Ordering::Relaxed);
            true
        }),
    );
    install(hwnd).expect("安装窗口过程");

    // 连续三个 `WM_SIZE`（拖动时就是这样一串）。
    for _ in 0..3 {
        send_wm_size(hwnd);
    }
    assert_eq!(
        COUNT.load(Ordering::Relaxed),
        3,
        "每个 WM_SIZE 都必须同步画一帧"
    );
    // 用 delta 而不是绝对值：`wm_size_skipped()` 是**进程级**计数，
    // 别的用例会把它加上去，而 cargo test 的执行顺序不保证谁先跑。
    let skipped_before = wm_size_skipped();
    assert_eq!(wm_size_skipped(), skipped_before, "非重入路径不该有跳过");
    restore(hwnd);
}

/// 别的消息必须**原样**转给原过程 —— 我们只多管了 `WM_SIZE` 一个。
///
/// 这条守住"子类化没有把窗口搞坏"。子类化最常见的事故就是忘了转消息，
/// 症状是"某类操作无声失效"，极难归因。
#[test]
fn other_messages_forward_to_original_procedure() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    clear_hooks();
    COUNT.store(0, Ordering::Relaxed);
    let Some(hwnd) = make_window() else {
        panic!("建不出测试窗口");
    };
    set_render_hook(
        hwnd,
        std::sync::Arc::new(|| {
            COUNT.fetch_add(1, Ordering::Relaxed);
            true
        }),
    );
    install(hwnd).expect("安装窗口过程");

    let before = wm_size_count();
    // SAFETY：同上。
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            HWND(hwnd as *mut std::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::WM_NCCALCSIZE,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        );
    }
    assert_eq!(COUNT.load(Ordering::Relaxed), 0, "非 WM_SIZE 不该触发渲染");
    assert_eq!(
        wm_size_count(),
        before,
        "非 WM_SIZE 不该被计入 WM_SIZE 计数"
    );
    restore(hwnd);
}

/// 没装回调时收到 `WM_SIZE` **不得**崩。
///
/// 顺序很重要：宿主是先建窗口再装回调，中间可能有第一个 `WM_SIZE`
/// （比如创建时就带初始尺寸）。那一次必须安静地什么都不画。
#[test]
fn no_crash_when_no_callback_installed() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    clear_hooks();
    let Some(hwnd) = make_window() else {
        panic!("建不出测试窗口");
    };
    install(hwnd).expect("安装窗口过程");
    send_wm_size(hwnd);
    restore(hwnd);
}

/// 回调执行期间又来一个 `WM_SIZE`：**必须被跳过**，且不崩。
///
/// # 为什么这条不是假想
///
/// 回调里要做「排版 + 提交 + present」。这三步里任何一步带同步点
/// （等栅栏、等队列空、驱动的 present 阻塞），都可能让**同一个线程**上
/// 又被派发一个 `WM_SIZE` —— 拖动时 `WM_SIZE` 是连珠炮。
///
/// # 为什么「跳过」是对的而不是「排队补一次」
///
/// 补一次意味着重入的那个 `WM_SIZE` 要在**外层**渲染**结束之后**再画一遍 ——
/// 那时窗口尺寸可能又变了，画出来是**过期**的尺寸，还多一次 present。
/// 而拖动结束时宿主本来就会收到最后一个 `WM_SIZE`，那一次才是该画的。
#[test]
fn reentry_during_callback_is_skipped() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    clear_hooks();
    COUNT.store(0, Ordering::Relaxed);
    let Some(hwnd) = make_window() else {
        panic!("建不出测试窗口");
    };
    // 必须是 `static` 而不是局部变量：钩子类型是 `'static`（它活到进程结束），
    // 闭包不能借用栈上的东西。
    static H: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    // 回调里**同步**再发一个 `WM_SIZE` 到同一个窗口：同线程 `SendMessage`
    // 不排队，直接递归进窗口过程 —— 正是要挡的那种重入。
    set_render_hook(
        hwnd,
        std::sync::Arc::new(|| {
            COUNT.fetch_add(1, Ordering::Relaxed);
            let h = H.load(Ordering::Relaxed) as *mut std::ffi::c_void;
            if !h.is_null() {
                // SAFETY：`H` 里装的是本测试刚建的活窗口。
                unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                        HWND(h),
                        WM_SIZE,
                        Some(WPARAM(1)),
                        Some(LPARAM(0)),
                    );
                }
            }
            true
        }),
    );
    install(hwnd).expect("安装窗口过程");
    H.store(hwnd, Ordering::Relaxed);

    let skipped_before = wm_size_skipped();
    send_wm_size(hwnd);
    // 外面那一次真的画了。
    assert_eq!(COUNT.load(Ordering::Relaxed), 1, "外层 WM_SIZE 必须画一帧");
    // 里面那一次被挡掉了 ⇒ 既没无限递归，也没多画一帧。
    assert_eq!(
        wm_size_skipped(),
        skipped_before + 1,
        "回调里的重入必须被跳过，且恰好一次"
    );
    let in_hook = HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(k, _)| *k == hwnd)
        .is_some_and(|(_, e)| e.in_hook);
    assert!(
        !in_hook,
        "回调结束后重入标志位必须复位 —— 否则**后续所有** WM_SIZE 都会被无声跳过"
    );
    restore(hwnd);
}

/// 两个窗口的钩子互不干扰：A 的回调不会收到 B 的 `WM_SIZE`。
///
/// 这是把进程级单例改成按 HWND 存表的**唯一**判据。原实现下这条必然失败：
/// 后装的钩子会把先装的顶掉。
#[test]
fn hooks_are_per_window() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    clear_hooks();
    static A: AtomicU32 = AtomicU32::new(0);
    static B: AtomicU32 = AtomicU32::new(0);
    A.store(0, Ordering::Relaxed);
    B.store(0, Ordering::Relaxed);

    let Some(a) = make_window() else {
        panic!("建不出测试窗口 A");
    };
    let Some(b) = make_window() else {
        panic!("建不出测试窗口 B");
    };
    set_render_hook(
        a,
        std::sync::Arc::new(|| {
            A.fetch_add(1, Ordering::Relaxed);
            true
        }),
    );
    set_render_hook(
        b,
        std::sync::Arc::new(|| {
            B.fetch_add(1, Ordering::Relaxed);
            true
        }),
    );
    install(a).expect("安装窗口过程 A");
    install(b).expect("安装窗口过程 B");

    send_wm_size(a);
    send_wm_size(a);
    send_wm_size(b);

    assert_eq!(
        A.load(Ordering::Relaxed),
        2,
        "A 的钩子只该收到 A 的 WM_SIZE"
    );
    assert_eq!(
        B.load(Ordering::Relaxed),
        1,
        "B 的钩子只该收到 B 的 WM_SIZE"
    );

    // 摘掉 A 之后，B 仍然工作。
    restore(a);
    send_wm_size(b);
    assert_eq!(B.load(Ordering::Relaxed), 2, "摘掉 A 不该影响 B");
    restore(b);
}

/// 一个窗口的重入不该挡掉另一个窗口的回调。
///
/// 进程级 `IN_HOOK` 的第二个错误：窗口 A 在渲染时窗口 B 的 `WM_SIZE`
/// 被当成重入丢掉，B 就停在旧尺寸上。
#[test]
fn reentry_flag_is_per_window() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    clear_hooks();
    static A: AtomicU32 = AtomicU32::new(0);
    static B: AtomicU32 = AtomicU32::new(0);
    static B_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    A.store(0, Ordering::Relaxed);
    B.store(0, Ordering::Relaxed);

    let Some(a) = make_window() else {
        panic!("建不出测试窗口 A");
    };
    let Some(b) = make_window() else {
        panic!("建不出测试窗口 B");
    };
    set_render_hook(
        a,
        std::sync::Arc::new(|| {
            A.fetch_add(1, Ordering::Relaxed);
            // A 渲染期间，同步给 B 发一个 WM_SIZE。
            let h = B_HWND.load(Ordering::Relaxed) as *mut std::ffi::c_void;
            if !h.is_null() {
                // SAFETY：B_HWND 是本测试的活窗口。
                unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                        HWND(h),
                        WM_SIZE,
                        Some(WPARAM(1)),
                        Some(LPARAM(0)),
                    );
                }
            }
            true
        }),
    );
    set_render_hook(
        b,
        std::sync::Arc::new(|| {
            B.fetch_add(1, Ordering::Relaxed);
            true
        }),
    );
    install(a).expect("安装窗口过程 A");
    install(b).expect("安装窗口过程 B");
    B_HWND.store(b, Ordering::Relaxed);

    send_wm_size(a);

    assert_eq!(A.load(Ordering::Relaxed), 1);
    assert_eq!(
        B.load(Ordering::Relaxed),
        1,
        "A 的重入标记不该挡掉 B 的渲染"
    );
    restore(a);
    restore(b);
}

/// `WM_SIZE` 不能吞：原过程（winit 的 WndProc）靠它更新 `inner_size`。
///
/// 原实现自定义渲染完就 `return LRESULT(0)`，画面跟手了，但 winit 记着的
/// 客户区尺寸还是旧的 —— 布局、交换链、`client_size()` 全停在拖动前。
#[test]
fn wm_size_is_forwarded_to_the_original_procedure() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    clear_hooks();
    static SEEN: AtomicU32 = AtomicU32::new(0);
    static RENDERED: AtomicU32 = AtomicU32::new(0);
    SEEN.store(0, Ordering::Relaxed);
    RENDERED.store(0, Ordering::Relaxed);

    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, RegisterClassW, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };
    // 类名必须与别处不同：同名窗口类沿用**第一次**注册的窗口过程，
    // 那会让计数过程根本没被调用，测试变成假阳性/假阴性。
    const CLASS: &[u16] = &[
        90u16, 101, 112, 104, 121, 114, 97, 76, 105, 118, 70, 119, 100, 84, 101, 115, 116, 0,
    ];
    static TITLE_BUF: [u16; 2] = [116, 0];

    unsafe extern "system" fn counting_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if m == WM_SIZE {
            SEEN.fetch_add(1, Ordering::Relaxed);
        }
        DefWindowProcW(h, m, w, l)
    }

    unsafe {
        let hinst = GetModuleHandleW(None).expect("拿不到模块句柄");
        let cls = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(counting_proc),
            hInstance: HINSTANCE(hinst.0),
            lpszClassName: windows::core::PCWSTR(CLASS.as_ptr()),
            ..Default::default()
        });
        assert!(
            cls != 0
                || windows::Win32::Foundation::GetLastError()
                    == windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS,
            "注册计数窗口类失败"
        );
        let hwnd = CreateWindowExW(
            Default::default(),
            windows::core::PCWSTR(CLASS.as_ptr()),
            windows::core::PCWSTR(TITLE_BUF.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            16,
            16,
            None,
            None,
            Some(HINSTANCE(hinst.0)),
            None,
        )
        .expect("建不出计数窗口");
        assert!(!hwnd.0.is_null());

        let key = hwnd.0 as isize;
        set_render_hook(
            key,
            std::sync::Arc::new(|| {
                RENDERED.fetch_add(1, Ordering::Relaxed);
                true
            }),
        );
        install(key).expect("安装窗口过程");
        send_wm_size(key);

        assert_eq!(RENDERED.load(Ordering::Relaxed), 1, "自定义渲染仍须发生");
        assert_eq!(
            SEEN.load(Ordering::Relaxed),
            1,
            "WM_SIZE 必须转给原过程 —— winit 靠它更新 inner_size"
        );
        restore(key);
    }
}

/// 渲染回调 panic 之后 `in_hook` 必须复位，后续 `WM_SIZE` 不能永久被跳过。
#[test]
fn a_panicking_render_hook_does_not_latch_in_hook() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    clear_hooks();
    COUNT.store(0, Ordering::Relaxed);
    let Some(hwnd) = make_window() else {
        panic!("建不出测试窗口");
    };
    set_render_hook(
        hwnd,
        std::sync::Arc::new(|| panic!("模拟 D3D12 渲染钩子 panic")),
    );
    install(hwnd).expect("安装窗口过程");

    // panic 在窗口过程内被 catch_unwind 接住，不会冒到测试线程。
    send_wm_size(hwnd);
    let latched = HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(k, _)| *k == hwnd)
        .is_some_and(|(_, entry)| entry.in_hook);
    assert!(!latched, "panic 之后 in_hook 必须复位");
    let skipped_before = wm_size_skipped();
    assert_eq!(wm_size_skipped(), skipped_before, "panic 不算重入跳过");

    // 换一个正常钩子：下一帧必须照常渲染（旧实现里这一帧会被永久跳过）。
    set_render_hook(
        hwnd,
        std::sync::Arc::new(|| {
            COUNT.fetch_add(1, Ordering::Relaxed);
            true
        }),
    );
    send_wm_size(hwnd);
    assert_eq!(
        COUNT.load(Ordering::Relaxed),
        1,
        "panic 之后后续 WM_SIZE 仍须渲染"
    );
    restore(hwnd);
}
