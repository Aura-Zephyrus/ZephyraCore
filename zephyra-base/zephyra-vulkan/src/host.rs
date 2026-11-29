//! 窗口 + GPU + 保留树的组合体。对应 Windows 那边 `host.rs` 的角色。
//!
//! # 字段顺序是**硬约束**
//!
//! 窗口**最后**声明，因而**最先**被借用、最晚被析构。winit 的窗口句柄被 surface
//! 与 HostWindow 同时持有，而 surface 的生命周期不能比它所依附的窗口长。

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use ash::vk;
use winit::application::ApplicationHandler;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId};

use zephyra_window::{
    Backend, HostEventOutcome, HostTick, WindowHandle, WindowHost, WindowKey, WindowSpec,
};

use zephyra_core::context::Context;
use zephyra_core::frame::{Damage, FrameCache, FrameOutcome};
use zephyra_core::input::{FocusState, InputRouter, PointerPhase, RoutedEvent, RoutedEvents};
use zephyra_core::node::Node;
use zephyra_core::theme::{Theme, ThemeVariant};

use zephyra_fx::{Frame, InputState, TextEngine, View, WindowLifecycle};

use crate::renderer::{RenderCtx, RenderHook, Renderer};
use crate::surface::{Device, GenerationRetire, Surface, FENCE_WAIT_TIMEOUT_NS};

/// 进程级共享设备。
///
/// # 为什么是 `OnceLock<Arc<Mutex<Device>>>`
///
/// 与 D3D12 的 `SHARED` 同形：instance / 逻辑设备 / 队列是**进程级**资源，
/// 第二个窗口再建一个设备会得到另一套纹理、管线与描述符空间，跨窗口共享就没了。
/// `Device` 只 `Send` 不 `Sync`（`ash` 的句柄里是裸指针），所以外面套 `Mutex`；
/// 事件循环是单线程的，锁的争用只可能来自应用自己另起的 `WindowSet` 线程。
static SHARED_DEVICE: OnceLock<Arc<Mutex<Device>>> = OnceLock::new();

fn shared_device() -> Result<Arc<Mutex<Device>>, crate::surface::SurfaceError> {
    if let Some(existing) = SHARED_DEVICE.get() {
        return Ok(Arc::clone(existing));
    }
    let device = Device::new()?;
    let _ = SHARED_DEVICE.set(Arc::new(Mutex::new(device)));
    // 竞争时 `set` 失败，`get` 拿到的仍是先到者建的那一份 —— 与 D3D12
    // `shared_stack` 同一写法：设备创建本身比竞态窗口贵得多，重复建出来
    // 直接丢弃即可。
    Ok(Arc::clone(
        SHARED_DEVICE.get().expect("刚刚 set 过或别人 set 了"),
    ))
}

fn lock_device(shared: &Arc<Mutex<Device>>) -> MutexGuard<'_, Device> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 用系统默认程序打开外部 URL（超链接的真实功能，View 只发意图）。
fn open_external_url(url: &str) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn();
    }
    #[cfg(not(windows))]
    let _ = url;
}

/// 呈现同步环的容量：轮换的 fence / signal semaphore 数量（WP5）。
///
/// 3 是「在途 1 帧 + 保留 1 帧给 present 引擎消费旧信号量 + 1 帧余量」的最小
/// 安全值。环在窗口创建时**一次性**建好，稳态不再创建 Vulkan 对象。
const PRESENT_IN_FLIGHT_CAP: usize = 3;

/// 一个呈现槽：一枚围栏 + 一枚 signal 信号量 + 一个显式代次令牌。
///
/// `F` / `S` 泛型是为了让同一套逻辑能在 GPU-free 单测里用 `u64` 假句柄驱动；
/// 生产里分别是 `vk::Fence` / `vk::Semaphore`（两者都是 `Copy` 句柄）。
struct PresentSlot<F: Copy, S: Copy> {
    generation: u64,
    fence: F,
    signal_sem: S,
    in_flight: bool,
}

/// 纯逻辑的呈现代次 / 在途槽状态机（WP5 的可测核心）。
///
/// # 不变量
///
/// - `generation` 单调递增（饱和加，不回绕），永远不会把两个提交标成同一代；
/// - `cursor` 轮转选空槽，故 fence / semaphore 对象不会背靠背复用；
/// - `pending` 是**最老**的在途代次（本后端只有一条命令缓冲，故同时在途 ≤ 1）；
/// - retirement 只发生在对该槽 fence 的 `wait_for_fences` 之后，代次令牌显式。
struct PresentRing<F: Copy, S: Copy> {
    next_generation: u64,
    cursor: usize,
    slots: Vec<PresentSlot<F, S>>,
    pending: Option<u64>,
}

impl<F: Copy, S: Copy> PresentRing<F, S> {
    fn new(slots: Vec<(F, S)>) -> Self {
        Self {
            next_generation: 0,
            cursor: 0,
            slots: slots
                .into_iter()
                .map(|(fence, signal_sem)| PresentSlot {
                    generation: 0,
                    fence,
                    signal_sem,
                    in_flight: false,
                })
                .collect(),
            pending: None,
        }
    }

    /// 槽数 = 活着的 fence / semaphore 数，恒等于建环时的容量。
    #[cfg(test)]
    fn len(&self) -> usize {
        self.slots.len()
    }

    /// 最老的在途提交：`(槽下标, 代次)`。首帧为 `None`（快路径，无需等待）。
    fn oldest_in_flight(&self) -> Option<(usize, u64)> {
        let gen = self.pending?;
        let idx = self
            .slots
            .iter()
            .position(|s| s.in_flight && s.generation == gen)?;
        Some((idx, gen))
    }

    fn fence_of(&self, idx: usize) -> F {
        self.slots[idx].fence
    }

    fn signal_sem_of(&self, idx: usize) -> S {
        self.slots[idx].signal_sem
    }

    /// 从 `cursor` 起轮转取一个空槽，分配新的单调代次并标为在途。
    fn begin(&mut self) -> Option<(usize, u64)> {
        let n = self.slots.len();
        if n == 0 {
            return None;
        }
        for step in 0..n {
            let idx = (self.cursor + step) % n;
            if self.slots[idx].in_flight {
                continue;
            }
            self.cursor = (idx + 1) % n;
            let gen = self.next_generation;
            self.next_generation = self.next_generation.saturating_add(1);
            let fence = self.slots[idx].fence;
            let signal_sem = self.slots[idx].signal_sem;
            self.slots[idx] = PresentSlot {
                generation: gen,
                fence,
                signal_sem,
                in_flight: true,
            };
            return Some((idx, gen));
        }
        // 所有槽都在途：环容量不足以容纳本后端的在途上限，属配置错误。
        None
    }

    /// retirement：在调用方已对该槽 fence 完成 `wait_for_fences` 之后才允许调用。
    fn retire(&mut self, gen: u64) -> Option<usize> {
        let idx = self
            .slots
            .iter()
            .position(|s| s.in_flight && s.generation == gen)?;
        self.slots[idx].in_flight = false;
        if self.pending == Some(gen) {
            self.pending = None;
        }
        Some(idx)
    }

    /// 提交成功后把该代次登记为「最老在途」，供下一帧等待。
    fn mark_pending(&mut self, gen: u64) {
        debug_assert!(self
            .slots
            .iter()
            .any(|s| s.in_flight && s.generation == gen));
        self.pending = Some(gen);
    }

    /// 最近一次提交的代次。resize 时用它作为「旧资源最晚何时可销毁」的键。
    fn pending_generation(&self) -> Option<u64> {
        self.pending
    }

    /// 撤销一次尚未 `mark_pending` 的 `begin()`：提交失败时围栏根本没入队，
    /// 若保留 in_flight 会永久占住一个槽（下一帧 begin 拿不到空槽）。
    fn abandon(&mut self, gen: u64) -> bool {
        let Some(slot) = self
            .slots
            .iter_mut()
            .find(|s| s.in_flight && s.generation == gen)
        else {
            return false;
        };
        slot.in_flight = false;
        true
    }

    #[cfg(test)]
    fn in_flight_count(&self) -> usize {
        self.slots.iter().filter(|s| s.in_flight).count()
    }

    /// 只回收 fence 已发信号的代次 —— 「cleanup 仅对退役代次运行」的可测形式。
    #[cfg(test)]
    fn retire_signaled(&mut self, signaled: impl Fn(&F) -> bool) -> Vec<u64> {
        let mut retired = Vec::new();
        for slot in self.slots.iter_mut() {
            if slot.in_flight && signaled(&slot.fence) {
                retired.push(slot.generation);
                slot.in_flight = false;
                if self.pending == Some(slot.generation) {
                    self.pending = None;
                }
            }
        }
        retired
    }

    fn all_handles(&self) -> Vec<(F, S)> {
        self.slots.iter().map(|s| (s.fence, s.signal_sem)).collect()
    }
}

/// resize 时从窗口摘下、但要等最后一次提交完成才能销毁的帧缓冲 / 视图。
///
/// 帧缓冲引用的交换链图在 resize 后失效；在途提交仍可能读它们，所以不能
/// `Vec::drain` 就地销毁，必须先移进延迟队列。
struct RetiredFrameResources {
    framebuffers: Vec<vk::Framebuffer>,
    views: Vec<vk::ImageView>,
}

impl RetiredFrameResources {
    fn destroy(&self, device: &ash::Device) {
        unsafe {
            // 视图不延长帧缓冲的寿命：先毁 fb，再毁它引用的视图。
            for &fb in &self.framebuffers {
                device.destroy_framebuffer(fb, None);
            }
            for &v in &self.views {
                device.destroy_image_view(v, None);
            }
        }
    }
}

/// 窗口 + GPU + 保留树的组合体。
///
/// # 字段顺序是硬约束
///
/// `surface` 必须在 `window` **之前**声明（先析构），`window` 最后声明。
/// 交换链依附于窗口，窗口先死就是拿悬垂句柄去 `vkDestroySwapchainKHR`。
pub struct HostWindow<V: View> {
    window_key: WindowKey,
    /// 应用侧句柄。单窗口兼容路径没有它。
    handle: Option<WindowHandle>,
    /// 进程级共享设备。每窗口只锁不持有。
    device: Arc<Mutex<Device>>,
    /// 本窗口的 surface + swapchain。
    surface: Surface,
    renderer: Renderer,
    view: V,
    theme: &'static Theme,
    /// 帧缓存 —— 保留树 + `DisplayList` + 上一帧视口，全在核心里。
    cache: FrameCache,
    /// 最近一帧由 core 接缝并行展开出的顶点流（`None` = 并行关闭 / 串行回退）。
    parallel_batch: Option<zephyra_fx::cpu_only::SendQuadBatch>,
    router: InputRouter,
    pointer: Option<u32>,
    pointer_pos: (f32, f32),
    pending_pointer_events: Vec<zephyra_fx::PointerInput>,
    /// 待发的**静态手势**（轻点 / 双击 / 长按）。
    pending_gestures: Vec<zephyra_fx::GestureEvent>,
    /// 待发的**操作增量**（多指平移 / 缩放 / 旋转 + 速度）。
    pending_manipulations: Vec<zephyra_core::input::ManipulationDelta>,
    /// 操作结束时的平移速度（px/秒）—— **惯性的初值**。
    pending_inertia: Option<(f32, f32)>,
    pending_text_events: Vec<zephyra_core::input::TextEvent>,
    /// winit 按键 → core 文本事件的翻译器（修饰键状态也住在这里）。
    ///
    /// 本后端曾经把 `key_events` / `scroll` 写死成空值 —— 键盘与滚轮在这条
    /// 链路上从未接通过。现在与两个 Windows 后端共用同一份翻译。
    translator: zephyra_winit_input::Translator,
    /// winit 指针事件 → core 指针事件的翻译器（**含单调时钟**）。
    ///
    /// ⚠ 触控这条路**必须**有它：`winit` 的 `Touch` 事件不带时间戳，而静态
    /// 手势（轻点 / 双击 / 长按）是计时的。
    pointer_translator: zephyra_winit_input::PointerTranslator,
    /// 焦点状态机：Tab 移动、点击设焦点、失焦清空。跨帧持有。
    focus: zephyra_core::input::FocusState,
    /// 键盘激活状态机：焦点落在 ACTIVATABLE 节点上时 Space/Enter 闩住 pressed。
    activation: zephyra_core::input::ActivationState,
    pending_scroll: Option<zephyra_fx::ScrollInput>,
    dirty: bool,
    /// 窗口是否可见（未最小化、未被完全遮挡）。
    ///
    /// `WindowEvent::Occluded` / `WindowEvent::Focused` 维护。不可见时 `tick()`
    /// 直接返回空帧、不 layout、不 paint、不 present。恢复可见时
    /// `cache.invalidate()` 强制下一帧完整重绘。
    window_visible: bool,
    /// 生命周期去重用：最小化（`Resized(0,0)`）/ 完全遮挡后为 `true`，
    /// 下一次隐藏→可见的边沿只发一次 `WindowLifecycle::Restored` 或 `Shown`。
    /// 普通 resize 不置位，故不会误报恢复。
    window_lifecycle_hidden: bool,
    /// 上一次呈现的时刻（用于 VSync 帧 pacing）。
    last_present_at: Option<std::time::Instant>,
    /// 显示器刷新周期（纳秒精度的 `Duration`）。
    present_interval: std::time::Duration,
    engine: std::cell::RefCell<TextEngine>,
    /// 已上传的图集 revision（统一由 `AtlasUploadState` 判定）。
    atlas_upload: zephyra_fx::AtlasUploadState,
    system_languages: Vec<String>,
    frames: usize,
    last_frame_at: Option<std::time::Instant>,
    /// 唯一复用的命令缓冲。轮转 fence / signal semaphore 住在 `present_ring`。
    cmd: vk::CommandBuffer,
    /// WP5：按帧轮换的围栏 + signal 信号量 + 代次令牌（建窗时一次建成）。
    present_ring: PresentRing<vk::Fence, vk::Semaphore>,
    /// 交换链图的帧缓冲（每个图一个）。resize 后重建。
    framebuffers: Vec<vk::Framebuffer>,
    /// 帧缓冲用的图视图（销毁责任在这里，resize 时先毁再用）。
    fb_views: Vec<vk::ImageView>,
    /// 帧缓冲当前尺寸 —— resize 只变尺寸不变图数，必须单独记。
    fb_extent: (u32, u32),
    /// resize 时摘下的旧帧缓冲 / 视图，等引用它们的提交完成后销毁。
    retired_frames: GenerationRetire<RetiredFrameResources>,
    /// 围栏等待或提交失败：命令缓冲可能仍被 GPU 使用，不能再重录 / 提交。
    /// 进入后 present 直接返回，直到窗口销毁（停机时会再次尝试等待）。
    degraded: bool,
    /// `ZEPHYRA_FRAME_DUMP` 是否已经写过一副图。
    #[cfg(debug_assertions)]
    dumped: bool,
    /// 调试桥（CDP 式：应用监听，MCP 连入）。与两个 Windows 后端同形。
    #[cfg(debug_assertions)]
    bridge: Option<zephyra_fx::bridge::DebugBridge>,
    #[cfg(debug_assertions)]
    bridge_pointer_pressed: bool,
    #[cfg(debug_assertions)]
    last_stats: zephyra_fx::bridge::FrameStats,
    #[cfg(debug_assertions)]
    profiler: zephyra_fx::bridge::PerformanceProfiler,
    #[cfg(all(debug_assertions, windows))]
    resource_telemetry: Option<zephyra_platform_win::ProcessTelemetry>,
    /// 最近一次呈现用的交换链图下标（截图读回用）。
    #[cfg(debug_assertions)]
    last_presented: Option<usize>,
    /// 窗口。**最后析构**。
    window: Arc<Window>,
}

/// 获取显示器刷新周期（默认 60Hz）。
fn refresh_interval(window: &Window) -> std::time::Duration {
    let hz = window
        .current_monitor()
        .and_then(|m| m.refresh_rate_millihertz())
        .map(|mhz| mhz / 1000)
        .filter(|hz| (30..=500).contains(hz))
        .unwrap_or(60);
    std::time::Duration::from_nanos(1_000_000_000 / hz as u64)
}

/// VSync 间隔闸门：把间隔算术统一委托给 WP3 的纯函数
/// `zephyra_core::frame::should_present`（`CHROMIUM_GPU_OPTIMIZATIONS.md`
/// WP5 验收项：宿主不得自带一份重复的间隔计算）。
///
/// 两处调用点已各自处理 `dirty` / `visible`，所以这里把二者钉成 `true`，
/// 只借用「距上次呈现是否已满一个刷新周期」这一条判定。
fn interval_allows_present(
    now: std::time::Instant,
    last: Option<std::time::Instant>,
    interval: std::time::Duration,
) -> bool {
    zephyra_core::frame::should_present(now, true, true, last, interval)
}

/// 未指定尺寸时的默认客户区尺寸。
pub const DEFAULT_CLIENT_SIZE: (u32, u32) = (1100, 700);

impl<V: View> HostWindow<V> {
    /// 建一个宿主（默认尺寸）。
    pub fn new_lenient(event_loop: &ActiveEventLoop, view: V) -> Self {
        Self::new_lenient_sized(event_loop, view, DEFAULT_CLIENT_SIZE)
    }

    /// 建一个指定客户区尺寸的宿主。
    pub fn new_lenient_sized(event_loop: &ActiveEventLoop, view: V, size: (u32, u32)) -> Self {
        Self::new_lenient_opts(
            event_loop,
            view,
            size,
            zephyra_app_config::WindowOpts::default(),
        )
    }

    /// [`Self::new_lenient_sized`] + **按窗口的创建时选项**。
    ///
    /// 透明是 per-window 参数（[`zephyra_app_config::WindowOpts`]，显式给定
    /// 优先于 `window.transparent`），且**transparent ⇒ frameless**。
    /// 本后端的交换链 clear 恒为 alpha=0、composite alpha 探测恒首选
    /// `PRE_MULTIPLIED`（见 `surface.rs`），所以透明在这里**只**差 winit 的
    /// `with_transparent`（X11 侧换 ARGB visual）。
    pub fn new_lenient_opts(
        event_loop: &ActiveEventLoop,
        view: V,
        size: (u32, u32),
        opts: zephyra_app_config::WindowOpts,
    ) -> Self {
        let config = zephyra_app_config::load_from_current_dir();
        // WP1-CONFIG: config → core conversion lives in the base layer
        // (`ParallelConfig::to_core`); `zephyra-core` never sees config files.
        // No `parallel` section ⇒ disabled ⇒ old projects stay serial.
        let parallel = config.parallel.to_core();
        let transparent = opts.transparent.unwrap_or(config.window.transparent);

        let frameless = config.window.frameless || transparent;
        let window = match event_loop.create_window(
            Window::default_attributes()
                .with_title("ZephyraUI")
                .with_inner_size(winit::dpi::LogicalSize::new(size.0, size.1))
                .with_decorations(!frameless)
                .with_transparent(transparent),
        ) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                eprintln!("[zephyra] 建窗失败：{e}");
                panic!("建窗失败：winit 拿不到窗口");
            }
        };
        eprintln!(
            "[zephyra] 窗口装饰: {}{}",
            if frameless { "frameless" } else { "system" },
            if transparent {
                "（透明窗口）"
            } else {
                ""
            }
        );
        // winit **默认不允许** IME（`Window::set_ime_allowed` 的文档原话），
        // 不开就永远收不到 `WindowEvent::Ime` —— 那条分支会变成死代码。
        //
        // ⚠ 真实应用应当「文本框获得焦点时才开」：组字期间 winit 不送
        // `KeyboardInput`，于是组字中的快捷键本来也不生效。焦点系统还没建，
        // 所以先全局打开；有了焦点系统后改成随焦点开关。
        window.set_ime_allowed(true);

        let device = match shared_device() {
            Ok(d) => d,
            Err(e) => {
                eprintln!(
                    "[zephyra] 建立 GPU 失败：{e}\n\
                     [zephyra] 这台机器上可能没有可用的 Vulkan 适配器。"
                );
                panic!("建立 GPU 失败");
            }
        };
        let surface = {
            let dev = lock_device(&device);
            match Surface::new(&dev, &window) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("[zephyra] 建立表面失败：{e}");
                    panic!("建立表面失败");
                }
            }
        };

        let (engine, note) = zephyra_fx::create_text_engine();
        eprintln!("[zephyra] {note}");

        // MSAA 与两个 Windows 后端同档（4×；ZEPHYRA_MSAA=0 可关）。渲染通道
        // 带 resolve 附件 —— 由硬件在通道结束时自动完成，等价 wgpu 版的
        //「画进 MSAA、resolve 进 surface」。
        let (samples, cmd, present_ring) = {
            let dev = lock_device(&device);
            let samples = dev.msaa_samples.as_raw();
            let cmd = unsafe {
                dev.device.allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::builder()
                        .command_pool(dev.command_pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1)
                        .build(),
                )
            }
            .expect("command buffer")[0];
            // WP5：三对 fence + signal semaphore 在窗口创建时一次建成；此后
            // 每帧只是轮换，绝不在 present 稳态里 create/destroy Vulkan 对象。
            //  acquisition 信号量仍归 surface 所有（WP4 在 surface.rs 里池化），
            //  宿主只负责本侧的 signal 信号量 —— 两侧职责不重叠。
            let mut slots = Vec::with_capacity(PRESENT_IN_FLIGHT_CAP);
            for _ in 0..PRESENT_IN_FLIGHT_CAP {
                let fence = unsafe {
                    dev.device
                        .create_fence(&vk::FenceCreateInfo::default(), None)
                }
                .expect("fence");
                let signal_sem = unsafe {
                    dev.device
                        .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                }
                .expect("signal semaphore");
                slots.push((fence, signal_sem));
            }
            (samples, cmd, PresentRing::new(slots))
        };
        let renderer = {
            let dev = lock_device(&device);
            match Renderer::new(&dev, surface.format, 1024, samples) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("[zephyra] 建渲染管线失败：{e}");
                    panic!("建渲染管线失败");
                }
            }
        };

        let platform = platform_current();
        let system_languages = platform.system_languages();

        let mut render_frame = FrameCache::new();
        render_frame.set_parallel(parallel);

        Self {
            window_key: WindowKey::unspecified(),
            handle: None,
            device,
            surface,
            renderer,
            view,
            theme: Box::leak(Box::new(Theme::dark())),
            cache: render_frame,
            parallel_batch: None,
            router: InputRouter::new(),
            pointer: None,
            pointer_pos: (0.0, 0.0),
            pending_pointer_events: Vec::new(),
            pending_gestures: Vec::new(),
            pending_manipulations: Vec::new(),
            pending_inertia: None,
            pending_text_events: Vec::new(),
            translator: zephyra_winit_input::Translator::new(),
            pointer_translator: zephyra_winit_input::PointerTranslator::new(),
            focus: zephyra_core::input::FocusState::new(),
            activation: zephyra_core::input::ActivationState::new(),
            pending_scroll: None,
            dirty: true,
            window_visible: true,
            window_lifecycle_hidden: false,
            last_present_at: None,
            present_interval: refresh_interval(&window),
            engine: std::cell::RefCell::new(engine),
            atlas_upload: zephyra_fx::AtlasUploadState::new(),
            system_languages,
            frames: 0,
            last_frame_at: None,
            cmd,
            present_ring,
            framebuffers: Vec::new(),
            fb_views: Vec::new(),
            fb_extent: (0, 0),
            retired_frames: GenerationRetire::new(),
            degraded: false,
            #[cfg(debug_assertions)]
            dumped: false,
            #[cfg(debug_assertions)]
            bridge: zephyra_fx::bridge::DebugBridge::from_env(),
            #[cfg(debug_assertions)]
            bridge_pointer_pressed: false,
            #[cfg(debug_assertions)]
            last_stats: zephyra_fx::bridge::FrameStats::default(),
            #[cfg(debug_assertions)]
            profiler: zephyra_fx::bridge::PerformanceProfiler::new(),
            #[cfg(all(debug_assertions, windows))]
            resource_telemetry: None,
            #[cfg(debug_assertions)]
            last_presented: None,
            window,
        }
    }

    /// 登记外部渲染源钩子（相同 `kind` 会覆盖）。
    pub fn register_hook(
        &mut self,
        kind: impl Into<std::borrow::Cow<'static, str>>,
        hook: Box<dyn RenderHook>,
    ) {
        self.renderer.register_hook(kind, hook);
    }

    /// 装一个样式注入点。
    /// 装一个应用侧后处理钩子（动画等）：每帧 diff + 样式之后、布局之前运行。
    /// 钩子只能写 paint 属性，不改布局盒。
    pub fn set_post_diff(&mut self, hook: Box<dyn FnMut(&mut zephyra_core::node::Node)>) {
        self.cache.set_post_diff(hook);
    }

    pub fn set_styler(&mut self, styler: Box<dyn zephyra_core::styler::Styler>) {
        self.cache.set_styler(styler);
    }

    /// 切主题（Light / Dark）。
    pub fn set_theme(&mut self, variant: ThemeVariant) {
        self.theme = Box::leak(Box::new(Theme::builtin(variant)));
        self.cache.invalidate();
    }

    /// 当前主题。
    pub fn theme_variant(&self) -> ThemeVariant {
        self.theme.variant
    }

    /// 扩展上下文句柄：外部纹理/Hook 注册。
    pub fn ext_context(&self) -> zephyra_ext::ExtContextHandle {
        self.renderer.ext_handle()
    }

    /// 图像纹理表。
    pub fn textures(&self) -> &crate::renderer::TextureTable {
        self.renderer.textures()
    }

    /// 已注册纹理数量（与 D3D12 宿主 API 对齐，便于共享 demo 代码）。
    pub fn texture_count(&self) -> usize {
        self.renderer.textures().len()
    }

    /// 注册 / 重传一张图像纹理。
    pub fn register_texture(
        &mut self,
        name: &str,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), crate::surface::SurfaceError> {
        let dev = lock_device(&self.device);
        self.renderer
            .upload_texture(&dev, name, pixels, (width, height))
    }

    /// 窗口。
    pub fn window(&self) -> &Arc<Window> {
        &self.window
    }

    /// 客户区尺寸（**物理**像素）。
    pub fn client_size(&self) -> (u32, u32) {
        let s = self.window.inner_size();
        (s.width.max(1), s.height.max(1))
    }

    /// 布局用的尺寸（有效像素）。
    pub fn effective_size(&self) -> (f32, f32) {
        let scale = self.window.scale_factor() as f32;
        let (w, h) = self.client_size();
        (w as f32 / scale, h as f32 / scale)
    }

    /// 当前 hover 的节点。
    pub fn hovered(&self) -> Option<&zephyra_core::id::ElementKey> {
        self.router.hovered()
    }

    /// IME 候选窗该贴的插入点坐标（见 D3D12 宿主同名方法）。
    fn ime_caret(&self) -> (f32, f32) {
        let Some(node) = self.cache.node() else {
            return self.pointer_pos;
        };
        let Some(focused) = self.focus.focused() else {
            return self.pointer_pos;
        };
        let Some(field) = node.find(focused) else {
            return self.pointer_pos;
        };
        if let Some(cursor) = field.find(&zephyra_core::id::ElementKey::Name("cursor")) {
            let r = cursor.rect();
            // `rect()` 不含绘制期 translate-x（光标靠它跟随文本），必须加上。
            let tx = cursor.translate_x(zephyra_core::context::Context::new(self.theme));
            return (r.x + tx, r.y + r.height);
        }
        let r = field.rect();
        (r.x, r.y + r.height)
    }

    /// 按应用请求设置窗口外观。
    pub fn apply_window_chrome(
        &self,
        chrome: zephyra_platform::WindowChrome,
    ) -> zephyra_platform::ApplyOutcome {
        platform_current().apply_window_chrome(window_handle_of(&self.window), chrome)
    }

    /// 本帧的并行展开产物（`None` = 运行时关闭或走了串行回退）。
    pub fn parallel_batch(&self) -> Option<&zephyra_fx::cpu_only::SendQuadBatch> {
        self.parallel_batch.as_ref()
    }

    /// 在 `Renderer::prepare` 之前展开本帧 `DisplayList`。
    ///
    /// worker 只借只读纹理谓词，不碰设备 / 命令缓冲；提交仍由 renderer 单线程
    /// 完成。运行时关闭时 core 直接返回 `None`，原串行路径不变。
    fn expand_vertices_parallel(&mut self, size: (u32, u32)) {
        if self.cache.parallel_runtime().is_none() {
            self.parallel_batch = None;
            return;
        }
        let predicate = {
            let textures = self.renderer.textures();
            move |name: &str| textures.contains(name)
        };
        let expander = zephyra_fx::cpu_only::FxVertexExpander::new(predicate);
        self.parallel_batch =
            self.cache
                .expand_vertices_parallel(&expander, size, zephyra_core::core::Point::ZERO);
    }

    /// 一帧什么都没做时返回的东西。
    fn empty_frame(&self) -> Frame {
        Frame {
            diff: zephyra_core::diff::DiffStats::default(),
            render: zephyra_fx::quad::RenderReport::default(),
            hovered: None,
            damage: Damage::Full,
            redrawn: false,
        }
    }

    /// 跑一帧：布局 → `DisplayList` → 顶点展开 → 提交。
    pub fn frame(&mut self) -> Frame {
        #[cfg(debug_assertions)]
        let frame_started = std::time::Instant::now();
        let size = self.client_size();
        let revision_now = self.engine.borrow().atlas_revision();
        if let Some(rev) = self.atlas_upload.changed(revision_now) {
            self.cache.invalidate();
            self.atlas_upload.mark(rev);
        }

        let theme = self.theme;
        let (diff, damage, redrawn) = {
            let ctx =
                Context::with_engine(theme, &self.engine).with_icons(zephyra_core::icon::builtin());
            let element = self.view.view(&ctx);
            // 悬停元素喂给核心：驱动声明式 `hovered` 状态类与 tooltip 计时。
            let hovered = self.router.hovered().cloned();
            self.cache.set_hovered(hovered);
            let outcome = self
                .cache
                .frame(&element, ctx, (size.0 as f32, size.1 as f32));
            match outcome {
                FrameOutcome::Unchanged => (
                    zephyra_core::diff::DiffStats::default(),
                    Damage::Full,
                    false,
                ),
                FrameOutcome::Updated { stats, damage, .. } => (stats, damage, true),
            }
        };
        if !redrawn {
            #[cfg(debug_assertions)]
            {
                let new_stats = zephyra_fx::bridge::FrameStats {
                    quads: self.last_stats.quads,
                    skipped: self.last_stats.skipped,
                    dirtied: diff.dirtied,
                    needs_layout: diff.needs_layout,
                    redrawn: false,
                    hovered: self.router.hovered().map(|k| k.to_string()),
                    damage: Some(damage),
                    stages: Some(self.cache.timings()),
                    frames: self.frames as u64,
                    input_latency_us: None,
                    render_submit_us: None,
                    offscreen_passes: 0,
                    backdrop_blur_passes: 0,
                    lens_passes: 0,
                    refraction_passes: 0,
                };
                self.last_stats =
                    zephyra_fx::bridge::stats_after_skipped(&self.last_stats, &new_stats);
            }
            return Frame {
                diff,
                render: zephyra_fx::quad::RenderReport::default(),
                hovered: self.router.hovered().map(|k| k.to_string()),
                damage,
                redrawn: false,
            };
        }

        // WP3-CORE：展开与提交分离 —— 先并行展开，随后 renderer 单线程提交。
        self.expand_vertices_parallel(size);
        let (atlas_pixels, atlas_size) = {
            let engine = self.engine.borrow();
            let atlas = engine.atlas();
            (atlas.pixels().to_vec(), atlas.size())
        };
        let ctx = RenderCtx {
            display_list: self.cache.list(),
            size,
            damage,
            atlas_pixels: &atlas_pixels,
            atlas_size,
            atlas_revision: revision_now,
            filters_enabled: true,
            default_blend: zephyra_core::filter::BlendMode::SrcOver,
        };
        let render = {
            let dev = lock_device(&self.device);
            match self.renderer.prepare(&dev, &ctx) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("[zephyra] 渲染失败：{e}");
                    return self.empty_frame();
                }
            }
        };
        self.frames += 1;
        #[cfg(debug_assertions)]
        {
            let new_stats = zephyra_fx::bridge::FrameStats {
                quads: render.quads,
                skipped: render.skipped,
                dirtied: diff.dirtied,
                needs_layout: diff.needs_layout,
                redrawn: true,
                hovered: self.router.hovered().map(|k| k.to_string()),
                damage: Some(damage),
                stages: Some(self.cache.timings()),
                frames: self.frames as u64,
                input_latency_us: None,
                render_submit_us: None,
                offscreen_passes: render.offscreen_passes,
                backdrop_blur_passes: render.backdrop_blur_passes,
                lens_passes: render.lens_passes,
                refraction_passes: render.refraction_passes,
            };
            self.last_stats = new_stats;
            self.profiler.record(zephyra_fx::bridge::FrameTiming {
                update_us: 0,
                render_submit_us: 0,
                total_us: frame_started.elapsed().as_micros() as u64,
                stages: Some(self.cache.timings()),
            });
        }
        if trace_enabled_dev() {
            eprintln!(
                "[trace] frame {} 客户区 {:?} 顶点 {} 字节 四边形 {} 未实现混合 {}",
                self.frames,
                self.client_size(),
                render.vertex_bytes,
                render.quads,
                render.unimplemented_blends,
            );
        }
        Frame {
            diff,
            render,
            hovered: self.router.hovered().map(|k| k.to_string()),
            damage,
            redrawn: true,
        }
    }

    /// 上屏：等上一帧 → 重建帧缓冲 → 录制 → 提交 → present。
    pub fn present(&mut self) {
        // 提交 / 等待失败后命令缓冲仍可能被 GPU 使用，不能再 begin 重录。
        if self.degraded {
            return;
        }
        // ⚠ 锁住共享设备做整帧提交：`Device` 不 `Sync`，多个窗口的提交必须
        // 串行。锁只覆盖本帧，空闲时不占用。
        let shared = Arc::clone(&self.device);
        let dev = lock_device(&shared);

        // ---- WP5：先等最老的在途围栏 ----
        // 只有确认它已发信号，才能退役该代次、回收延迟资源、重录唯一命令缓冲。
        // 等不到就进入降级态：绝不 retire、绝不 drain、绝不 begin_command_buffer。
        if !self.synchronize_in_flight(&dev) {
            self.degraded = true;
            return;
        }

        // 帧缓冲 / 视图 / MSAA 的销毁与重建**必须**在上面那次等待之后：
        // 旧附件还被上一帧引用时提前销毁就是 use-after-free。resize 路径
        // 同样走延迟队列，在围栏确认后才由 `drain_retired_through` 回收。
        if self.framebuffers.len() != self.surface.images.len()
            || self.fb_extent != self.surface.extent
        {
            self.rebuild_framebuffers(&dev);
        }
        let (idx, wait_sem) = match self.surface.acquire(&dev) {
            Ok(v) => v,
            Err(_) => return,
        };
        #[cfg(debug_assertions)]
        {
            self.last_presented = Some(idx as usize);
        }
        let fb = match self.framebuffers.get(idx as usize) {
            Some(fb) => *fb,
            None => {
                // WP4 契约：租出的 acquire 信号量必须归还，否则池会持续新建。
                self.surface.return_acquire_semaphore(wait_sem);
                return;
            }
        };

        // 2) 从轮转环取一个新槽（围栏 + signal 信号量 + 单调代次）。环在建窗
        //    时一次建成，此处只是借出，不创建任何 Vulkan 对象。
        let Some((slot_idx, generation)) = self.present_ring.begin() else {
            self.surface.return_acquire_semaphore(wait_sem);
            return;
        };
        let fence = self.present_ring.fence_of(slot_idx);
        let signal_sem = self.present_ring.signal_sem_of(slot_idx);

        // 开渲染通道（用最近一次 frame() 录好的命令）。
        // 重录失败也进入降级态：这条 cmd 状态未知，不能拿去提交。
        if let Err(e) = unsafe {
            dev.device.begin_command_buffer(
                self.cmd,
                &vk::CommandBufferBeginInfo::builder()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)
                    .build(),
            )
        } {
            eprintln!("[zephyra] begin_command_buffer 失败：{e}");
            self.present_ring.abandon(generation);
            self.surface.return_acquire_semaphore(wait_sem);
            self.degraded = true;
            return;
        }
        unsafe {
            // ⚠ 绘制命令必须**在渲染通道内**录制 —— 这是本次重构的核心：
            // frame() 只做顶点展开与上传（prepare），真正的绘制在这里录。
            let (unimplemented, refractions, lens_passes, backdrop_blurs) =
                self.renderer.record_frame(
                    &dev,
                    self.cmd,
                    fb,
                    self.cache.list(),
                    zephyra_core::filter::BlendMode::SrcOver,
                );
            if trace_enabled_dev() && unimplemented > 0 {
                eprintln!("[trace] 退回默认混合 {unimplemented} 段");
            }
            if trace_enabled_dev() && refractions > 0 {
                eprintln!("[trace] 折射趟 {refractions}");
            }
            if trace_enabled_dev() && lens_passes > 0 {
                eprintln!("[trace] 透镜趟 {lens_passes}");
            }
            if trace_enabled_dev() && backdrop_blurs > 0 {
                eprintln!("[trace] 背景模糊趟 {backdrop_blurs}");
            }
            if let Err(e) = dev.device.end_command_buffer(self.cmd) {
                eprintln!("[zephyra] end_command_buffer 失败：{e}");
                self.present_ring.abandon(generation);
                self.surface.return_acquire_semaphore(wait_sem);
                self.degraded = true;
                return;
            }
        }
        // ---- WP5：宿主持有提交的围栏，提交后不等待整机 ----
        // 用环里的轮转围栏提交，signal 信号量交给 present 等待；CPU 立刻返回。
        // surface.rs（WP4）的 submit_and_present 会对自己的围栏立刻同步等待，
        // 这里不再走它，免得把「等最老围栏」退化成「等当前围栏」。
        if let Err(e) = unsafe { dev.device.reset_fences(&[fence]) } {
            eprintln!("[zephyra] reset_fences 失败：{e}");
            self.present_ring.abandon(generation);
            self.surface.return_acquire_semaphore(wait_sem);
            self.degraded = true;
            return;
        }
        // ⚠ 提交失败时围栏**没有入队**，永远不会发信号。这里绝不能调用
        // `mark_pending`，否则下一帧 `wait_for_fences(u64::MAX)` 永久挂起；
        // 也不能退役 / 重建帧缓冲，因为本帧 cmd 状态未定义。
        if let Err(e) = unsafe {
            dev.device.queue_submit(
                dev.queue,
                &[vk::SubmitInfo::builder()
                    .wait_semaphores(&[wait_sem])
                    .wait_dst_stage_mask(&[vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT])
                    .command_buffers(&[self.cmd])
                    .signal_semaphores(&[signal_sem])
                    .build()],
                fence,
            )
        } {
            eprintln!("[zephyra] queue_submit 失败：{e}");
            self.present_ring.abandon(generation);
            self.surface.return_acquire_semaphore(wait_sem);
            self.degraded = true;
            return;
        }
        // present 失败时提交已经入队：围栏仍会发信号，必须 mark_pending 以便
        // 下一帧正常退役并回收延迟资源；仅记录错误，不复用在途信号量的等待。
        if let Err(e) = unsafe {
            dev.khr_swapchain.queue_present(
                dev.queue,
                &vk::PresentInfoKHR::builder()
                    .wait_semaphores(&[signal_sem])
                    .swapchains(&[self.surface.swapchain])
                    .image_indices(&[idx])
                    .build(),
            )
        } {
            eprintln!("[zephyra] queue_present 失败：{e}");
        }
        // WP4 契约接线：queue_submit 已记录对 wait_sem 的等待，present 也已入队，
        // 现在把 acquire 信号量归还 surface 的有界池（不归还 = 池持续新建 = 泄漏）。
        self.surface.return_acquire_semaphore(wait_sem);
        // 本代次进入在途；下一帧只等这一枚围栏，不再等整个设备。
        self.present_ring.mark_pending(generation);
        // 诊断：ZEPHYRA_FRAME_DUMP —— 读回刚画完的那张交换链图（此刻还在
        // PRESENT_SRC；read_back 自己做布局往返并转回）。1:1 对比的测量工具。
        #[cfg(debug_assertions)]
        {
            if !self.dumped {
                if let Ok(path) = std::env::var("ZEPHYRA_FRAME_DUMP") {
                    self.dumped = true;
                    // 该诊断路径紧跟着读回刚提交的交换链图；device_wait_idle
                    // 已移除，故这里只等本帧自己的围栏（同队列提交保证顺序），
                    // 不恢复整机停顿。等待有上限：等不到就不读回，绝不等成死循环。
                    if let Err(e) = unsafe {
                        dev.device
                            .wait_for_fences(&[fence], true, FENCE_WAIT_TIMEOUT_NS)
                    } {
                        eprintln!("[dump] 等待本帧围栏失败：{e}");
                    } else {
                        let (w, h) = self.surface.extent;
                        match self
                            .surface
                            .read_back(&dev, self.surface.images[idx as usize], w, h)
                        {
                            Ok(data) => {
                                let px = zephyra_fx::pixels::PixelRead {
                                    data,
                                    order: zephyra_fx::pixels::ChannelOrder::Bgra,
                                    row_pitch: w * 4,
                                    width: w,
                                    height: h,
                                    declared_width: w,
                                    declared_height: h,
                                };
                                let colors = px.distinct_colors(2);
                                if path == "-" {
                                    eprintln!("[dump] {w}x{h} 颜色数 {colors}");
                                } else {
                                    // `encode_srgb = false`：swapchain 用 UNORM（见
                                    // `Surface::new` 的格式取舍），读回字节 = 着色器线性值直通，与 Windows
                                    // D3D12 完全同构 —— 直接落盘就是「Windows 显示的那个值」。
                                    match zephyra_fx::write_bmp(&path, &px, false) {
                                        Ok(()) => eprintln!(
                                            "[dump] 已写 {path}（{w}x{h}，颜色数 {colors}）"
                                        ),
                                        Err(e) => eprintln!("[dump] 写 {path} 失败: {e}"),
                                    }
                                }
                            }
                            Err(e) => eprintln!("[dump] 读回失败: {e}"),
                        }
                    }
                }
            }
        }
    }

    /// 调试读回专用：只等最近一次 present 的围栏，不恢复整机空闲等待。
    ///
    /// `ZEPHYRA_FRAME_DUMP` 与桥的 `screenshot()` 都在 present 之后立刻读回
    /// 交换链图；`device_wait_idle()` 移除后必须由这条路径保证 GPU 已完成。
    fn wait_for_last_present_fence(&self, dev: &Device) -> bool {
        if let Some((idx, _)) = self.present_ring.oldest_in_flight() {
            let fence = self.present_ring.fence_of(idx);
            unsafe {
                dev.device
                    .wait_for_fences(&[fence], true, FENCE_WAIT_TIMEOUT_NS)
                    .is_ok()
            }
        } else {
            true
        }
    }

    /// 等最老的在途围栏；成功才退役该代次并回收所有依赖它的延迟资源。
    ///
    /// # 为什么返回 `bool`
    ///
    /// 等待失败（超时 / 设备丢失）时围栏可能仍未发信号：此时退役代次会让我们
    /// 立刻重录仍被 GPU 使用的命令缓冲，回收会销毁仍被引用的 fb / 视图 / 交换链。
    /// 因此失败路径什么都不做，由调用方进入降级态，资源留到停机兜底。
    fn synchronize_in_flight(&mut self, dev: &Device) -> bool {
        let Some((idx, gen)) = self.present_ring.oldest_in_flight() else {
            return true; // 首帧快路径：没有在途提交
        };
        let fence = self.present_ring.fence_of(idx);
        match unsafe {
            dev.device
                .wait_for_fences(&[fence], true, FENCE_WAIT_TIMEOUT_NS)
        } {
            Ok(()) => {
                self.present_ring.retire(gen);
                self.drain_retired_through(dev, gen);
                true
            }
            Err(e) => {
                eprintln!("[zephyra] 等待第 {gen} 代围栏失败：{e}");
                false
            }
        }
    }

    /// 第 `generation` 次提交确认完成：按「帧缓冲 → 视图 → MSAA → 交换链」的
    /// 顺序回收延迟资源。顺序保证视图先于它们引用的交换链图被销毁。
    fn drain_retired_through(&mut self, dev: &Device, generation: u64) {
        self.retired_frames
            .drain_through(generation, |r| r.destroy(&dev.device));
        self.renderer.retire_msaa_through(generation);
        self.surface.retire_swapchains_through(generation);
    }

    /// 重建帧缓冲（resize 后或首次 present 时）。
    ///
    /// ⚠ 调用方必须在调用前确认最老围栏已发信号：这里会销毁旧 fb / 视图，
    /// 并可能重建 MSAA 目标。present 路径已把本函数移到等待之后。
    fn rebuild_framebuffers(&mut self, dev: &Device) {
        let device = &dev.device;
        // 销毁旧的（fb 引用的交换链图在 resize 后已失效 —— 不销毁就是悬垂句柄）。
        for fb in self.framebuffers.drain(..) {
            unsafe {
                device.destroy_framebuffer(fb, None);
            }
        }
        for v in self.fb_views.drain(..) {
            unsafe {
                device.destroy_image_view(v, None);
            }
        }
        let (w, h) = self.surface.extent;
        // MSAA 时帧缓冲 = [MSAA 视图, 交换链视图]（两附件，与渲染通道一致）。
        let msaa = self.renderer.ensure_msaa(dev, (w, h));
        let range = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };
        for &img in &self.surface.images {
            let view = unsafe {
                device.create_image_view(
                    &vk::ImageViewCreateInfo::builder()
                        .image(img)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(self.surface.format)
                        .subresource_range(range)
                        .build(),
                    None,
                )
            }
            .expect("image view");
            let attachments = match msaa {
                Some(m) => vec![m, view],
                None => vec![view],
            };
            let fb = unsafe {
                device.create_framebuffer(
                    &vk::FramebufferCreateInfo::builder()
                        .render_pass(self.renderer.msaa_render_pass)
                        .attachments(&attachments)
                        .width(w)
                        .height(h)
                        .layers(1)
                        .build(),
                    None,
                )
            }
            .expect("framebuffer");
            self.fb_views.push(view);
            self.framebuffers.push(fb);
        }
        self.fb_extent = (w, h);
    }

    /// 把当前输入状态推给视图。
    pub fn sync_input(&mut self) {
        // 长按是**时钟驱动**的：手指不动时没有任何输入事件，所以只能每帧查一次。
        //
        // 官方指南把长按列为静态手势之一（并明确它是「计时交互」的正当用例）。
        if let Some((kind, target)) = self.router.tick(self.pointer_translator.now_ms()) {
            self.pending_gestures
                .push(zephyra_fx::GestureEvent { kind, target });
            self.dirty = true;
        }
        let size = self.client_size();
        let scale = self.window.scale_factor();
        let now = std::time::Instant::now();
        let dt_ms = self
            .last_frame_at
            .map(|t| now.duration_since(t).as_secs_f32() * 1000.0)
            .unwrap_or(0.0);
        self.last_frame_at = Some(now);
        // ⚠ 这一批指针事件里有没有**取消**（系统抢走了手势）。
        // 应用要靠它**不**把「按下 → 松开」当成点击 —— 用户的手指还在屏幕上。
        let cancelled = zephyra_fx::has_cancelled(&self.pending_pointer_events);
        // P1.2：布局后的 key → 矩形快照。
        let mut rects = Vec::new();
        if let Some(node) = self.cache.node() {
            node.collect_keyed_rects(&mut rects);
        }
        let state = InputState {
            rects,
            hovered: self.router.hovered().cloned(),
            // 键盘激活复用指针的 pressed 通道（指针优先）—— Space 按住时模板出
            // 按下态、抬起时归空，与应用既有的「上帧按着→这帧松了 = 点击」重建逻辑
            // 同构，应用零改动。
            pressed: self
                .router
                .pressed()
                .or_else(|| self.activation.held())
                .cloned(),
            // **全部**按下态（多指各按一个控件时长度 > 1）。
            //
            // ⚠ 键盘激活（Space/Enter）也要在**里面**：`pressed` 那一栏是
            // 「指针的按下态，否则是键盘激活」，这里必须**同款** ——
            // 否则「按 key 找自己」那条路在键盘激活时找不到自己
            // （症状：Space 激活的按钮画不出按下态）。
            pressed_keys: {
                let mut keys: Vec<zephyra_core::id::ElementKey> =
                    self.router.pressed_keys().cloned().collect();
                if keys.is_empty() {
                    if let Some(held) = self.activation.held() {
                        keys.push(held.clone());
                    }
                }
                keys
            },
            // 视觉焦点 = 焦点环可见时才报告（鼠标点击设焦点但不画环，见
            // `FocusState::is_visible`）。激活 / 无障碍另走 `self.focus.focused()`。
            focused: if self.focus.is_visible() {
                self.focus.focused().cloned()
            } else {
                None
            },
            // 行为焦点：鼠标点击设的焦点也在这里（文本输入要送到它）。
            active_focus: self.focus.focused().cloned(),
            pointers: self.router.pointer_count(),
            text_events: std::mem::take(&mut self.pending_text_events),
            scroll: self.pending_scroll.take(),
            pointer_events: std::mem::take(&mut self.pending_pointer_events),
            cancelled,
            gestures: std::mem::take(&mut self.pending_gestures),
            manipulations: std::mem::take(&mut self.pending_manipulations),
            inertia: self.pending_inertia.take(),
            viewport: (size.0 as f32, size.1 as f32),
            scale: scale as f32,
            dt_ms,
            languages: self.system_languages.clone(),
        };
        self.view.on_input(&state);
        if let Some(url) = self.view.take_pending_url() {
            open_external_url(url);
        }
    }

    /// 处理指针移动。返回是否产生了路由事件。
    pub fn on_cursor_moved(&mut self, x: f32, y: f32) -> bool {
        self.pointer_pos = (x, y);
        let ev = self.pointer_translator.mouse_move(x, y);
        self.pending_pointer_events.push(zephyra_fx::PointerInput {
            id: ev.id,
            x,
            y,
            phase: zephyra_fx::PointerInputPhase::Move,
            source: ev.source,
            pressure: ev.pressure,
            contact_width: ev.contact_width,
            contact_height: ev.contact_height,
        });
        let theme = self.theme;
        self.route(|router, node, out| {
            router.on_pointer(node, ev, Context::new(theme), out);
        })
        .0
    }

    /// 处理一次按下。
    /// frameless 窗口的标题栏拖动 / 边缘缩放。返回是否消费了这次按下。
    ///
    /// 与两个 Windows 后端同款：边缘是宿主几何，标题栏是应用声明。
    pub fn try_window_interaction(&self, x: f32, y: f32) -> bool {
        let (w, h) = self.client_size();
        let (w, h) = (w as f32, h as f32);
        if let Some(edge) = zephyra_fx::resize_edge(x, y, w, h, 4.0) {
            use winit::window::ResizeDirection as R;
            let dir = match edge {
                zephyra_fx::ResizeEdge::North => R::North,
                zephyra_fx::ResizeEdge::South => R::South,
                zephyra_fx::ResizeEdge::East => R::East,
                zephyra_fx::ResizeEdge::West => R::West,
                zephyra_fx::ResizeEdge::NorthEast => R::NorthEast,
                zephyra_fx::ResizeEdge::NorthWest => R::NorthWest,
                zephyra_fx::ResizeEdge::SouthEast => R::SouthEast,
                zephyra_fx::ResizeEdge::SouthWest => R::SouthWest,
            };
            if self.window.drag_resize_window(dir).is_ok() {
                return true;
            }
        }
        if let Some(node) = self.cache.node() {
            if zephyra_fx::hit_drag_region(node, x, y, Context::new(self.theme))
                && self.window.drag_window().is_ok()
            {
                return true;
            }
        }
        false
    }

    pub fn on_pointer_down(&mut self) -> bool {
        self.pointer = Some(0);
        let (x, y) = self.pointer_pos;
        let ev = self.pointer_translator.mouse_button(true, x, y);
        self.pending_pointer_events.push(zephyra_fx::PointerInput {
            id: ev.id,
            x,
            y,
            phase: zephyra_fx::PointerInputPhase::Down,
            source: ev.source,
            pressure: ev.pressure,
            contact_width: ev.contact_width,
            contact_height: ev.contact_height,
        });
        let theme = self.theme;
        self.route(|router, node, out| {
            router.on_pointer(node, ev, Context::new(theme), out);
        })
        .0
    }

    /// 处理一次抬起。
    pub fn on_pointer_up(&mut self) -> bool {
        self.pointer = None;
        let (x, y) = self.pointer_pos;
        let ev = self.pointer_translator.mouse_button(false, x, y);
        self.pending_pointer_events.push(zephyra_fx::PointerInput {
            id: ev.id,
            x,
            y,
            phase: zephyra_fx::PointerInputPhase::Up,
            source: ev.source,
            pressure: ev.pressure,
            contact_width: ev.contact_width,
            contact_height: ev.contact_height,
        });
        let theme = self.theme;
        let (changed, out) = self.route(|router, node, out| {
            router.on_pointer(node, ev, Context::new(theme), out);
        });
        // 点击设焦点：鼠标与触摸共用同一份实现（C11）。
        self.apply_click_focus(&out, theme, false);
        changed
    }

    /// 把 `RoutedEvent::Click` 的目标写成行为焦点（鼠标 / 触摸共用，C11）。
    fn apply_click_focus(&mut self, out: &RoutedEvents, theme: &Theme, from_touch: bool) -> bool {
        let Some(target) = click_target(out) else {
            return false;
        };
        let is_text = self
            .cache
            .node()
            .map(|root| touch_focus_is_text(root, &target, theme))
            .unwrap_or(false);
        let Some(node) = self.cache.node_mut() else {
            return false;
        };
        let changed = apply_click_focus_to(&mut self.focus, &mut self.router, node, out, theme);
        self.dirty = true;
        // 重复点同一个输入框也要给钩子一次机会（平台可能已收起面板）。
        if from_touch && is_text {
            self.request_touch_keyboard();
        }
        changed
    }

    /// 触摸点中可聚焦文本输入后的宿主钩子（桌面默认空实现，见 D3D11 同名方法）。
    ///
    /// 不声称会弹 `InputPane`：软键盘显示是平台相关行为（C12）。
    pub fn request_touch_keyboard(&mut self) {
        // 默认空实现。
    }

    /// 处理一次**触摸**事件（多点触控的主入口）。
    ///
    /// # 为什么这条路径以前是**空的**
    ///
    /// `winit` 会 `RegisterTouchWindow` —— 那会**关掉**系统的「触摸提升为鼠标」。
    /// 于是触摸事件既不是触摸也不是鼠标，被整个丢掉：**触控屏上点不动任何东西**。
    ///
    /// # 触控与鼠标的差别（都要在这一层体现）
    ///
    /// - **多指并存**：每根手指一个 id；
    /// - **双状态**：触控**不产生悬停**（由 core 的路由器判）；
    /// - **取消 ≠ 抬起**：系统接管手势时收到的是取消（core 清按下态、
    ///   不提交点击）。
    pub fn on_touch(&mut self, phase: winit::event::TouchPhase, id: u64, x: f32, y: f32) -> bool {
        let ev = self.pointer_translator.touch(phase, id, x, y);
        let fx_phase = match ev.phase {
            PointerPhase::Down => Some(zephyra_fx::PointerInputPhase::Down),
            PointerPhase::Move => Some(zephyra_fx::PointerInputPhase::Move),
            PointerPhase::Up => Some(zephyra_fx::PointerInputPhase::Up),
            PointerPhase::Cancel => Some(zephyra_fx::PointerInputPhase::Cancel),
            // 捕获丢失走 core 专用通道，不塞进 fx 的 pointer_events（塞成 Cancel
            // 会把 A06 冒充成 A19）。
            PointerPhase::CaptureLost => None,
        };
        if let Some(fx_phase) = fx_phase {
            self.pending_pointer_events.push(zephyra_fx::PointerInput {
                id: ev.id,
                x,
                y,
                phase: fx_phase,
                source: ev.source,
                pressure: ev.pressure,
                contact_width: ev.contact_width,
                contact_height: ev.contact_height,
            });
        }
        // 触控也要更新「指针当前位置」—— IME 插入点用它当代理。
        self.pointer_pos = (x, y);
        let theme = self.theme;
        let (changed, out) = self.route(|router, node, out| {
            router.on_pointer(node, ev, Context::new(theme), out);
        });
        // C11：触摸 Click 与鼠标 Click 共享焦点写入。
        self.apply_click_focus(&out, theme, true);
        changed
    }

    /// `capturelost <id>`：与 `touch ... cancel` 分开的终态通道（A06）。
    ///
    /// 坐标取最后一次指针位置；这里不调 `apply_click_focus`（捕获丢失绝不合
    /// 成 Click）。Vulkan 触摸入口只带 x/y，压力 / 接触几何由翻译器填默认值。
    pub fn on_capture_lost(&mut self, id: u64) -> bool {
        let (x, y) = self.pointer_pos;
        let ev = self.pointer_translator.capture_lost(id, x, y);
        let theme = self.theme;
        self.route(|router, node, out| {
            router.on_pointer(node, ev, Context::new(theme), out);
        })
        .0
    }

    /// 统一的「跑一次路由器 + 置脏」包装。
    fn route<F>(&mut self, f: F) -> (bool, RoutedEvents)
    where
        F: FnOnce(&mut InputRouter, &Node, &mut RoutedEvents),
    {
        let Some(node) = self.cache.node() else {
            return (false, RoutedEvents::new());
        };
        let before = self.router.revision();
        let mut out = RoutedEvents::new();
        f(&mut self.router, node, &mut out);
        let changed = self.router.revision() != before;
        if changed {
            self.dirty = true;
        }
        // 静态手势 / 操作增量收进**待发缓冲**（给应用的增量信息，不进 revision）。
        for ev in out.iter() {
            match ev {
                RoutedEvent::Static(kind, target) => {
                    self.pending_gestures.push(zephyra_fx::GestureEvent {
                        kind: *kind,
                        target: target.clone(),
                    });
                }
                RoutedEvent::Manipulation(delta) => self.pending_manipulations.push(*delta),
                RoutedEvent::ManipulationEnded {
                    velocity_x,
                    velocity_y,
                } => self.pending_inertia = Some((*velocity_x, *velocity_y)),
                _ => {}
            }
        }
        (changed, out)
    }
}

impl<V: View> Drop for HostWindow<V> {
    fn drop(&mut self) {
        let shared = Arc::clone(&self.device);
        let dev = lock_device(&shared);

        // 销毁任何被上一次提交引用过的资源之前，先等它的围栏。等待有上限，
        // 绝不 u64::MAX：设备丢失时那样会卡死关机流程。
        let waited = if let Some((idx, _)) = self.present_ring.oldest_in_flight() {
            let fence = self.present_ring.fence_of(idx);
            unsafe {
                dev.device
                    .wait_for_fences(&[fence], true, FENCE_WAIT_TIMEOUT_NS)
                    .is_ok()
            }
        } else {
            true
        };

        if waited {
            // ⚠ 帧缓冲 / 视图必须在进程级设备还在时显式销毁 —— 只靠字段析构
            // 什么也不会做（裸句柄没有 Drop）。顺序：当前 + 延迟的 fb/视图 →
            // MSAA → 交换链，最后才是围栏 / 信号量 / 命令缓冲。
            for fb in self.framebuffers.drain(..) {
                unsafe { dev.device.destroy_framebuffer(fb, None) };
            }
            for v in self.fb_views.drain(..) {
                unsafe { dev.device.destroy_image_view(v, None) };
            }
            self.retired_frames.drain_all(|r| r.destroy(&dev.device));
            self.renderer.retire_msaa_all();
            self.surface.retire_swapchains_all();

            for (fence, sem) in self.present_ring.all_handles() {
                unsafe {
                    dev.device.destroy_fence(fence, None);
                    dev.device.destroy_semaphore(sem, None);
                }
            }
            unsafe {
                dev.device
                    .free_command_buffers(dev.command_pool, &[self.cmd]);
            }
        } else {
            // 围栏仍未发信号：销毁在途资源比泄漏更糟。设备是进程级 OnceLock，
            // 进程退出时统一回收；这里放弃 surface 侧句柄的所有权。
            eprintln!("[zephyra] 停机时围栏未发信号，跳过 GPU 资源销毁（安全降级）");
            self.surface.abandon_gpu_handles();
        }
        // 其余字段按声明顺序析构：surface 在 window 之前，交换链不会拿悬垂句柄。
    }
}

impl<V: View + 'static> WindowHost for HostWindow<V> {
    fn key(&self) -> WindowKey {
        self.window_key
    }

    fn drain_posted(&mut self) -> bool {
        let Some(handle) = &self.handle else {
            return false;
        };
        let drained = handle.waker().drain();
        if drained.wakes.is_empty() && drained.messages.is_empty() {
            return false;
        }
        for token in drained.wakes {
            self.view.on_wake(token);
        }
        for mut msg in drained.messages {
            self.view.on_message(&mut *msg);
        }
        self.dirty = true;
        true
    }

    fn winit_id(&self) -> Option<WindowId> {
        Some(self.window.id())
    }

    fn start(&mut self) -> Result<(), String> {
        // 帧缓冲在首次 present 时建。
        self.sync_input();
        let frame = self.frame();
        if frame.redrawn {
            self.present();
            self.last_present_at = Some(std::time::Instant::now());
        }
        Ok(())
    }

    fn tick(&mut self) -> HostTick {
        // 桥的 poll 放在帧判定之前：注入的 hover/click 在**本帧**就参与命中测试。
        #[cfg(debug_assertions)]
        {
            if let Some(mut b) = self.bridge.take() {
                b.poll(self);
                self.bridge = Some(b);
            }
        }

        // ⚠ 窗口不可见（最小化 / 完全遮挡）时直接返回空帧：不 layout、不 paint、不 present。
        // 这让 CPU/GPU 在后台/遮挡时归零，符合 P3 验收标准。
        if !self.window_visible {
            let tick = HostTick {
                busy: false,
                ..Default::default()
            };
            return tick;
        }

        let mut tick = HostTick::default();

        // —— VSync 帧 pacing：距上次呈现不足一个刷新周期时，这一拍**不画**，睡到点再说。
        // 间隔判定统一走 WP3 的 should_present，本文件不再自带一份 `now < last+interval`。
        let pacing_holds = self.last_present_at.is_some_and(|last| {
            !self.dirty
                && !interval_allows_present(
                    std::time::Instant::now(),
                    Some(last),
                    self.present_interval,
                )
        });
        if pacing_holds {
            tick.wake_at = self
                .last_present_at
                .map(|last| last + self.present_interval);
            return tick;
        }

        // 「动画播放中」由视图回答：保留式 UI 不常驻重画，动画只在事件到来时
        // 推进一帧，然后循环睡死 —— 中间整段弹簧曲线看不到。
        //
        // ⚠ 标脏之外还必须**推时钟**：本后端的 `sync_input()`（→ `on_input`
        // → 动画 `advance`）在下面的 dirty 分支里，所以顺序是「先标脏进来，
        // 再在分支里推进」；`busy` 用**推进之后**的答案，收敛那一拍就交还
        // `Wait`（否则多 Poll 一轮，且静止时永远空转）。
        let mut animating = self.view.wants_frames();
        if animating {
            self.dirty = true;
        }

        // ⚠ 是否**真的**要画由 core 判定（`Frame::redrawn`）：事件可能什么都没改
        // （鼠标在空白处移动 ⇒ `hovered` 前后都是 `None`），此时 core 返回
        // `Unchanged`，本帧不画。
        //
        // ⚠ 那时**连 present 都不能做**：本后端是 flip model，`Present` 之后后缓冲内容未定义。
        // 不画就 present 会把未定义内容推上屏（通常是黑，或上一次的帧）。
        // tooltip 延迟到点：空闲的事件循环不会自己醒，必须在这里把这一帧叫出来。
        if self.cache.tooltip_due() {
            self.dirty = true;
        }
        if self.dirty {
            self.dirty = false;
            self.sync_input();
            let frame = self.frame();
            if frame.redrawn {
                self.present();
                tick.painted = true;
                self.last_present_at = Some(std::time::Instant::now());
            }
            animating = self.view.wants_frames();
        }

        #[cfg(debug_assertions)]
        if let Some(bridge) = self.bridge.as_ref() {
            if bridge.has_pending_work() {
                tick.wants_poll = true;
            } else if bridge.has_client() || bridge.is_connecting() {
                tick.wake_at =
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(10));
            } else {
                tick.wake_at =
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(50));
            }
        }

        // VSync 封顶：间隔判定同样交给 WP3 的 should_present。
        if let Some(last) = self.last_present_at {
            if !interval_allows_present(
                std::time::Instant::now(),
                Some(last),
                self.present_interval,
            ) {
                let next = last + self.present_interval;
                if tick.wake_at.is_none_or(|w| w < next) {
                    tick.wake_at = Some(next);
                }
                return tick;
            }
        }

        tick.busy = animating;
        // 放在 frame() 之后：tooltip 的目标与计时状态是在那一帧里算出来的。
        if let Some(at) = self.cache.tooltip_wake_at() {
            tick.wake_at = Some(tick.wake_at.map_or(at, |w| w.min(at)));
        }
        tick
    }

    fn handle_event(&mut self, event: winit::event::WindowEvent) -> HostEventOutcome {
        use winit::event::{ElementState, MouseButton, WindowEvent};
        // 窗口遮挡/最小化感知：必须在 match 之前处理，避免 Ime 等非 Copy 类型导致部分移动。
        if let WindowEvent::Occluded(occluded) = event {
            if occluded {
                if self.window_visible {
                    self.window_visible = false;
                }
                self.window_lifecycle_hidden = true;
            } else {
                if !self.window_visible {
                    self.window_visible = true;
                    self.cache.invalidate();
                    self.dirty = true;
                }
                if self.window_lifecycle_hidden {
                    self.window_lifecycle_hidden = false;
                    self.view.on_window_event(WindowLifecycle::Shown);
                    self.dirty = true;
                }
            }
            return HostEventOutcome::Continue;
        }

        match event {
            WindowEvent::CloseRequested => return HostEventOutcome::Close,
            WindowEvent::RedrawRequested => {
                // 帧在 `tick` 里跑（`WindowSet` 每轮都会调它）。这里只标脏。
                self.dirty = true;
            }
            WindowEvent::Resized(size) => {
                // Windows 最小化发 `Resized(0,0)`，恢复发非零尺寸 —— 用它做
                // 隐藏→可见边沿的判据（winit 0.30 没有 Restored 事件）。
                if size.width == 0 || size.height == 0 {
                    self.window_lifecycle_hidden = true;
                } else if self.window_lifecycle_hidden {
                    self.window_lifecycle_hidden = false;
                    self.view.on_window_event(WindowLifecycle::Restored);
                    self.dirty = true;
                }
                let shared = Arc::clone(&self.device);
                let dev = lock_device(&shared);
                // ⚠ resize 路径也必须同步：先看最老围栏是否已完成，完成的代次
                // 立刻退役并回收；没完成的留在延迟队列里，等下次 present / Drop。
                if !self.synchronize_in_flight(&dev) {
                    self.degraded = true;
                }
                let safe_after = self.present_ring.pending_generation();

                // 旧 fb / 视图引用着即将被替换的交换链图，但上一次提交可能还在
                // 读它们 —— 绝不能就地 destroy。摘下来交给按代次的延迟队列。
                let bundle = RetiredFrameResources {
                    framebuffers: std::mem::take(&mut self.framebuffers),
                    views: std::mem::take(&mut self.fb_views),
                };
                match safe_after {
                    Some(gen) => self
                        .retired_frames
                        .defer(gen, bundle, |r| r.destroy(&dev.device)),
                    None => bundle.destroy(&dev.device),
                }
                self.fb_extent = (0, 0);

                // MSAA 目标同样被上一次提交引用：走同一条延迟回收路径。
                self.renderer.retire_msaa(safe_after);

                // ⚠ resize 失败必须显式处理：静默忽略的症状是「窗口拉大后画面
                // 停在旧尺寸」，而那与「布局算错了」无法区分。resize 内部会先
                // 摘掉旧 swapchain（并按 safe_after 延迟销毁），0×0 时什么都不动。
                if let Err(e) = self
                    .surface
                    .resize_with_retire(&dev, &self.window, safe_after)
                {
                    eprintln!("[zephyra] resize 失败：{e}");
                }
                self.dirty = true;
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                self.cache.invalidate();
                self.dirty = true;
            }
            WindowEvent::CursorMoved { position, .. } => {
                if self.on_cursor_moved(position.x as f32, position.y as f32) {
                    self.dirty = true;
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => match state {
                ElementState::Pressed => {
                    // frameless 标题栏拖动 / 边缘缩放先于普通点击分派。
                    let (x, y) = self.pointer_pos;
                    if !self.try_window_interaction(x, y) && self.on_pointer_down() {
                        self.dirty = true;
                    }
                }
                ElementState::Released if self.on_pointer_up() => {
                    self.dirty = true;
                }
                _ => {}
            },
            WindowEvent::Touch(touch) => {
                // ⚠ 触控**必须**接：winit 会 `RegisterTouchWindow`，那会关掉
                // 「触摸提升为鼠标」—— 不接的话触摸事件被整个丢掉。
                let _ = self.on_touch(
                    touch.phase,
                    touch.id,
                    touch.location.x as f32,
                    touch.location.y as f32,
                );
                self.dirty = true;
            }
            WindowEvent::ModifiersChanged(m) => {
                self.translator.on_modifiers(m.state());
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.translator
                    .key_events(&event, &mut self.pending_text_events);
                // 键盘激活（Space/Enter）**当帧**生效，与下面的 Tab 同理：核心状态机
                // 自己判「这个键是不是激活键、焦点节点可不可激活」，宿主只递键边沿。
                {
                    let kp = zephyra_winit_input::KeyParts::from(&event);
                    let key_input = self.translator.key(kp);
                    let focused = self.focus.focused().cloned();
                    let node = self.cache.node();
                    if let Some(true) = self.activation.on_key(
                        &key_input,
                        node,
                        focused.as_ref(),
                        Context::new(self.theme),
                    ) {
                        self.dirty = true;
                    }
                }
                // Tab 移焦点是**当帧**就该生效的：用户按 Tab 期望立刻看到焦点环
                // 跳到下一个控件。
                if event.state == winit::event::ElementState::Pressed {
                    if let winit::keyboard::Key::Named(winit::keyboard::NamedKey::Tab) =
                        event.logical_key
                    {
                        let shift = self.translator.modifiers().shift();
                        if let Some(node) = self.cache.node_mut() {
                            if self.focus.tab(node, shift, Context::new(self.theme)) {
                                self.router.set_focused_key(self.focus.focused().cloned());
                                self.dirty = true;
                            }
                        }
                    }
                }
                self.dirty = true;
            }
            WindowEvent::Focused(focused) => {
                if focused {
                    // 恢复路径兜底：某些平台只发 Focused(true) 而不发非零 Resized。
                    if self.window_lifecycle_hidden {
                        self.window_lifecycle_hidden = false;
                        self.view.on_window_event(WindowLifecycle::Restored);
                    }
                    self.view.on_window_event(WindowLifecycle::Focused);
                    self.dirty = true;
                } else {
                    // 窗口失焦：焦点必须清空（否则回来后旧焦点还亮着，且按键全落到
                    // 一个看不见的节点上）。`clear` 会写回 FOCUSED=false 到旧节点。
                    // 激活闩也清（与 D3D11 / D3D12 宿主一致）。
                    if let Some(node) = self.cache.node_mut() {
                        self.focus.clear(Some(node));
                        self.router.set_focused_key(None);
                        self.dirty = true;
                    }
                    self.activation.clear();
                }
            }
            WindowEvent::Ime(ime) => {
                // 候选窗贴焦点文本框的光标下沿，不再跟鼠标跑。
                // ⚠ 必须告诉 winit 光标区域，否则 OS 候选窗默认跑到屏幕左下角。
                let caret = self.ime_caret();
                self.window.set_ime_cursor_area(
                    winit::dpi::PhysicalPosition::new(caret.0, caret.1),
                    winit::dpi::PhysicalSize::new(2u32, 18u32),
                );
                self.translator
                    .ime(&ime, caret, &mut self.pending_text_events);
                self.dirty = true;
            }
            WindowEvent::MouseWheel { delta, .. } => {
                use winit::event::MouseScrollDelta;
                let (delta_x, delta_y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x, y),
                    MouseScrollDelta::PixelDelta(p) => (p.x as f32, p.y as f32),
                };
                self.pending_scroll = Some(zephyra_fx::ScrollInput {
                    x: self.pointer_pos.0,
                    y: self.pointer_pos.1,
                    delta_x,
                    delta_y,
                });
                self.dirty = true;
            }
            _ => {}
        }
        self.sync_input();
        HostEventOutcome::Continue
    }

    fn set_theme(&mut self, variant: ThemeVariant) {
        HostWindow::set_theme(self, variant);
    }

    fn set_styler(&mut self, styler: Box<dyn zephyra_core::styler::Styler>) {
        HostWindow::set_styler(self, styler);
    }

    fn set_title(&mut self, title: &str) {
        self.window.set_title(title);
    }

    fn set_minimized(&mut self, minimized: bool) {
        self.window.set_minimized(minimized);
    }

    fn request_redraw(&self) {
        self.window.request_redraw();
    }

    fn request_close(&mut self) {
        // 有应用侧句柄就投命令（`WindowSet` 下一轮 drain 时关窗口）；
        // 单窗口兼容路径没有句柄，调用方自己决定怎么退出。
        if let Some(handle) = &self.handle {
            handle.close();
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// 调试桥的执行面（Vulkan）。与两个 Windows 后端同形：注入走同一套
/// `on_cursor_moved` / `on_pointer_down` / `on_pointer_up` / `on_touch`，
/// 于是「注入能过、真机不行」的分叉在结构上不可能出现。
#[cfg(debug_assertions)]
impl<V: View + 'static> zephyra_fx::bridge::BridgeHost for HostWindow<V> {
    fn viewport(&self) -> (f32, f32) {
        let (w, h) = self.client_size();
        (w as f32, h as f32)
    }

    fn tree_dump(&self) -> String {
        match self.cache.node() {
            Some(node) => zephyra_fx::bridge::tree_dump_of(node),
            None => "(还没有布局树——首帧尚未运行)\n".into(),
        }
    }

    fn props_dump(&self, path: &[usize]) -> Option<String> {
        let node = zephyra_fx::bridge::node_at_path(self.cache.node()?, path)?;
        Some(zephyra_fx::bridge::props_dump_of(node))
    }

    fn stats(&self) -> zephyra_fx::bridge::FrameStats {
        self.last_stats.clone()
    }

    fn root(&self) -> Option<&zephyra_core::node::Node> {
        self.cache.node()
    }

    fn rendered_frames(&self) -> u64 {
        self.frames as u64
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<(), String> {
        use winit::dpi::LogicalSize;
        let scale = self.window.scale_factor() as f32;
        let logical_w = ((width as f32 / scale).round() as u32).max(1);
        let logical_h = ((height as f32 / scale).round() as u32).max(1);
        let _ = self
            .window
            .request_inner_size(LogicalSize::new(logical_w, logical_h));
        Ok(())
    }

    fn resources(&mut self) -> Result<String, String> {
        #[cfg(windows)]
        {
            let telemetry = self
                .resource_telemetry
                .get_or_insert_with(zephyra_platform_win::ProcessTelemetry::new);
            let sample = telemetry.sample()?;
            Ok(sample.to_text(telemetry.gpu_error()))
        }
        #[cfg(not(windows))]
        {
            Err("此后端未提供资源遥测（仅 Windows 支持）".into())
        }
    }

    fn inject_hover(&mut self, x: f32, y: f32) {
        let _ = self.on_cursor_moved(x, y);
        self.dirty = true;
        self.sync_input();
    }

    fn inject_click(&mut self, x: f32, y: f32) {
        let _ = self.on_cursor_moved(x, y);
        self.sync_input();
        let _ = self.on_pointer_down();
        self.dirty = true;
        self.sync_input();
        let _ = self.on_pointer_up();
        self.dirty = true;
        self.sync_input();
    }

    fn inject_pointer_down(&mut self) {
        let _ = self.on_pointer_down();
        self.bridge_pointer_pressed = true;
        self.dirty = true;
        self.sync_input();
    }

    fn inject_pointer_up(&mut self) {
        let _ = self.on_pointer_up();
        self.bridge_pointer_pressed = false;
        self.dirty = true;
        self.sync_input();
    }

    fn on_bridge_disconnect(&mut self) {
        if self.bridge_pointer_pressed {
            let _ = self.on_pointer_up();
            self.bridge_pointer_pressed = false;
            self.dirty = true;
            self.sync_input();
        }
    }

    fn profile_start(&mut self, duration_seconds: u64) -> Result<(), String> {
        self.profiler.start(duration_seconds)
    }

    fn profile_report(&mut self) -> Result<String, String> {
        self.profiler.report()
    }

    fn inject_key(&mut self, key: &str) {
        self.pending_text_events
            .extend(zephyra_winit_input::injected_events(key));
        self.dirty = true;
        self.sync_input();
    }

    fn inject_text(&mut self, text: &str) {
        self.pending_text_events
            .extend(zephyra_winit_input::injected_text_events(text));
        self.dirty = true;
        self.sync_input();
    }

    fn inject_scroll(&mut self, x: f32, y: f32, delta_x: f32, delta_y: f32) {
        let _ = self.on_cursor_moved(x, y);
        self.pending_scroll = Some(zephyra_fx::ScrollInput {
            x,
            y,
            delta_x,
            delta_y,
        });
        self.dirty = true;
        self.sync_input();
    }

    fn inject_touch(
        &mut self,
        phase: zephyra_fx::bridge::TouchPhase,
        id: u64,
        x: f32,
        y: f32,
    ) -> Result<(), String> {
        use winit::event::TouchPhase as WPhase;
        let phase = match phase {
            zephyra_fx::bridge::TouchPhase::Down => WPhase::Started,
            zephyra_fx::bridge::TouchPhase::Move => WPhase::Moved,
            zephyra_fx::bridge::TouchPhase::Up => WPhase::Ended,
            zephyra_fx::bridge::TouchPhase::Cancel => WPhase::Cancelled,
        };
        let _ = self.on_touch(phase, id, x, y);
        self.dirty = true;
        self.sync_input();
        Ok(())
    }

    /// 桥 `capturelost <id>`：走 core `CaptureLost`（A06），与 `Cancel` 分开。
    fn inject_capture_lost(&mut self, id: u64) -> Result<(), String> {
        let _ = self.on_capture_lost(id);
        self.dirty = true;
        self.sync_input();
        Ok(())
    }

    /// `stats` 八项触控可观测字段（数据源：`InputRouter::observability()`）。
    fn pointer_observability(&self) -> Option<zephyra_fx::PointerObservability> {
        Some(pointer_observability_of(&self.router))
    }

    fn screenshot(&mut self, _opts: zephyra_fx::bridge::ShotOptions) -> Option<Vec<u8>> {
        // 0×0（最小化）期间没有可呈现的图，读回会拿到悬垂布局的旧 image。
        if self.surface.is_suspended() {
            return None;
        }
        // 先真画一帧再上屏；读回刚呈现的那张交换链图（read_back 自己做布局往返）。
        let _ = self.frame();
        self.present();
        let idx = self.last_presented?;
        let (w, h) = self.surface.extent;
        let dev = lock_device(&self.device);
        // 只等本帧 present 的围栏：整机 device_wait_idle 已被 WP5 移除。
        // 等不到就不读回 —— 交换链图可能还在被 GPU 写。
        if !self.wait_for_last_present_fence(&dev) {
            return None;
        }
        let data = self
            .surface
            .read_back(&dev, *self.surface.images.get(idx)?, w, h)
            .ok()?;
        let px = zephyra_fx::pixels::PixelRead {
            data,
            order: zephyra_fx::pixels::ChannelOrder::Bgra,
            row_pitch: w * 4,
            width: w,
            height: h,
            declared_width: w,
            declared_height: h,
        };
        Some(zephyra_fx::pixels::bmp_bytes(&px, true))
    }
}

/// Vulkan 后端的 [`Backend`] 实现。
///
/// 与两个 Windows 后端同形：共享设备由 `SHARED_DEVICE` 单例保证，`create`
/// 只解析 [`WindowSpec`] 再交给 [`HostWindow::new_lenient_opts`]。
#[derive(Default)]
pub struct VulkanBackend;

impl VulkanBackend {
    /// 建一个后端入口（设备在第一个窗口创建时才真正初始化）。
    pub fn new() -> Self {
        Self
    }
}

impl Backend for VulkanBackend {
    type Window<V: View + 'static> = HostWindow<V>;

    fn create<V: View + 'static>(
        &mut self,
        event_loop: &ActiveEventLoop,
        view: V,
        spec: &WindowSpec,
        handle: WindowHandle,
    ) -> Result<Self::Window<V>, String> {
        let config = zephyra_app_config::load_from_current_dir();
        let opts = spec.resolve(&config);
        let size = opts.size.unwrap_or(DEFAULT_CLIENT_SIZE);
        let mut host = HostWindow::new_lenient_opts(event_loop, view, size, opts);
        host.window_key = handle.key();
        host.renderer.set_window_id(host.window_key.as_u64());
        #[cfg(debug_assertions)]
        if let Some(bridge) = host.bridge.as_mut() {
            bridge.set_window_id(host.window_key.as_u64());
        }
        host.handle = Some(handle);
        Ok(host)
    }
}

impl<V: View + 'static> ApplicationHandler for HostWindow<V> {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {
        let _ = self.start();
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _id: WindowId,
        event: winit::event::WindowEvent,
    ) {
        if self.handle_event(event) == HostEventOutcome::Close {
            event_loop.exit();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let tick = self.tick();
        // 单窗口兼容路径：自己决定控制流。多窗口时这个决定上提到 `WindowSet`
        // （N 个窗口各自设控制流会互相覆盖，最后一个说话的决定整个循环）。
        if tick.busy {
            event_loop.set_control_flow(winit::event_loop::ControlFlow::Poll);
        } else if let Some(wake) = tick.wake_at {
            event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(wake));
        } else {
            event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
        }
    }
}

#[cfg(debug_assertions)]
fn trace_enabled_dev() -> bool {
    matches!(
        std::env::var("ZEPHYRA_TRACE").as_deref(),
        Ok("1") | Ok("true")
    )
}

#[cfg(not(debug_assertions))]
fn trace_enabled_dev() -> bool {
    false
}

fn window_handle_of(window: &Window) -> zephyra_platform::WindowHandle {
    use raw_window_handle::HasWindowHandle;
    let raw = window.window_handle().expect("window handle").as_raw();
    let usize_handle = match raw {
        raw_window_handle::RawWindowHandle::Win32(h) => h.hwnd.get() as usize,
        raw_window_handle::RawWindowHandle::Xlib(h) => h.window as usize,
        raw_window_handle::RawWindowHandle::Xcb(h) => h.window.get() as usize,
        raw_window_handle::RawWindowHandle::Wayland(h) => h.surface.as_ptr() as usize,
        _ => 0,
    };
    zephyra_platform::WindowHandle::from_raw(usize_handle)
}

fn platform_current() -> &'static dyn zephyra_platform::Platform {
    #[cfg(windows)]
    {
        zephyra_platform_win::current()
    }
    // 非 Windows 的目标（Linux / macOS / 其它）统一走 zephyra-platform 的
    // 目标分派 —— 平台实现归平台层管，后端不该在这里再抄一份 cfg 表。
    //
    // ⚠ 这里原先在 Linux 分支写成了 `platform_current()`（自我递归），编译只报
    // unconditional_recursion 警告，运行时第一次建窗口就栈溢出。
    #[cfg(not(windows))]
    {
        zephyra_platform::current()
    }
}

/// 从路由结果里取 `Click` 目标（按下 + 抬起落在同一节点）。
fn click_target(out: &RoutedEvents) -> Option<zephyra_core::id::ElementKey> {
    out.iter().find_map(|e| match e {
        RoutedEvent::Click(key) => Some(key.clone()),
        _ => None,
    })
}

/// 焦点写入的纯函数（宿主方法与测试共用）。
fn apply_click_focus_to(
    focus: &mut FocusState,
    router: &mut InputRouter,
    root: &mut Node,
    out: &RoutedEvents,
    theme: &Theme,
) -> bool {
    let Some(target) = click_target(out) else {
        return false;
    };
    let changed = focus.focus(root, Some(&target), Context::new(theme));
    router.set_focused_key(focus.focused().cloned());
    changed
}

/// 目标是不是可聚焦文本输入（保留树里有 `cursor` 子节点）。
fn touch_focus_is_text(root: &Node, target: &zephyra_core::id::ElementKey, theme: &Theme) -> bool {
    let Some(field) = root.find(target) else {
        return false;
    };
    field.is_focusable(Context::new(theme))
        && field
            .find(&zephyra_core::id::ElementKey::Name("cursor"))
            .is_some()
}

/// core `InputObservability` → 桥 `PointerObservability`，逐字段抄、不造值。
fn pointer_observability_of(router: &InputRouter) -> zephyra_fx::PointerObservability {
    let o = router.observability();
    zephyra_fx::PointerObservability {
        active_pointers: Some(o.active_pointers),
        cancelled_count: Some(o.cancelled_count),
        capture_lost_count: Some(o.capture_lost_count),
        last_gesture: o.last_gesture.map(|g| format!("{g:?}")),
        last_manipulation: o.last_manipulation.map(|m| format!("{m:?}")),
        last_inertia: o.inertia_velocity(),
        focused_key: o.focused_key.as_ref().map(|k| k.to_string()),
        palm_rejected_count: Some(o.palm_rejected_count),
    }
}

#[cfg(test)]
mod platform_dispatch_tests {
    use super::platform_current;

    /// Regression guard for the old Linux branch that called itself: merely
    /// invoking this helper used to overflow the stack on Linux targets.
    /// The test is pure (no GPU, no window) so it runs on every host.
    #[test]
    fn platform_current_dispatches_to_target_impl() {
        let expected = if cfg!(target_os = "linux") {
            "linux"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else if cfg!(windows) {
            "windows"
        } else {
            "stub"
        };
        assert_eq!(platform_current().name(), expected);

        // On non-Windows targets the backend deliberately delegates to the
        // generic dispatcher; the two must resolve to the same implementation.
        #[cfg(not(windows))]
        assert_eq!(
            platform_current().name(),
            zephyra_platform::current().name(),
            "backend platform dispatch must match zephyra-platform::current()"
        );
    }
}

/// WP5 的 GPU-free 状态机单测：全部用 `u64` 假围栏/信号量句柄驱动，
/// 不建窗口、不建设备、不碰真 GPU。
#[cfg(test)]
mod present_sync_tests {
    use super::{interval_allows_present, PresentRing, PRESENT_IN_FLIGHT_CAP};
    use crate::surface::GenerationRetire;
    use std::time::{Duration, Instant};
    use zephyra_core::frame::should_present;

    /// 假分配器：每次「创建对象」都计数，用来证明稳态零创建。
    #[derive(Default)]
    struct FakeAlloc {
        creates: u64,
    }

    impl FakeAlloc {
        fn fence(&mut self) -> u64 {
            self.creates += 1;
            self.creates
        }
        fn semaphore(&mut self) -> u64 {
            self.creates += 1;
            self.creates
        }
    }

    fn ring_with(alloc: &mut FakeAlloc, cap: usize) -> PresentRing<u64, u64> {
        let slots = (0..cap)
            .map(|_| (alloc.fence(), alloc.semaphore()))
            .collect();
        PresentRing::new(slots)
    }

    /// 一次模拟 present：等最老围栏（计一次 wait）→ 退役 → 借新槽 → 标在途。
    ///
    /// 环初值 `pending = None`，故第 1 次 cycle 没有在途提交可等 —— 这正是
    /// 生产 `present()` 的首帧快路径。因此 N 次 cycle 恰好产生 N-1 次围栏等待，
    /// 且结束时仍有一代在途（`in_flight_count() == 1`）。
    fn cycle<F: Copy, S: Copy>(ring: &mut PresentRing<F, S>, waits: &mut u64) -> u64 {
        if let Some((idx, gen)) = ring.oldest_in_flight() {
            let _ = ring.fence_of(idx); // 模拟对该围栏的 wait_for_fences
            *waits += 1;
            assert!(ring.retire(gen).is_some(), "retired generation must exist");
        }
        let (idx, gen) = ring.begin().expect("a free slot must exist");
        let _ = ring.signal_sem_of(idx);
        ring.mark_pending(gen);
        gen
    }

    #[test]
    fn fence_generation_order_is_monotonic() {
        let mut alloc = FakeAlloc::default();
        let mut ring = ring_with(&mut alloc, PRESENT_IN_FLIGHT_CAP);
        let mut waits = 0;
        let mut previous = None;
        for _ in 0..64 {
            let gen = cycle(&mut ring, &mut waits);
            if let Some(prev) = previous {
                assert!(
                    gen > prev,
                    "generation must strictly increase: {prev} -> {gen}"
                );
            }
            previous = Some(gen);
            assert_eq!(ring.oldest_in_flight().map(|(_, g)| g), Some(gen));
            assert_eq!(
                ring.in_flight_count(),
                1,
                "single command buffer => one frame in flight"
            );
        }
        assert_eq!(previous, Some(63));
    }

    #[test]
    fn cleanup_runs_only_for_retired_generations() {
        let mut alloc = FakeAlloc::default();
        let mut ring = ring_with(&mut alloc, PRESENT_IN_FLIGHT_CAP);
        // 连开三代但不退役 —— 模拟 cleanup 落后 2 帧的慢帧场景。
        let mut gens = Vec::new();
        for _ in 0..PRESENT_IN_FLIGHT_CAP {
            let (_, gen) = ring.begin().expect("free slot");
            gens.push(gen);
        }
        assert_eq!(ring.in_flight_count(), PRESENT_IN_FLIGHT_CAP);

        // 槽 i 的假围栏令牌为 2*i+1；只有第 0 个围栏发了信号。
        let retired = ring.retire_signaled(|fence| *fence == 1);
        assert_eq!(retired, vec![gens[0]]);
        assert_eq!(ring.in_flight_count(), PRESENT_IN_FLIGHT_CAP - 1);

        // 没有围栏发信号时，cleanup 什么都不能回收。
        assert!(ring.retire_signaled(|_| false).is_empty());
        assert_eq!(ring.in_flight_count(), PRESENT_IN_FLIGHT_CAP - 1);

        // 全部发信号后，恰好回收其余代次，一个不多一个不少。
        let mut rest = ring.retire_signaled(|_| true);
        rest.sort_unstable();
        let mut expected = gens[1..].to_vec();
        expected.sort_unstable();
        assert_eq!(rest, expected);
        assert_eq!(ring.in_flight_count(), 0);
    }

    #[test]
    fn signal_semaphore_pool_has_bounded_live_count() {
        let mut alloc = FakeAlloc::default();
        let mut ring = ring_with(&mut alloc, PRESENT_IN_FLIGHT_CAP);
        let baseline = alloc.creates;
        assert_eq!(baseline, (2 * PRESENT_IN_FLIGHT_CAP) as u64);
        const CYCLES: u64 = 200;
        let mut waits = 0;
        for _ in 0..CYCLES {
            cycle(&mut ring, &mut waits);
            assert!(ring.len() <= PRESENT_IN_FLIGHT_CAP);
            assert_eq!(
                ring.len(),
                PRESENT_IN_FLIGHT_CAP,
                "live count stays at the cap"
            );
            assert_eq!(
                alloc.creates, baseline,
                "no Vulkan object created in steady state"
            );
        }
        // N 次 present 只有 N-1 次围栏等待：首帧无在途提交，走无等待快路径。
        assert_eq!(waits, CYCLES - 1, "first present waits on no fence");
        assert_eq!(ring.in_flight_count(), 1, "last generation stays in flight");
    }

    #[test]
    fn no_object_created_in_steady_state_present() {
        let mut alloc = FakeAlloc::default();
        let mut ring = ring_with(&mut alloc, PRESENT_IN_FLIGHT_CAP);
        let creates_after_warmup = alloc.creates;
        const CYCLES: u64 = 200;
        let mut waits = 0;
        for _ in 0..CYCLES {
            cycle(&mut ring, &mut waits);
        }
        // 稳态只有 wait / submit / 代次记账，create 计数纹丝不动；首帧快路径
        // 令 N 次 cycle 对应 N-1 次 wait，而不是 N 次。
        assert_eq!(waits, CYCLES - 1, "first present waits on no fence");
        assert_eq!(alloc.creates, creates_after_warmup);
    }

    #[test]
    fn present_decision_matches_wp3_helper() {
        let base = Instant::now();
        let interval = Duration::from_millis(16);
        for (now, last) in [
            (base, None),
            (base + Duration::from_millis(8), Some(base)),
            (base + Duration::from_millis(16), Some(base)),
            (base + Duration::from_millis(100), Some(base)),
        ] {
            assert_eq!(
                interval_allows_present(now, last, interval),
                should_present(now, true, true, last, interval),
            );
        }
        // 即便间隔已满，脏标志与可见性仍由 WP3 的纯函数一票否决。
        assert!(!should_present(
            base + interval,
            false,
            true,
            Some(base),
            interval
        ));
        assert!(!should_present(
            base + interval,
            true,
            false,
            Some(base),
            interval
        ));
    }

    #[test]
    fn first_present_uses_no_wait_fast_path_and_slots_rotate() {
        let mut alloc = FakeAlloc::default();
        let mut ring = ring_with(&mut alloc, PRESENT_IN_FLIGHT_CAP);
        assert_eq!(ring.oldest_in_flight(), None, "first frame must not wait");
        let mut seen = Vec::new();
        for _ in 0..(2 * PRESENT_IN_FLIGHT_CAP) {
            if let Some((idx, gen)) = ring.oldest_in_flight() {
                let _ = ring.fence_of(idx);
                ring.retire(gen);
            }
            let (idx, gen) = ring.begin().expect("free slot");
            seen.push(ring.fence_of(idx));
            ring.mark_pending(gen);
        }
        assert_eq!(seen, vec![1, 3, 5, 1, 3, 5]);
        for pair in seen.windows(2) {
            assert_ne!(
                pair[0], pair[1],
                "fence must rotate, never reuse back-to-back"
            );
        }
    }

    /// 提交失败后绝不 `mark_pending`：否则下一帧会等一个永远不会发信号的围栏。
    /// `abandon()` 把槽放回空闲集合，代次继续单调，不会卡住环。
    #[test]
    fn failed_submit_abandons_slot_without_marking_pending() {
        let mut alloc = FakeAlloc::default();
        let mut ring = ring_with(&mut alloc, PRESENT_IN_FLIGHT_CAP);
        let (idx, gen) = ring.begin().expect("free slot");
        assert_eq!(gen, 0);
        assert_eq!(ring.pending_generation(), None);
        assert!(ring.oldest_in_flight().is_none());

        // 模拟 queue_submit 返回 Err：撤销这次 begin，不登记 pending。
        assert!(ring.abandon(gen));
        assert_eq!(ring.in_flight_count(), 0);
        assert!(!ring.abandon(gen), "重复 abandon 必须是空操作");

        // 下一次 present 仍能拿到空槽，且代次单调递增。
        let (next_idx, next_gen) = ring.begin().expect("slot was released");
        assert_eq!(next_gen, 1);
        assert_ne!(next_idx, idx, "轮转游标继续前进");
        ring.mark_pending(next_gen);
        assert_eq!(ring.pending_generation(), Some(1));
        assert_eq!(ring.oldest_in_flight(), Some((next_idx, 1)));
    }

    /// resize 的同步状态机：wait 失败 → 延迟资源一个都不回收；wait 成功 →
    /// 该代次及更早的条目全部回收，且不会重复回收。
    #[test]
    fn resize_defer_survives_failed_wait_then_releases_on_confirm() {
        let mut queue = GenerationRetire::<u64>::new();
        let mut destroyed = Vec::new();
        // 窗口 resize 时最后一次提交是第 4 代：旧 fb / 视图挂到它之后。
        queue.defer(4, 40, |_| panic!("围栏未确认"));
        queue.defer(4, 41, |_| panic!("围栏未确认"));

        // 模拟 wait 失败：不 retire、不 drain。
        assert_eq!(queue.len(), 2);
        assert!(destroyed.is_empty());

        // 下一帧 wait 成功，确认第 4 代。
        assert_eq!(queue.drain_through(4, |h| destroyed.push(h)), vec![4, 4]);
        assert_eq!(destroyed, vec![40, 41]);
        assert!(queue.is_empty());

        // 恢复 resize：此时没有在途提交，"已确认代次立即回收"路径生效。
        queue.defer(4, 99, |h| destroyed.push(h));
        assert_eq!(destroyed, vec![40, 41, 99]);
    }
}
