//! Instance / Device / Queue / Surface 的生命周期 —— 对应 Windows 那边
//! `zephyra-winit-d3d12::surface` 的角色，但用**裸 Vulkan(ash)** 实现。
//!
//! # 与 wgpu 版的差异
//!
//! wgpu 呈现路径把设备+队列+swapchain 合在一个结构里，因为 wgpu 的 `Device`/`Queue`
//! 是不可分割的一对。裸 Vulkan 这边拆成
//! 进程级 [`Device`]（`ash::Instance` + `ash::Device` + `vk::Queue` + 命令池）与
//! 每窗口 [`Surface`]（`VkSurfaceKHR` + `VkSwapchainKHR` + 格式）——多窗口下
//! 前者只能有一份，后者必须每个窗口一份。
//!
//! # 平台 surface
//!
//! - Linux：**Wayland surface only**（WSLg 原生合成路径；实测避开 X11 + libxkbcommon-x11）。
//!   `current_extent` 在 Wayland 上可为 `u32::MAX`，extent 由应用给（`window.inner_size()`）。
//!   X11（`VK_KHR_xlib_surface` / `VK_KHR_xcb_surface`）**尚未接**：winit 给出 X11 handle 时
//!   `wayland_handles()` 会明确报错，而不是静默建出错误的 surface。
//! - Windows：**Win32 surface**（`VK_KHR_win32_surface`），使本 crate 在当前 Windows Vulkan 环境可运行。
//! - macOS：**未实现 GPU surface**。窗口（winit/AppKit）能建，但这里没有
//!   `VK_EXT_metal_surface` / `VK_MVK_macos_surface` 的扩展选择与句柄转换，
//!   [`Surface::new`] 会返回明确错误。MoltenVK 也可用于别的程序，本 crate 没接；
//!   也没有独立的 Metal 渲染后端。见 `docs/CROSS_PLATFORM_STATUS.md`。

use std::fmt;
use std::sync::{Arc, Mutex};

use ash::vk;
use winit::window::Window;

/// 渲染失败。**不带**平台错误码回码 —— 回码属于 `docs/dev-log/`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceError {
    what: &'static str,
    detail: String,
}

impl SurfaceError {
    pub fn new(what: &'static str, detail: impl Into<String>) -> Self {
        Self {
            what,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for SurfaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.what, self.detail)
    }
}

impl std::error::Error for SurfaceError {}

// ─────────────────────────── WP4：可复用对象池 ───────────────────────────
//
// 对应 Chromium `vulkan_swap_chain.h:115-122,152-157,198-204` 的
// per-image 信号量池，以及 `mappable_buffer_ahb.cc:101-104` 的 pooled
// staging。两者的共同点：对象在「每帧/每次捕获」这个固定节奏上以**相同参数**
// 创建，所以应当由池持有、借出、归还，而不是在热点路径上 create/destroy。

/// acquire 信号量的额外余量：一帧已经 acquire、但调用方尚未归还时，下一帧
/// 仍要能立刻拿到信号量，不必为这种短暂的 in-flight 重叠反复新建对象。
const ACQUIRE_SEMAPHORE_SLACK: usize = 2;

/// 与句柄类型无关的有界复用池。
///
/// 池**只在对象空闲时持有所有权**：`try_lease` 之后句柄归调用方，直到
/// `release` 才回到池里。创建 / 销毁通过闭包交给调用方完成 —— 状态机本身
/// 完全不碰 Vulkan，因此可以在无设备环境下做确定性单测（见文件末尾 `tests`）。
///
/// # 归还语义（为什么 `drain_idle` 只销毁空闲对象）
///
/// 租出的句柄属于调用方。Linux 的 GPU 测试
/// （`renderer_tests.rs:339-341`）会自己 `destroy_semaphore(wait_sem)`；
/// 那条路径从不归还，因此池在析构时必须**只**销毁自己持有的空闲对象，
/// 否则会 double-free。生产侧由宿主要在 present 之后归还（见
/// [`Surface::return_acquire_semaphore`]）。
#[derive(Debug)]
struct ReusablePool<H> {
    /// 可立即租出的空闲句柄。
    idle: Vec<H>,
    /// 已租出、尚未归还的句柄数。
    leased: usize,
    /// 池创建且仍在跟踪的句柄总数（空闲 + 租出）。
    live: usize,
    /// 空闲对象保留上限；归还时超出此数的对象立即销毁。
    capacity: usize,
}

impl<H> ReusablePool<H> {
    fn new(capacity: usize) -> Self {
        Self {
            idle: Vec::new(),
            leased: 0,
            live: 0,
            capacity,
        }
    }

    /// 租一个句柄：优先复用空闲对象，没有空闲对象时才调用 `create`。
    fn try_lease<E>(&mut self, create: impl FnOnce() -> Result<H, E>) -> Result<H, E> {
        if let Some(handle) = self.idle.pop() {
            self.leased += 1;
            Ok(handle)
        } else {
            let handle = create()?;
            self.live += 1;
            self.leased += 1;
            Ok(handle)
        }
    }

    /// 归还租出的句柄：容量内留在池里，超出容量则立刻销毁。
    fn release(&mut self, handle: H, destroy: impl FnOnce(H)) {
        debug_assert!(self.leased > 0, "归还了未租出的句柄");
        self.leased = self.leased.saturating_sub(1);
        if self.idle.len() < self.capacity {
            self.idle.push(handle);
        } else {
            destroy(handle);
            self.live = self.live.saturating_sub(1);
        }
    }

    /// 调整空闲上限并销毁超出的空闲对象（resize 后图像数变化时用）。
    fn set_capacity(&mut self, capacity: usize, mut destroy: impl FnMut(H)) {
        self.capacity = capacity;
        while self.idle.len() > self.capacity {
            if let Some(handle) = self.idle.pop() {
                destroy(handle);
                self.live = self.live.saturating_sub(1);
            }
        }
    }

    /// 销毁全部**空闲**句柄。租出的句柄归调用方所有，池不碰。
    fn drain_idle(&mut self, mut destroy: impl FnMut(H)) {
        for handle in self.idle.drain(..) {
            destroy(handle);
            self.live = self.live.saturating_sub(1);
        }
    }

    #[cfg(test)]
    fn lease(&mut self, create: impl FnOnce() -> H) -> H {
        self.try_lease(|| Ok::<H, std::convert::Infallible>(create()))
            .expect("infallible")
    }

    #[cfg(test)]
    fn live(&self) -> usize {
        self.live
    }
    #[cfg(test)]
    fn leased(&self) -> usize {
        self.leased
    }
    #[cfg(test)]
    fn idle(&self) -> usize {
        self.idle.len()
    }
    #[cfg(test)]
    fn capacity(&self) -> usize {
        self.capacity
    }
}

/// 单枚围栏的等待上限（10 秒）。提交失败时围栏**永远**不会发信号 —— 绝不能
/// 用 `u64::MAX` 去等它（那正是「下一帧永久卡死」的根因）。正常帧远快于这个
/// 上限，超时即按设备丢失处理：不退役、不回收、不复用命令缓冲。
pub(crate) const FENCE_WAIT_TIMEOUT_NS: u64 = 10_000_000_000;

/// CPU 侧的「按代次延迟销毁」状态机。
///
/// 一个资源若被第 `g` 次提交引用，就必须等第 `g` 次提交的围栏**确认发信号**
/// 之后才能销毁。本结构只持有泛型句柄与它依赖的代次，真正的 `vkDestroy*`
/// 交给调用方的闭包；因此完全不碰 Vulkan，可在无 GPU 环境下做确定性单测。
///
/// # 不变量
///
/// - `defer(g, ..)` 之后，条目只在 `drain_through(k)` 且 `k >= g` 时才回收；
/// - `retired_through` 单调，重复 / 倒退的 `drain_through` 是空操作（幂等）；
/// - `drain_all` 只用于停机路径：调用方必须已经等过相关围栏。
#[derive(Debug)]
pub(crate) struct GenerationRetire<R> {
    entries: Vec<(u64, R)>,
    retired_through: Option<u64>,
}

impl<R> Default for GenerationRetire<R> {
    fn default() -> Self {
        Self::new()
    }
}

impl<R> GenerationRetire<R> {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::new(),
            retired_through: None,
        }
    }

    /// 把资源排到「第 `after_generation` 次提交结束」之后销毁。
    ///
    /// 若该代次已经确认完成，就不必排队，经 `destroy` 立即回收。
    pub(crate) fn defer(&mut self, after_generation: u64, resource: R, destroy: impl FnOnce(R)) {
        if self.retired_through.is_some_and(|r| after_generation <= r) {
            destroy(resource);
        } else {
            self.entries.push((after_generation, resource));
        }
    }

    /// 围栏确认第 `generation` 次提交（及其之前）已完成：回收所有依赖代次
    /// `<= generation` 的资源，返回被回收的代次列表。
    pub(crate) fn drain_through(
        &mut self,
        generation: u64,
        mut destroy: impl FnMut(R),
    ) -> Vec<u64> {
        if self.retired_through.is_some_and(|r| generation <= r) {
            return Vec::new();
        }
        let mut drained = Vec::new();
        let mut kept = Vec::with_capacity(self.entries.len());
        for (gen, resource) in self.entries.drain(..) {
            if gen <= generation {
                destroy(resource);
                drained.push(gen);
            } else {
                kept.push((gen, resource));
            }
        }
        self.entries = kept;
        self.retired_through = Some(generation);
        drained
    }

    /// 停机路径：回收全部条目。调用方必须先等过相关围栏。
    pub(crate) fn drain_all(&mut self, mut destroy: impl FnMut(R)) -> Vec<u64> {
        let mut drained = Vec::with_capacity(self.entries.len());
        for (gen, resource) in self.entries.drain(..) {
            destroy(resource);
            drained.push(gen);
        }
        drained
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
    #[cfg(test)]
    fn retired_through(&self) -> Option<u64> {
        self.retired_through
    }
}

/// 读回 staging 的足迹：缓冲按多大的行距 / 总字节数分配。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StagingFootprint {
    /// 每行字节数（= `buffer_row_length * 4`）。
    row_pitch: u32,
    /// 缓冲总容量（字节）。
    byte_width: vk::DeviceSize,
}

/// 纯判断：缓存的 staging 能否服务新的 `(width, height)` 捕获。
///
/// 与 D3D12 的 `readback_can_reuse`（`zephyra-winit-d3d12/src/swapchain.rs:45-55`）
/// 使用同一个真值表，连 `pitch * (h - 1) + width * 4` 的边界都一致 —— 用
/// `byte_width >= pitch * h` 判断会因为最后一行 padding 而否定每一块缓存，
/// 把缓存悄悄退化成「每次捕获都分配」（那正是 D3D12 连续截图 OOM 的根因）。
fn readback_can_reuse(
    cached_row_pitch: u32,
    cached_byte_width: vk::DeviceSize,
    needed_row_pitch: u32,
    width: u32,
    height: u32,
) -> bool {
    let tight = u64::from(width) * 4;
    let needed = u64::from(cached_row_pitch) * u64::from(height.saturating_sub(1)) + tight;
    cached_row_pitch >= needed_row_pitch && cached_byte_width >= needed
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagingDecision {
    Reuse,
    Allocate { footprint: StagingFootprint },
}

/// 决策纯函数：复用旧 staging，还是按新足迹分配一套新的。
fn staging_decision(cached: Option<StagingFootprint>, w: u32, h: u32) -> StagingDecision {
    let needed = StagingFootprint {
        row_pitch: w.saturating_mul(4),
        byte_width: u64::from(w) * u64::from(h) * 4,
    };
    match cached {
        Some(c) if readback_can_reuse(c.row_pitch, c.byte_width, needed.row_pitch, w, h) => {
            StagingDecision::Reuse
        }
        _ => StagingDecision::Allocate { footprint: needed },
    }
}

/// `VkBufferImageCopy` 的拷贝区参数。显式写出 `bufferRowLength` /
/// `bufferImageHeight`，让「新视口的行距传到拷贝区」成为可单测的纯数据，
/// 而不是藏在 Vulkan 调用里。单位为 texel（B8G8R8A8 每 texel 4 字节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CopyExtent {
    buffer_row_length: u32,
    buffer_image_height: u32,
    width: u32,
    height: u32,
}

fn copy_extent(w: u32, h: u32) -> CopyExtent {
    CopyExtent {
        buffer_row_length: w,
        buffer_image_height: h,
        width: w,
        height: h,
    }
}

impl CopyExtent {
    #[cfg(test)]
    fn byte_pitch(self) -> u32 {
        self.buffer_row_length * 4
    }
}

/// 布局往返的两道 barrier：`PRESENT_SRC → TRANSFER_SRC_OPTIMAL → PRESENT_SRC`。
/// 抽成纯函数，使「复用路径仍然发出两道 barrier」可在无 GPU 环境断言。
fn readback_barriers(image: vk::Image) -> (vk::ImageMemoryBarrier, vk::ImageMemoryBarrier) {
    let range = vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    };
    let to_transfer = vk::ImageMemoryBarrier::builder()
        .src_access_mask(vk::AccessFlags::MEMORY_READ)
        .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
        .old_layout(vk::ImageLayout::PRESENT_SRC_KHR)
        .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(range)
        .build();
    let to_present = vk::ImageMemoryBarrier::builder()
        .src_access_mask(vk::AccessFlags::TRANSFER_READ)
        .dst_access_mask(vk::AccessFlags::MEMORY_READ)
        .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
        .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(range)
        .build();
    (to_transfer, to_present)
}

/// 跨捕获缓存的读回资源：buffer + memory + command buffer + fence。
/// 只在 `Surface` 内持有，不泄漏到其它后端。
struct CachedStaging {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    footprint: StagingFootprint,
    /// 上次提交尚未经围栏确认完成。true 时**不得**重录 cmd，也不得销毁这套
    /// 资源；下一次读回 / Drop 会先等该围栏（有上限），再继续。
    busy: bool,
}

impl CachedStaging {
    /// 所有对象都在 `Surface::drop` / `resize` / 足迹变大时销毁。
    /// 调用方必须先保证 `fence` 已发信号（见 `busy`）。
    fn destroy(self, device: &ash::Device, command_pool: vk::CommandPool) {
        unsafe {
            device.destroy_fence(self.fence, None);
            device.free_command_buffers(command_pool, &[self.cmd]);
            device.destroy_buffer(self.buffer, None);
            device.free_memory(self.memory, None);
        }
    }
}

// ─────────────────────────── 验证层（ZEPHYRA_VK_DEBUG=1） ───────────────────────────

/// 验证层报上来的一条消息。
///
/// # 为什么没有「消息 ID」
///
/// D3D12 那边返回 ID 是为了让调用方**按消息**豁免（有的机器上某条消息是已知
/// 无害的）。Vulkan 侧没有等价的稳定数字 ID（`message_id_number` 是各实现自己
/// 编的号，跨层版本会变），所以豁免只能按**文本**做 —— 门禁因此只断言
/// 「ERROR 级为空」，不预设任何豁免。
#[derive(Debug, Clone)]
pub struct DebugMessage {
    pub severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    pub message_type: vk::DebugUtilsMessageTypeFlagsEXT,
    /// 消息 ID 号（各实现自定，仅用于人读）。
    pub id_number: i32,
    pub text: String,
}

/// 验证层的消息收集器。`ZEPHYRA_VK_DEBUG=1` 时挂在 [`Device`] 上。
///
/// # 为什么是「收集」而不是「打印」
///
/// 与 D3D11 / D3D12 的调试层同一条教训：**消息是排队的**，回调错过了就再也没有
/// 第二次。Vulkan 的 `VK_EXT_debug_utils` 信使把消息推给我们的回调，而回调里
/// 只能做「收进来」这一件事 —— 打印交给 `drain`，断言交给门禁。
///
/// # 为什么 sink 是 `Arc<Mutex<..>>`
///
/// 验证层的回调可能来自**任何线程**（驱动自己起的工作线程），且同一进程里
/// 多个设备实例会共享同一个 layer。`Send + Sync` 的收集器是唯一安全形状。
pub struct DebugState {
    sink: Arc<Mutex<Vec<DebugMessage>>>,
    // 下面两个字段「没人读」是**故意的**：本 crate 的 Device 没有 Drop（进程级
    // 对象，统一靠进程退出回收，见 `Device::entry` 的同款处理）。它们存在的意义
    // 是持有句柄 —— 信使必须比 instance 活得短，而这里「谁都不手动销毁」，
    // 于是持有即为保活；真要显式销毁时（例如测试里建销多个设备）也从这两个
    // 字段拿句柄。
    #[allow(dead_code, reason = "只为持有信使句柄（销毁时要经它）")]
    utils: ash::extensions::ext::DebugUtils,
    #[allow(dead_code, reason = "只为持有信使句柄")]
    messenger: vk::DebugUtilsMessengerEXT,
}

impl DebugState {
    /// 取走并清空已收集的消息（与 D3D12 的 `DebugInfo::drain` 同语义）。
    pub fn drain(&self) -> Vec<DebugMessage> {
        // ⚠ 不用 `unwrap()`：回调在 FFI 边界上，panic 穿过去是 abort。
        // 万一持锁的线程正在 panic，也把数据拿出来，别把调用方一起拖下水。
        self.sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain(..)
            .collect()
    }

    /// ERROR 级消息的文本（门禁断言用；WARNING / INFO 留给 `drain` 看全量）。
    ///
    /// 判据用 `contains` 而不是裸比数字：回调给的就是单独一位 severity，
    /// 而 ash 的 Flags 没公开 `.0`（且「ERROR 及更糟」的方向在 Vulkan 侧
    /// 没有 D3D 那个越发越轻的陷阱 —— 这里 VERBOSE < INFO < WARNING < ERROR，
    /// 回调只会带一位，`contains(ERROR)` 即精确命中）。
    pub fn errors(&self) -> Vec<String> {
        self.drain()
            .into_iter()
            .filter(|m| {
                m.severity
                    .contains(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR)
            })
            .map(|m| m.text)
            .collect()
    }

    /// 把已收集的消息打到 stderr（含 INFO / WARNING 全量）。
    pub fn dump(&self) {
        for m in self.drain() {
            eprintln!(
                "[vk] {:?} {:?} #{} {}",
                m.severity, m.message_type, m.id_number, m.text
            );
        }
    }
}

impl fmt::Debug for DebugState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = self
            .sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len();
        f.debug_struct("DebugState").field("pending", &n).finish()
    }
}

/// `VK_EXT_debug_utils` 的信使回调。
///
/// ⚠ **绝不能 panic**：它在 FFI 边界上被驱动调用，panic 穿出去是进程 abort。
/// 所以持锁用 `unwrap_or_else(into_inner)`，字符串转换用 `from_utf8_lossy`。
/// 签名是 `unsafe extern "system"`（ash 的 `PFN_vkDebugUtilsMessengerCallbackEXT`
/// 就是这么定的）—— 本函数体自身不碰任何裸指针之外的东西，unsafe 只用于
/// 满足类型。
///
/// 返回 `FALSE`（不抛 `VK_ERROR_VALIDATION_FAILED_EXT`）：本后端的策略是
/// 「收集 + 门禁断言」，不是「第一条错误就炸」—— 后者会把一次 run 的信息量
/// 砍成一条，而排队消息的后半常常才是根因（D3D11 那边同一条教训）。
unsafe extern "system" fn debug_messenger_callback(
    severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    message_type: vk::DebugUtilsMessageTypeFlagsEXT,
    callback_data: *const vk::DebugUtilsMessengerCallbackDataEXT,
    user_data: *mut std::ffi::c_void,
) -> vk::Bool32 {
    if callback_data.is_null() {
        return vk::FALSE;
    }
    let data = unsafe { &*callback_data };
    let text = if data.p_message.is_null() {
        String::new()
    } else {
        // `p_message` 以 NUL 结尾（规范如此），但长度没给 —— 只能自己数。
        let mut n = 0usize;
        while unsafe { *data.p_message.add(n) } != 0 && n < 1 << 16 {
            n += 1;
        }
        String::from_utf8_lossy(unsafe {
            std::slice::from_raw_parts(data.p_message.cast::<u8>(), n)
        })
        .into_owned()
    };
    let msg = DebugMessage {
        severity,
        message_type,
        id_number: data.message_id_number,
        text,
    };
    if !user_data.is_null() {
        // user_data 指向 `DebugState` 建时 `Box::into_raw` 出来的 Arc 克隆。
        let sink = unsafe { &*user_data.cast::<Arc<Mutex<Vec<DebugMessage>>>>() };
        sink.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(msg);
    }
    vk::FALSE
}

/// 进程级 GPU 设备：instance + 物理设备 + 逻辑设备 + 队列 + 命令池。
///
/// # 为什么设备与 surface 分开
///
/// 多窗口下 **surface / swapchain 是每窗口一份**，而 instance / device / queue
/// 全进程只有一份。合在一个 `Device` 里会让第二个窗口只能「再建一个 device」——
/// 那是另一个 GPU 上下文，纹理、管线、描述符全都不共享，跨窗口共享状态就没了。
///
/// `format` 放在 [`Surface`] 而不是这里：管线把格式烤进 `VkPipeline`，而管线是
/// 每窗口一套（见 `Renderer` 的文档），格式跟着 surface 走。
pub struct Device {
    // ⚠⚠ **Entry 必须随 Device 活着**：ash::Entry 持有 libloading::Library（dlopen 的
    // libvulkan 句柄），drop 时 dlclose —— 之后 Instance/Device 函数表里的所有
    // 指针都指向已卸载的代码。症状不是「第一个调用就崩」而是**随机崩**：
    // Linux 的延迟卸载让前面的调用碰巧成功，直到某一次踩到被回收的内存。
    // 本机实测：demo 在「建顶点缓冲的 vkAllocateMemory」处 segfault，而它之前的
    // 五个调用全部成功 —— 与「库已卸载但页还在」的行为完全吻合。
    //
    // （探针不崩的原因：entry 在 main 里，活到进程结束。）
    #[allow(dead_code, reason = "只为持有 libvulkan 的 dlopen 句柄")]
    entry: ash::Entry,
    pub(crate) instance: ash::Instance,
    pub(crate) device: ash::Device,
    pub(crate) queue: vk::Queue,
    pub(crate) physical: vk::PhysicalDevice,
    /// 只为持有所有权（loader 对象必须活到 Instance/Device 之后）。
    #[allow(dead_code, reason = "只为持有所有权")]
    pub(crate) queue_family: u32,
    pub(crate) khr_surface: ash::extensions::khr::Surface,
    /// 只为持有所有权：建 surface 要经它，Instance 销毁之前不能 drop。
    #[cfg(target_os = "linux")]
    #[allow(dead_code, reason = "只为持有所有权")]
    pub(crate) khr_wayland: ash::extensions::khr::WaylandSurface,
    #[cfg(windows)]
    #[allow(dead_code, reason = "只为持有所有权")]
    pub(crate) khr_win32: ash::extensions::khr::Win32Surface,
    pub(crate) khr_swapchain: ash::extensions::khr::Swapchain,
    /// MSAA 采样数。放在设备上而不是窗口上：`ZEPHYRA_MSAA` 是进程级变量，
    /// 让两个窗口取到不同采样数会让共享的图集/纹理无法互认。
    pub(crate) msaa_samples: vk::SampleCountFlags,
    /// 一次性命令池（读回 / 纹理上传等）。与 Device 同寿命。
    pub(crate) command_pool: vk::CommandPool,
    /// 验证层收集器（`ZEPHYRA_VK_DEBUG=1` 时挂上）。
    ///
    /// ⚠ 与两个 Windows 后端同一语义：没开调试层时**不是错误**，只是问不到
    /// 原因 —— 门禁在那种机器上必须能优雅跳过（`debug()` 回 `None`）。
    pub(crate) debug: Option<DebugState>,
}

// ⚠ 手写 `Send`：字段全是「句柄 + 函数表」。Vulkan 允许同一 device / queue 被
// 多线程使用（提交由驱动串行化），而本仓的跨线程访问全部经 `Mutex<Shared>`
// 加锁。`ash` 的扩展结构体里存裸句柄，不会自动 `Send`，这里显式声明。
unsafe impl Send for Device {}

/// 一个窗口的 surface + swapchain。
///
/// # 为什么 `format` 在这里
///
/// 管线把颜色格式烤进 `VkPipeline`（render pass 的附件格式），而 `Renderer` 是
/// **每窗口一份**（MSAA 目标、离屏 RT、顶点缓冲都与窗口尺寸/内容绑定）。格式
/// 跟着 surface 走，就不会出现「两个窗口格式不同却共用管线」。
pub struct Surface {
    /// 销毁 surface 要用 instance（`khr_surface` 内部持有它）。
    khr_surface: ash::extensions::khr::Surface,
    /// 销毁 swapchain 要用 device（`khr_swapchain` 内部持有它）。
    khr_swapchain: ash::extensions::khr::Swapchain,
    pub(crate) surface: vk::SurfaceKHR,
    pub(crate) swapchain: vk::SwapchainKHR,
    pub(crate) images: Vec<vk::Image>,
    pub(crate) format: vk::Format,
    pub(crate) extent: (u32, u32),
    pub(crate) present_mode: vk::PresentModeKHR,
    /// `Resized(0,0)` 期间为 true：没有可用的交换链图，禁止 acquire / present。
    /// 旧交换链句柄仍被持有（对称地在恢复时销毁），所以 Drop 不会重复释放。
    suspended: bool,
    /// 等待所属代次围栏后再销毁的旧交换链。resize 时必须先把它从字段里摘掉，
    /// 再入队 —— 否则 Drop 会二次销毁同一个句柄。
    retired_swapchains: GenerationRetire<vk::SwapchainKHR>,
    pub(crate) device_dead: bool,
    /// WP4：`acquire()` 租出的信号量池。容量为图像数 + [`ACQUIRE_SEMAPHORE_SLACK`]。
    /// `Drop` 时没有 `&Device` 可用，故用 `Mutex` 做内部可变性（`Surface` 的办法都是 `&self`）。
    acquire_pool: Mutex<ReusablePool<vk::Semaphore>>,
    /// WP4：跨捕获复用的读回 staging（buffer + memory + cmd + fence）。
    staging: Mutex<Option<CachedStaging>>,
    /// WP4：释放池对象用的裸设备句柄 / 命令池（`Drop` 里拿不到 `&Device`）。
    ash_device: ash::Device,
    command_pool: vk::CommandPool,
}

impl fmt::Debug for Surface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Surface")
            .field("format", &self.format)
            .field("extent", &self.extent)
            .field("dead", &self.device_dead)
            .finish()
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // WP4：先释放池对象，再拆交换链 / surface。池只销毁自己持有的空闲
        // 信号量；租出未归还的属于调用方（见 `ReusablePool` 文档）。
        {
            let mut guard = self
                .staging
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut safe_to_destroy = true;
            if let Some(s) = guard.as_mut() {
                // 读回有自己的围栏；若上次提交还没确认完成，先等（有上限）。
                // 等不到就放弃这套资源（进程退出时统一回收），绝不拿在途的
                // buffer / cmd 去 vkDestroy*。
                if s.busy {
                    safe_to_destroy = unsafe {
                        self.ash_device
                            .wait_for_fences(&[s.fence], true, FENCE_WAIT_TIMEOUT_NS)
                            .is_ok()
                    };
                    if safe_to_destroy {
                        s.busy = false;
                    }
                }
            }
            if safe_to_destroy {
                if let Some(staging) = guard.take() {
                    staging.destroy(&self.ash_device, self.command_pool);
                }
            }
        }
        {
            let mut pool = self
                .acquire_pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let device = self.ash_device.clone();
            pool.drain_idle(|sem| unsafe { device.destroy_semaphore(sem, None) });
        }
        // ⚠ 必须先于 `Device` 析构：`HostWindow` 里 `surface` 声明在共享设备之前
        // （字段按声明顺序析构）。顺序反了就是「拿已销毁的 instance 去 destroy」。
        unsafe {
            // 延迟队列里的旧交换链：正常路径由宿主在围栏确认后 drain 掉，
            // 这里是兜底（例如 surface 单独析构）。先队列、后当前句柄，
            // 每个句柄只会被销毁一次（resize 时已经从字段里摘掉）。
            let khr = &self.khr_swapchain;
            self.retired_swapchains
                .drain_all(|sc| khr.destroy_swapchain(sc, None));
            if self.swapchain != vk::SwapchainKHR::null() {
                khr.destroy_swapchain(self.swapchain, None);
                self.swapchain = vk::SwapchainKHR::null();
            }
            self.images.clear();
            if self.surface != vk::SurfaceKHR::null() {
                self.khr_surface.destroy_surface(self.surface, None);
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "renderer_tests.rs"]
mod renderer_tests;

impl Device {
    /// 建设备、队列与命令池。
    ///
    /// # 为什么不需要窗口
    ///
    /// 多窗口共享同一个设备，因此选物理设备时**不能**用某个窗口的 surface 去
    /// 校验 present 支持。这里只挑「有 graphics 队列」的物理设备；present 支持
    /// 由 [`Surface::new`] 逐窗口校验（见那里「第二个窗口 present 不了」的注释）。
    ///
    /// `ZEPHYRA_VK_DEBUG=1` 时开 Khronos 验证层（`VK_LAYER_KHRONOS_validation`）
    /// 并挂 `VK_EXT_debug_utils` 信使 —— 与两个 Windows 后端同一约定
    /// （`ZEPHYRA_D3D_DEBUG` / `ZEPHYRA_D3D12_DEBUG`）。层或扩展**装不上时静默
    /// 继续**（`debug` 留 `None`）：没装 LunarG SDK 的机器不该因此起不来，
    /// 只是那条机器上验证门禁会跳过。
    pub fn new() -> Result<Self, SurfaceError> {
        // ── instance ──
        let entry = unsafe { ash::Entry::load() }
            .map_err(|e| SurfaceError::new("dlopen libvulkan", e.to_string()))?;
        let app_name = std::ffi::CString::new("zephyra-vulkan").unwrap();
        // 验证层开关。必须在**建 instance 之前**定：层与扩展都是创建时参数，
        // 事后无法追加（与 D3D11/12 的调试层同一个约束）。
        let debug_on = std::env::var("ZEPHYRA_VK_DEBUG").as_deref() == Ok("1");
        let mut ext_names: Vec<std::ffi::CString> =
            vec![std::ffi::CString::new("VK_KHR_surface").unwrap()];
        #[cfg(target_os = "linux")]
        ext_names.push(std::ffi::CString::new("VK_KHR_wayland_surface").unwrap());
        #[cfg(windows)]
        ext_names.push(std::ffi::CString::new("VK_KHR_win32_surface").unwrap());
        // macOS 这里只启用 VK_KHR_surface：WSI 的具体扩展（VK_EXT_metal_surface /
        // VK_MVK_macos_surface）尚未接入，Surface::new 会直接返回「未实现」。
        // 不假装支持一个没有对应 surface 创建路径的扩展。
        let layer_name = std::ffi::CString::new("VK_LAYER_KHRONOS_validation").unwrap();
        let validation_available = debug_on
            && entry
                .enumerate_instance_layer_properties()
                .map(|ls| {
                    ls.iter().any(|l| {
                        unsafe { std::ffi::CStr::from_ptr(l.layer_name.as_ptr()) }.to_bytes()
                            == b"VK_LAYER_KHRONOS_validation"
                    })
                })
                .unwrap_or(false);
        if debug_on {
            ext_names.push(std::ffi::CString::new("VK_EXT_debug_utils").unwrap());
            if !validation_available {
                eprintln!(
                    "[vk] ZEPHYRA_VK_DEBUG=1 but VK_LAYER_KHRONOS_validation not found; continuing without validation layer"
                );
            }
        }
        let ext_ptrs: Vec<*const std::ffi::c_char> = ext_names.iter().map(|e| e.as_ptr()).collect();
        // ⚠ `ApplicationInfo` 与层指针数组必须是**命名绑定**：builder 借的是它们的
        // 地址，链在临时值上时活不到 `create_instance`（E0716）。
        let app_info = vk::ApplicationInfo::builder()
            .application_name(app_name.as_c_str())
            .application_version(vk::make_api_version(0, 1, 0, 0))
            .api_version(vk::API_VERSION_1_1)
            .build();
        let layer_ptrs = [layer_name.as_ptr()];
        let mut info = vk::InstanceCreateInfo::builder()
            .application_info(&app_info)
            .enabled_extension_names(&ext_ptrs);
        if validation_available {
            info = info.enabled_layer_names(&layer_ptrs);
        }
        let built = info.build();
        let instance = match unsafe { entry.create_instance(&built, None) } {
            Ok(i) => i,
            Err(e) if validation_available => {
                eprintln!("[vk] enabling VK_LAYER_KHRONOS_validation failed ({e}); retrying without validation layer");
                let info2 = vk::InstanceCreateInfo::builder()
                    .application_info(&app_info)
                    .enabled_extension_names(&ext_ptrs)
                    .build();
                unsafe { entry.create_instance(&info2, None) }
                    .map_err(|e2| SurfaceError::new("vkCreateInstance", e2.to_string()))?
            }
            Err(e) => return Err(SurfaceError::new("vkCreateInstance", e.to_string())),
        };

        // ── 验证信使 ──
        //
        // 建在 instance 之后、device 之前：设备创建期的消息同样要收。
        //
        // ⚠ 生命周期：信使必须先于 instance 销毁，而本 crate 的 Device **没有
        // Drop**（进程级对象，统一靠进程退出回收）—— 与既有约定一致，代价是
        // 验证层对象活到进程结束。`sink` 的 Arc 通过 `Box::into_raw` 交给回调，
        // `DebugState` 持有另一份保活；两者都故意泄漏，不参与任何提前释放。
        let debug = if debug_on {
            let utils = ash::extensions::ext::DebugUtils::new(&entry, &instance);
            let sink: Arc<Mutex<Vec<DebugMessage>>> = Arc::new(Mutex::new(Vec::new()));
            // 回调拿到的裸指针：`Arc` 克隆进 Box 再 into_raw，`DebugState` 持有
            // 原 Arc 保活（见上方生命周期注释）。显式标注指针类型 —— `cast()`
            // 的目标推断不出来。
            let user_data: *mut std::ffi::c_void =
                Box::into_raw(Box::new(Arc::clone(&sink))).cast();
            let create = vk::DebugUtilsMessengerCreateInfoEXT::builder()
                .message_severity(
                    vk::DebugUtilsMessageSeverityFlagsEXT::ERROR
                        | vk::DebugUtilsMessageSeverityFlagsEXT::WARNING,
                )
                .message_type(
                    vk::DebugUtilsMessageTypeFlagsEXT::GENERAL
                        | vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION
                        | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE,
                )
                .pfn_user_callback(Some(debug_messenger_callback))
                .user_data(user_data)
                .build();
            match unsafe { utils.create_debug_utils_messenger(&create, None) } {
                Ok(messenger) => Some(DebugState {
                    sink,
                    utils,
                    messenger,
                }),
                Err(e) => {
                    // 建不出信使（老驱动没有 debug_utils）就退回「无调试」。
                    // user_data 对应的 Box 此刻已成孤儿 —— 回收它，别泄漏。
                    drop(unsafe {
                        Box::from_raw(user_data.cast::<Arc<Mutex<Vec<DebugMessage>>>>())
                    });
                    eprintln!("[vk] 建不出 debug messenger（{e}）—— 验证层静默关闭");
                    None
                }
            }
        } else {
            None
        };

        // ── 物理设备 + 队列 ──
        let physical = unsafe { instance.enumerate_physical_devices() }
            .map_err(|e| SurfaceError::new("enumerate_physical_devices", e.to_string()))?
            .into_iter()
            .find(|p| {
                unsafe { instance.get_physical_device_queue_family_properties(*p) }
                    .iter()
                    .any(|f| f.queue_flags.contains(vk::QueueFlags::GRAPHICS) && f.queue_count > 0)
            })
            .ok_or_else(|| SurfaceError::new("no physical device", "no graphics queue"))?;
        let queue_family = unsafe { instance.get_physical_device_queue_family_properties(physical) }
            .iter()
            .position(|f| f.queue_flags.contains(vk::QueueFlags::GRAPHICS) && f.queue_count > 0)
            .unwrap() as u32;
        let swapchain_name = std::ffi::CString::new("VK_KHR_swapchain").unwrap();
        let device = unsafe {
            instance.create_device(
                physical,
                &vk::DeviceCreateInfo::builder()
                    .queue_create_infos(&[vk::DeviceQueueCreateInfo::builder()
                        .queue_family_index(queue_family)
                        .queue_priorities(&[1.0])
                        .build()])
                    .enabled_extension_names(&[swapchain_name.as_ptr()])
                    .build(),
                None,
            )
        }
        .map_err(|e| SurfaceError::new("vkCreateDevice", e.to_string()))?;
        let queue = unsafe { device.get_device_queue(queue_family, 0) };

        // MSAA 由环境变量 ZEPHYRA_MSAA 控制（与两个 Windows 后端同一约定）。
        let msaa_samples = if std::env::var("ZEPHYRA_MSAA").as_deref() == Ok("0") {
            vk::SampleCountFlags::TYPE_1
        } else {
            vk::SampleCountFlags::TYPE_4
        };

        // 命令池（读回 / 纹理上传等一次性命令用）。
        let command_pool = unsafe {
            device.create_command_pool(
                &vk::CommandPoolCreateInfo::builder()
                    .queue_family_index(queue_family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                    .build(),
                None,
            )
        }
        .map_err(|e| SurfaceError::new("command pool", e.to_string()))?;

        // 扩展函数表：内部只 clone 句柄，必须在 `entry` / `instance` 被移进
        // 结构体之前构造。
        let khr_surface = ash::extensions::khr::Surface::new(&entry, &instance);
        #[cfg(target_os = "linux")]
        let khr_wayland = ash::extensions::khr::WaylandSurface::new(&entry, &instance);
        #[cfg(windows)]
        let khr_win32 = ash::extensions::khr::Win32Surface::new(&entry, &instance);
        let khr_swapchain = ash::extensions::khr::Swapchain::new(&instance, &device);

        Ok(Self {
            entry,
            instance,
            device,
            queue,
            physical,
            queue_family,
            khr_surface,
            #[cfg(target_os = "linux")]
            khr_wayland,
            #[cfg(windows)]
            khr_win32,
            khr_swapchain,
            msaa_samples,
            command_pool,
            debug,
        })
    }

    /// 验证层收集器（没开 `ZEPHYRA_VK_DEBUG=1` 或装不上层时为 `None`）。
    ///
    /// 与 D3D12 的 `Gpu::debug()` 同一形状：门禁靠它判断「这台机器能不能
    /// 问驱动原因」，拿不到就跳过而不是恒真。
    pub fn debug(&self) -> Option<&DebugState> {
        self.debug.as_ref()
    }
}

impl Surface {
    /// 为 `window` 建 surface + swapchain。
    ///
    /// # 为什么在这里校验 present 支持
    ///
    /// 设备是**跨窗口共享**的（[`Device::new`] 只按 graphics 队列挑物理设备），
    /// 所以「这台物理设备能不能向这个窗口的 surface 呈现」只能逐窗口问。
    /// 不校验的症状是：第二个窗口 `vkCreateSwapchainKHR` 静默失败，或者更糟 ——
    /// 创建成功但 present 一直返回 out-of-date，画面停在黑色。
    pub fn new(device: &Device, window: &Window) -> Result<Self, SurfaceError> {
        let surface = create_platform_surface(device, window)?;

        // ⚠ 共享设备按 graphics 队列挑，而 present 支持是 **surface 相关**的：
        // 一个物理设备有 graphics 队列，不代表它能向这个窗口呈现。
        let supported = unsafe {
            device.khr_surface.get_physical_device_surface_support(
                device.physical,
                device.queue_family,
                surface,
            )
        }
        .map_err(|e| SurfaceError::new("surface support", e.to_string()))?;
        if !supported {
            unsafe { device.khr_surface.destroy_surface(surface, None) };
            return Err(SurfaceError::new(
                "surface support",
                "physical device cannot present to this window",
            ));
        }

        let caps = unsafe {
            device
                .khr_surface
                .get_physical_device_surface_capabilities(device.physical, surface)
        }
        .map_err(|e| SurfaceError::new("surface capabilities", e.to_string()))?;
        if std::env::var("ZEPHYRA_VK_DEBUG").as_deref() == Ok("1") {
            eprintln!(
                "[zephyra-vulkan] caps current={}x{} min={}x{} max={}x{} transform={:?}",
                caps.current_extent.width,
                caps.current_extent.height,
                caps.min_image_extent.width,
                caps.min_image_extent.height,
                caps.max_image_extent.width,
                caps.max_image_extent.height,
                caps.current_transform
            );
        }
        let (mut w, mut h) = if caps.current_extent.width == u32::MAX {
            let s = window.inner_size();
            (s.width.max(1), s.height.max(1))
        } else {
            let cw = caps.current_extent.width;
            let ch = caps.current_extent.height;
            // Guard against bogus driver-reported extents (observed on some Windows ICDs).
            let sane = cw > 0 && ch > 0 && cw <= 16384 && ch <= 16384;
            if sane {
                (cw, ch)
            } else {
                let s = window.inner_size();
                eprintln!(
                    "[zephyra-vulkan] surface current_extent {}x{} looks invalid; using window {}x{} (caps min {}x{} max {}x{})",
                    cw, ch, s.width, s.height,
                    caps.min_image_extent.width, caps.min_image_extent.height,
                    caps.max_image_extent.width, caps.max_image_extent.height
                );
                (s.width.max(1), s.height.max(1))
            }
        };
        if w == 0 || h == 0 {
            unsafe { device.khr_surface.destroy_surface(surface, None) };
            return Err(SurfaceError::new("surface extent", format!("{w}x{h}")));
        }
        let max_w = {
            let m = caps.max_image_extent.width;
            if m == 0 || m > 16384 {
                16384
            } else {
                m
            }
        };
        let max_h = {
            let m = caps.max_image_extent.height;
            if m == 0 || m > 16384 {
                16384
            } else {
                m
            }
        };
        let min_w = caps.min_image_extent.width.max(1).min(max_w);
        let min_h = caps.min_image_extent.height.max(1).min(max_h);
        w = w.clamp(min_w, max_w);
        h = h.clamp(min_h, max_h);
        let formats = unsafe {
            device
                .khr_surface
                .get_physical_device_surface_formats(device.physical, surface)
        }
        .map_err(|e| SurfaceError::new("surface formats", e.to_string()))?;
        // ⚠ 1:1 的关键取舍：优先 **UNORM（非 sRGB）**，与 Windows D3D12 同一行为。
        //
        // 实测（WSL2/llvmpipe，2026-10）：sRGB 附件按规范被硬件**自动编码** ——
        // 着色器写线性值 16，swapchain 落 71（= encode(16)），屏幕观感比 Windows
        // 亮一档。Windows 那边的交换链是 B8G8R8A8_UNORM（非 sRGB），着色器值
        // 直通。要「输出一致」，两边必须同一种直通行为 —— 所以这里选 UNORM。
        let chosen = formats
            .iter()
            .find(|f| f.format == vk::Format::B8G8R8A8_UNORM)
            .or_else(|| {
                formats
                    .iter()
                    .find(|f| f.format == vk::Format::R8G8B8A8_UNORM)
            })
            .or_else(|| {
                formats
                    .iter()
                    .find(|f| f.format == vk::Format::B8G8R8A8_SRGB)
            })
            .ok_or_else(|| SurfaceError::new("surface format", "no supported format"))?;
        let format = chosen.format;
        let color_space = chosen.color_space;
        if !caps
            .supported_usage_flags
            .contains(vk::ImageUsageFlags::TRANSFER_SRC)
        {
            return Err(SurfaceError::new(
                "swapchain usage",
                "TRANSFER_SRC not supported (needed for frame dump)",
            ));
        }
        let alpha = if caps
            .supported_composite_alpha
            .contains(vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED)
        {
            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED
        } else if caps
            .supported_composite_alpha
            .contains(vk::CompositeAlphaFlagsKHR::OPAQUE)
        {
            vk::CompositeAlphaFlagsKHR::OPAQUE
        } else {
            vk::CompositeAlphaFlagsKHR::INHERIT
        };
        let mut min_image_count = caps.min_image_count.max(2);
        if caps.max_image_count > 0 && min_image_count > caps.max_image_count {
            min_image_count = caps.max_image_count;
        }
        let mut pre_transform = caps.current_transform;
        if !caps.supported_transforms.contains(pre_transform) {
            pre_transform = vk::SurfaceTransformFlagsKHR::IDENTITY;
        }
        let create_info = vk::SwapchainCreateInfoKHR::builder()
            .surface(surface)
            .min_image_count(min_image_count)
            .image_format(format)
            .image_color_space(color_space)
            .image_extent(vk::Extent2D {
                width: w,
                height: h,
            })
            .image_array_layers(1)
            .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(pre_transform)
            .composite_alpha(alpha)
            .present_mode(vk::PresentModeKHR::FIFO)
            .build();
        let swapchain = unsafe { device.khr_swapchain.create_swapchain(&create_info, None) }
            .map_err(|e| {
                SurfaceError::new(
                    "vkCreateSwapchainKHR",
                    format!(
                        "{e}; {w}x{h} fmt={format:?} cs={color_space:?} images={min_image_count} usage={:?} alpha={alpha:?} pre={pre_transform:?}",
                        vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC
                    ),
                )
            })?;
        let images = unsafe { device.khr_swapchain.get_swapchain_images(swapchain) }
            .map_err(|e| SurfaceError::new("get_swapchain_images", e.to_string()))?;
        // WP4：池容量按实际图像数定，并留一点 in-flight 余量。
        let semaphore_capacity = images.len().saturating_add(ACQUIRE_SEMAPHORE_SLACK).max(1);

        Ok(Self {
            khr_surface: ash::extensions::khr::Surface::new(&device.entry, &device.instance),
            khr_swapchain: ash::extensions::khr::Swapchain::new(&device.instance, &device.device),
            surface,
            swapchain,
            images,
            format,
            extent: (w, h),
            present_mode: vk::PresentModeKHR::FIFO,
            suspended: false,
            retired_swapchains: GenerationRetire::new(),
            device_dead: false,
            acquire_pool: Mutex::new(ReusablePool::new(semaphore_capacity)),
            staging: Mutex::new(None),
            ash_device: device.device.clone(),
            command_pool: device.command_pool,
        })
    }

    /// 重新创建 swapchain（窗口 resize 后调用）。
    ///
    /// `safe_after` 是「最近一次提交」的代次：`Some(g)` 表示第 `g` 次提交的围栏
    /// 尚未确认发信号，旧交换链必须延迟到那之后才能销毁；`None` 表示没有在途
    /// 提交，可以立刻销毁。宿主负责在围栏确认后调用
    /// [`Surface::retire_swapchains_through`]。
    pub(crate) fn resize_with_retire(
        &mut self,
        device: &Device,
        window: &Window,
        safe_after: Option<u64>,
    ) -> Result<(), SurfaceError> {
        // ⚠ 0×0 必须在任何销毁之前处理。最小化时旧交换链仍可能被上一次提交
        // 引用，而且恢复时还要用它做 create 的 oldSwapchain 参考 —— 这里既不
        // 销毁、也不清空字段，只把 surface 标记为挂起（acquire 直接报错）。
        let (w, h) = {
            let s = window.inner_size();
            (s.width, s.height)
        };
        if w == 0 || h == 0 {
            self.suspended = true;
            return Ok(());
        }

        // 先把旧句柄从字段里摘掉，再入延迟队列（或立即销毁）。顺序反了就是
        // 「字段还持有已销毁句柄」→ Drop 二次释放 + present 用悬垂图。
        let old = std::mem::replace(&mut self.swapchain, vk::SwapchainKHR::null());
        self.images.clear();
        if old != vk::SwapchainKHR::null() {
            let khr = &self.khr_swapchain;
            match safe_after {
                Some(gen) => self
                    .retired_swapchains
                    .defer(gen, old, |sc| unsafe { khr.destroy_swapchain(sc, None) }),
                None => unsafe { khr.destroy_swapchain(old, None) },
            }
        }

        let caps = unsafe {
            self.khr_surface
                .get_physical_device_surface_capabilities(device.physical, self.surface)
        }
        .map_err(|e| SurfaceError::new("surface capabilities", e.to_string()))?;
        let (w, h) = if caps.current_extent.width == u32::MAX {
            (w, h)
        } else {
            (caps.current_extent.width, caps.current_extent.height)
        };
        self.extent = (w, h);
        self.swapchain = unsafe {
            self.khr_swapchain.create_swapchain(
                &vk::SwapchainCreateInfoKHR::builder()
                    .surface(self.surface)
                    .min_image_count(caps.min_image_count.max(2))
                    .image_format(self.format)
                    .image_color_space(vk::ColorSpaceKHR::SRGB_NONLINEAR)
                    .image_extent(vk::Extent2D {
                        width: w,
                        height: h,
                    })
                    .image_array_layers(1)
                    .image_usage(
                        vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
                    )
                    .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .pre_transform(caps.current_transform)
                    .composite_alpha(pick_composite_alpha(caps.supported_composite_alpha))
                    .present_mode(self.present_mode)
                    .build(),
                None,
            )
        }
        .map_err(|e| SurfaceError::new("vkCreateSwapchainKHR", e.to_string()))?;
        self.images = unsafe { self.khr_swapchain.get_swapchain_images(self.swapchain) }
            .map_err(|e| SurfaceError::new("get_swapchain_images", e.to_string()))?;
        self.suspended = false;

        // WP4：图像数可能变化 → 收缩 acquire 池；读回 staging 与视口绑定，
        // resize 时一并销毁，下一捕获按新足迹重建。busy 的 staging 仍被上次
        // 提交引用，留在池里等下一次读回 / Drop 先等围栏再回收。
        let capacity = self
            .images
            .len()
            .saturating_add(ACQUIRE_SEMAPHORE_SLACK)
            .max(1);
        {
            let mut pool = self
                .acquire_pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let dev = self.ash_device.clone();
            pool.set_capacity(capacity, |sem| unsafe { dev.destroy_semaphore(sem, None) });
        }
        {
            let mut guard = self
                .staging
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !guard.as_ref().is_some_and(|s| s.busy) {
                if let Some(staging) = guard.take() {
                    staging.destroy(&self.ash_device, self.command_pool);
                }
            }
        }
        Ok(())
    }

    /// 兼容入口：没有在途提交时立即销毁旧交换链。
    pub fn resize(&mut self, device: &Device, window: &Window) -> Result<(), SurfaceError> {
        self.resize_with_retire(device, window, None)
    }

    /// 0×0 resize 期间为 true：没有可呈现 / 读回的交换链图。
    pub(crate) fn is_suspended(&self) -> bool {
        self.suspended
    }

    /// 第 `generation` 次提交的围栏已确认发信号：销毁所有依赖代次 ≤ 它的旧交换链。
    pub(crate) fn retire_swapchains_through(&mut self, generation: u64) {
        let khr = &self.khr_swapchain;
        self.retired_swapchains
            .drain_through(generation, |sc| unsafe { khr.destroy_swapchain(sc, None) });
    }

    /// 停机兜底：调用方必须先等过相关围栏。
    pub(crate) fn retire_swapchains_all(&mut self) {
        let khr = &self.khr_swapchain;
        // SAFETY: 句柄来自已退役但仍有效的交换链，调用方已等待相关围栏；khr 借用自本 surface 的激活实例。
        self.retired_swapchains
            .drain_all(|sc| unsafe { khr.destroy_swapchain(sc, None) });
    }

    /// 围栏等待失败时的安全降级：放弃本 surface 的全部 GPU 句柄所有权。
    ///
    /// 此时提交可能仍在执行；销毁任何句柄都会 use-after-free。设备是进程级
    /// `OnceLock`，进程退出时统一回收，所以这里只清空字段，不做 `vkDestroy*`。
    pub(crate) fn abandon_gpu_handles(&mut self) {
        self.retired_swapchains.drain_all(|_| {});
        self.swapchain = vk::SwapchainKHR::null();
        self.images.clear();
        if let Some(staging) = self
            .staging
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            let _ = staging; // 有意泄漏：其 cmd / buffer 可能仍在途
        }
        let mut pool = self
            .acquire_pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.drain_idle(|_| {});
    }

    /// 取得下一张交换链图并等待 acquire fence。
    ///
    /// WP4：信号量从有界池里租，不再每次 `create_semaphore`。租出的句柄归调用方，
    /// **必须**在消费它的 present 之后调用 [`Surface::return_acquire_semaphore`]
    /// 归还；否则池会为了维持 in-flight 而不断新建（等价于原来的泄漏）。
    pub fn acquire(&self, device: &Device) -> Result<(u32, vk::Semaphore), SurfaceError> {
        // 0×0 resize 期间没有可呈现的图；此时 acquire 会返回 out-of-date 并
        // 让宿主拿旧 image_idx 去 present。显式拒绝，宿主直接跳过本帧。
        if self.suspended {
            return Err(SurfaceError::new("swapchain", "surface suspended (0x0)"));
        }
        let sem = {
            let mut pool = self
                .acquire_pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pool.try_lease(|| {
                unsafe {
                    device
                        .device
                        .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                }
                .map_err(|e| SurfaceError::new("create semaphore", e.to_string()))
            })?
        };
        match unsafe {
            self.khr_swapchain.acquire_next_image(
                self.swapchain,
                FENCE_WAIT_TIMEOUT_NS,
                sem,
                vk::Fence::null(),
            )
        } {
            Ok((idx, _)) => Ok((idx, sem)),
            Err(e) => {
                // acquire 失败时信号量仍然有效且未被使用：立刻归还，避免
                // 一次瞬时（如 out-of-date）错误就永久丢掉一个池对象。
                self.return_acquire_semaphore(sem);
                Err(SurfaceError::new("acquire_next_image", e.to_string()))
            }
        }
    }

    /// 归还 [`Surface::acquire`] 租出的信号量。
    ///
    /// 调用方应在 `submit_and_present` 之后调用（`wait_sem` 已被提交消费）。
    /// 池容量内则留在池中供下次 `acquire` 复用，超出容量则立即销毁 ——
    /// 因此稳态下 live 数 ≤ 图像数 + `ACQUIRE_SEMAPHORE_SLACK`。
    ///
    /// 宿主侧已在 `host.rs` 的 `present()` 里接线：`queue_submit` / `queue_present`
    /// 之后归还；acquire、取帧缓冲、提交失败等早退路径也会立即归还，避免一次
    /// 瞬时错误就永久丢掉一个池对象。
    pub fn return_acquire_semaphore(&self, semaphore: vk::Semaphore) {
        let mut pool = self
            .acquire_pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.release(semaphore, |sem| unsafe {
            self.ash_device.destroy_semaphore(sem, None);
        });
    }

    /// 提交命令缓冲并 present。
    ///
    /// ⚠ 任何一步失败都直接返回 Err：提交失败时围栏**不会**发信号，继续
    /// `wait_for_fences(u64::MAX)` 就是永久挂起；等待失败时也不能假定 cmd 已
    /// 可复用。调用方据此进入降级态，不要重录同一条命令缓冲。
    pub fn submit_and_present(
        &self,
        device: &Device,
        cmd: vk::CommandBuffer,
        wait_sem: vk::Semaphore,
        signal_sem: vk::Semaphore,
        image_idx: u32,
        fence: vk::Fence,
    ) -> Result<(), SurfaceError> {
        if self.suspended {
            return Err(SurfaceError::new("swapchain", "surface suspended (0x0)"));
        }
        unsafe {
            device
                .device
                .reset_fences(&[fence])
                .map_err(|e| SurfaceError::new("reset_fences", e.to_string()))?;
            device
                .device
                .queue_submit(
                    device.queue,
                    &[vk::SubmitInfo::builder()
                        .wait_semaphores(&[wait_sem])
                        .wait_dst_stage_mask(&[vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT])
                        .command_buffers(&[cmd])
                        .signal_semaphores(&[signal_sem])
                        .build()],
                    fence,
                )
                .map_err(|e| SurfaceError::new("queue_submit", e.to_string()))?;
            device
                .device
                .wait_for_fences(&[fence], true, FENCE_WAIT_TIMEOUT_NS)
                .map_err(|e| SurfaceError::new("wait_for_fences", e.to_string()))?;
            self.khr_swapchain
                .queue_present(
                    device.queue,
                    &vk::PresentInfoKHR::builder()
                        .wait_semaphores(&[signal_sem])
                        .swapchains(&[self.swapchain])
                        .image_indices(&[image_idx])
                        .build(),
                )
                .map_err(|e| SurfaceError::new("queue_present", e.to_string()))?;
        }
        Ok(())
    }

    /// 读回一张交换链图的像素（用于 `ZEPHYRA_FRAME_DUMP`）。
    ///
    /// 与 D3D12 那份「MSAA 再 resolve 一次」同构：这里读的是**交换链图**，
    /// 而它只在 `PRESENT_SRC` 布局下可读 —— 所以先转到 `TRANSFER_SRC` 再拷。
    ///
    /// WP4：buffer / memory / command buffer / fence 跨捕获复用；足迹不变时
    /// 零分配。布局往返的两道 barrier 每次捕获都重新发出（见 `readback_barriers`）。
    pub fn read_back(
        &self,
        device: &Device,
        image: vk::Image,
        w: u32,
        h: u32,
    ) -> Result<Vec<u8>, SurfaceError> {
        let byte_len = (w * h * 4) as vk::DeviceSize;
        let mut guard = self
            .staging
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // 上次提交若失败在等待上，busy 会保持 true。此时绝不重录那条 cmd，
        // 先（有上限地）等它的围栏；超时则直接报错，不复用、不销毁。
        if let Some(s) = guard.as_mut() {
            if s.busy {
                unsafe {
                    device
                        .device
                        .wait_for_fences(&[s.fence], true, FENCE_WAIT_TIMEOUT_NS)
                        .map_err(|e| SurfaceError::new("readback fence", e.to_string()))?;
                }
                s.busy = false;
            }
        }

        if let StagingDecision::Allocate { footprint } =
            staging_decision(guard.as_ref().map(|s| s.footprint), w, h)
        {
            // 足迹变大（或首次捕获）：先销毁旧的一套，再按新足迹分配。
            if let Some(old) = guard.take() {
                old.destroy(&device.device, device.command_pool);
            }
            let buffer = unsafe {
                device.device.create_buffer(
                    &vk::BufferCreateInfo::builder()
                        .size(footprint.byte_width)
                        .usage(vk::BufferUsageFlags::TRANSFER_DST)
                        .sharing_mode(vk::SharingMode::EXCLUSIVE)
                        .build(),
                    None,
                )
            }
            .map_err(|e| SurfaceError::new("readback buffer", e.to_string()))?;
            let breq = unsafe { device.device.get_buffer_memory_requirements(buffer) };
            let bmem = unsafe {
                device.device.allocate_memory(
                    &vk::MemoryAllocateInfo::builder()
                        .allocation_size(breq.size)
                        .memory_type_index(pick_type(
                            &device.instance,
                            device.physical,
                            vk::MemoryPropertyFlags::HOST_VISIBLE
                                | vk::MemoryPropertyFlags::HOST_COHERENT,
                        )?)
                        .build(),
                    None,
                )
            }
            .map_err(|e| SurfaceError::new("readback memory", e.to_string()))?;
            unsafe { device.device.bind_buffer_memory(buffer, bmem, 0) }
                .map_err(|e| SurfaceError::new("readback bind", e.to_string()))?;
            // 命令缓冲来自 Device 的一次性命令池，只在新建 staging 时分配一次。
            let cmd = unsafe {
                device.device.allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::builder()
                        .command_pool(device.command_pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1)
                        .build(),
                )
            }
            .map_err(|e| SurfaceError::new("readback cmd", e.to_string()))?[0];
            let fence = unsafe {
                device
                    .device
                    .create_fence(&vk::FenceCreateInfo::default(), None)
            }
            .map_err(|e| SurfaceError::new("readback fence", e.to_string()))?;
            *guard = Some(CachedStaging {
                buffer,
                memory: bmem,
                cmd,
                fence,
                footprint,
                busy: false,
            });
        }

        // 复制出裸句柄，避免录制期间一直占用 guard 的可变借用。
        let (cmd, fence, memory, buffer) = {
            let s = guard.as_ref().expect("staging ready");
            (s.cmd, s.fence, s.memory, s.buffer)
        };
        let copy = copy_extent(w, h);
        // 两道 barrier 每次都录：复用 staging 不改变图布局的往返要求。
        let (to_transfer, to_present) = readback_barriers(image);
        unsafe {
            // fence 跨捕获复用：每次提交前必须重置（仅在确认上一次已完成后）。
            device
                .device
                .reset_fences(&[fence])
                .map_err(|e| SurfaceError::new("readback reset_fences", e.to_string()))?;
            device
                .device
                .begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::builder()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)
                        .build(),
                )
                .map_err(|e| SurfaceError::new("readback begin_cmd", e.to_string()))?;
            // swapchain 图当前在 PRESENT_SRC；转到 TRANSFER_SRC 才能拷。
            device.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[to_transfer],
            );
            device.device.cmd_copy_image_to_buffer(
                cmd,
                image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                buffer,
                &[vk::BufferImageCopy::builder()
                    .buffer_offset(0)
                    .buffer_row_length(copy.buffer_row_length)
                    .buffer_image_height(copy.buffer_image_height)
                    .image_subresource(
                        vk::ImageSubresourceLayers::builder()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .base_array_layer(0)
                            .layer_count(1)
                            .build(),
                    )
                    .image_extent(vk::Extent3D {
                        width: copy.width,
                        height: copy.height,
                        depth: 1,
                    })
                    .build()],
            );
            // ⚠ 拷完必须转回 PRESENT_SRC：调用方紧接着要 present，而布局回不去
            // 的话后续 present 是非法状态。漏掉的症状是「第一次 dump 后窗口黑屏」。
            device.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[to_present],
            );
            device
                .device
                .end_command_buffer(cmd)
                .map_err(|e| SurfaceError::new("readback end_cmd", e.to_string()))?;
            device
                .device
                .queue_submit(
                    device.queue,
                    &[vk::SubmitInfo::builder().command_buffers(&[cmd]).build()],
                    fence,
                )
                .map_err(|e| SurfaceError::new("readback queue_submit", e.to_string()))?;
            // 提交成功 → 这条 cmd 正在被 GPU 使用，标记为 busy；等待失败时
            // 保持 busy，下一次读回会先等围栏，绝不重录在途命令缓冲。
            guard.as_mut().expect("staging ready").busy = true;
            device
                .device
                .wait_for_fences(&[fence], true, FENCE_WAIT_TIMEOUT_NS)
                .map_err(|e| SurfaceError::new("readback wait_for_fences", e.to_string()))?;
            guard.as_mut().expect("staging ready").busy = false;
        }
        let ptr = unsafe {
            device
                .device
                .map_memory(memory, 0, byte_len, vk::MemoryMapFlags::empty())
        }
        .map_err(|e| SurfaceError::new("map_memory", e.to_string()))?;
        let data =
            unsafe { std::slice::from_raw_parts(ptr as *const u8, byte_len as usize) }.to_vec();
        // WP4：不释放 —— buffer / memory / cmd / fence 留在池里供下次捕获复用。
        unsafe { device.device.unmap_memory(memory) };
        Ok(data)
    }
}

fn create_platform_surface(
    device: &Device,
    window: &Window,
) -> Result<vk::SurfaceKHR, SurfaceError> {
    #[cfg(target_os = "linux")]
    {
        let (dpy, wl_surface) =
            wayland_handles(window).map_err(|e| SurfaceError::new("wayland handles", e))?;
        unsafe {
            device.khr_wayland.create_wayland_surface(
                &vk::WaylandSurfaceCreateInfoKHR::builder()
                    .display(dpy)
                    .surface(wl_surface)
                    .build(),
                None,
            )
        }
        .map_err(|e| SurfaceError::new("vkCreateWaylandSurfaceKHR", e.to_string()))
    }
    #[cfg(windows)]
    {
        let (hwnd, hinstance) =
            win32_handles(window).map_err(|e| SurfaceError::new("win32 handles", e))?;
        unsafe {
            device.khr_win32.create_win32_surface(
                &vk::Win32SurfaceCreateInfoKHR::builder()
                    .hinstance(hinstance)
                    .hwnd(hwnd)
                    .build(),
                None,
            )
        }
        .map_err(|e| SurfaceError::new("vkCreateWin32SurfaceKHR", e.to_string()))
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (device, window);
        // 不是「驱动没装」这种可恢复错误：本 crate 根本没有 macOS 的 WSI 分支。
        // MoltenVK 把 Vulkan 映射到 Metal，但要建 surface 仍需选
        // VK_EXT_metal_surface（或 VK_MVK_macos_surface）并把 winit 的 AppKit
        // NSView 转成 CAMetalLayer —— 这段尚未实现，也没有 Metal 渲染后端。
        // 明确报错，避免「窗口开得出来、画面永远是空的」这种无声失败。
        Err(SurfaceError::new(
            "macOS surface",
            "not implemented: no VK_EXT_metal_surface / VK_MVK_macos_surface \
             WSI (MoltenVK not wired); no Metal renderer backend. \
             Use Windows (D3D11/D3D12/Vulkan) or Linux/Wayland (Vulkan) instead",
        ))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (device, window);
        Err(SurfaceError::new(
            "platform surface",
            "unsupported platform",
        ))
    }
}

#[cfg(target_os = "linux")]
fn wayland_handles(
    window: &Window,
) -> Result<(*mut std::ffi::c_void, *mut std::ffi::c_void), String> {
    use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    let dpy = match window.display_handle().map_err(|e| e.to_string())?.as_raw() {
        RawDisplayHandle::Wayland(h) => h.display.as_ptr(),
        _ => return Err("winit did not give a Wayland display handle".into()),
    };
    let surface = match window.window_handle().map_err(|e| e.to_string())?.as_raw() {
        RawWindowHandle::Wayland(h) => h.surface.as_ptr(),
        _ => return Err("winit did not give a Wayland surface handle".into()),
    };
    Ok((dpy, surface))
}

#[cfg(windows)]
fn win32_handles(window: &Window) -> Result<(vk::HINSTANCE, vk::HWND), String> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().map_err(|e| e.to_string())?.as_raw() {
        RawWindowHandle::Win32(h) => {
            let hwnd = h.hwnd.get() as vk::HWND;
            let hinstance = match h.hinstance {
                Some(i) => i.get() as vk::HINSTANCE,
                None => get_module_handle(),
            };
            Ok((hinstance, hwnd))
        }
        _ => Err("winit did not give a Win32 window handle".into()),
    }
}

#[cfg(windows)]
fn get_module_handle() -> vk::HINSTANCE {
    // Win32: GetModuleHandleW(NULL) returns the module handle for the current process.
    // Vulkan requires a valid HINSTANCE for Win32 surface creation.
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(lpModuleName: *const u16) -> *mut std::ffi::c_void;
    }
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

pub(crate) fn pick_type(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    want: vk::MemoryPropertyFlags,
) -> Result<u32, SurfaceError> {
    let props = unsafe { instance.get_physical_device_memory_properties(physical) };
    (0..props.memory_type_count)
        .find(|i| {
            props.memory_types[*i as usize]
                .property_flags
                .contains(want)
        })
        .ok_or_else(|| SurfaceError::new("memory type", format!("no type with {want:?}")))
}

fn pick_composite_alpha(supported: vk::CompositeAlphaFlagsKHR) -> vk::CompositeAlphaFlagsKHR {
    if supported.contains(vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED) {
        vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED
    } else if supported.contains(vk::CompositeAlphaFlagsKHR::OPAQUE) {
        vk::CompositeAlphaFlagsKHR::OPAQUE
    } else if supported.contains(vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED) {
        vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED
    } else {
        vk::CompositeAlphaFlagsKHR::INHERIT
    }
}

// ─────────────────────────── WP4 单测（无 GPU / 确定性） ───────────────────────────
//
// 这里只测状态机与纯决策函数，不碰任何 Vulkan 调用。`reusable_pool` 用假句柄
// （usize）+ 计数闭包，因此「创建/销毁次数」可以精确断言。

#[cfg(test)]
mod tests {
    use super::*;
    use ash::vk::Handle;

    // ── readback_can_reuse：与 D3D12 真值表逐位一致 ──

    /// 来自线上复现的精确足迹：1400x800 时 `pitch * (h - 1) + width * 4`
    /// = 4,505,568 字节，而不是 `pitch * h` = 4,505,600。用后者判断会每次
    /// 都否定缓存，退化成每次捕获都分配。
    #[test]
    fn readback_can_reuse_exact_footprint() {
        assert!(readback_can_reuse(5632, 4_505_568, 5632, 1400, 800));
    }

    #[test]
    fn readback_can_reuse_smaller_viewport() {
        assert!(readback_can_reuse(5632, 4_505_568, 4096, 800, 600));
    }

    #[test]
    fn readback_rejects_grown_viewport() {
        assert!(!readback_can_reuse(4096, 2_458_624, 5632, 1400, 800));
        assert!(!readback_can_reuse(5632, 4_505_568, 5632, 1400, 900));
    }

    /// 假分配器：只记录 create_buffer / allocate_memory / create_fence 的次数，
    /// 对应 `read_back()` 里唯一的三处分配点。
    #[derive(Default)]
    struct FakeStagingAllocator {
        create_buffer: usize,
        allocate_memory: usize,
        create_fence: usize,
    }

    impl FakeStagingAllocator {
        /// 返回 `true` 表示复用了缓存，`false` 表示分配了一套新的。
        fn capture(&mut self, cached: &mut Option<StagingFootprint>, w: u32, h: u32) -> bool {
            match staging_decision(*cached, w, h) {
                StagingDecision::Reuse => true,
                StagingDecision::Allocate { footprint } => {
                    self.create_buffer += 1;
                    self.allocate_memory += 1;
                    self.create_fence += 1;
                    *cached = Some(footprint);
                    false
                }
            }
        }
    }

    #[test]
    fn staging_pool_does_not_grow_on_equal_or_smaller_capture() {
        let mut alloc = FakeStagingAllocator::default();
        let mut cached = None;
        // 预热：第一次必须分配。
        assert!(!alloc.capture(&mut cached, 1400, 800));
        // 12 次相等或更小的捕获：必须全部复用，0 次新分配。
        for i in 0..12 {
            let w = 1400 - (i % 3) * 200;
            let h = 800 - (i % 4) * 100;
            assert!(alloc.capture(&mut cached, w, h), "capture {i} 未复用缓存");
        }
        assert_eq!(alloc.create_buffer, 1);
        assert_eq!(alloc.allocate_memory, 1);
        assert_eq!(alloc.create_fence, 1);
    }

    #[test]
    fn staging_pool_reallocates_only_when_viewport_grows() {
        let mut alloc = FakeStagingAllocator::default();
        let mut cached = None;
        assert!(!alloc.capture(&mut cached, 800, 600));
        let small = copy_extent(800, 600);
        assert_eq!(small.byte_pitch(), 800 * 4);

        // 视口变大：必须重新分配，并把新行距写进足迹与拷贝区。
        assert!(!alloc.capture(&mut cached, 1400, 800));
        let grown = copy_extent(1400, 800);
        assert_eq!(grown.byte_pitch(), 1400 * 4);
        assert_eq!(grown.width, 1400);
        assert_eq!(grown.height, 800);
        assert_eq!(cached.expect("足迹应更新").row_pitch, 1400 * 4);

        // 之后同尺寸再次捕获：仍然复用。
        assert!(alloc.capture(&mut cached, 1400, 800));
        assert_eq!(alloc.create_buffer, 2);
    }

    #[test]
    fn layout_is_restored_on_reuse() {
        // 复用路径发出的仍是完整的一对 barrier：PRESENT_SRC → TRANSFER_SRC → PRESENT_SRC。
        let image = vk::Image::from_raw(42);
        let (to_transfer, to_present) = readback_barriers(image);
        for barrier in [to_transfer, to_present] {
            assert_eq!(barrier.image, image);
            assert_eq!(
                barrier.subresource_range.aspect_mask,
                vk::ImageAspectFlags::COLOR
            );
            assert_eq!(barrier.subresource_range.level_count, 1);
            assert_eq!(barrier.subresource_range.layer_count, 1);
        }
        assert_eq!(to_transfer.old_layout, vk::ImageLayout::PRESENT_SRC_KHR);
        assert_eq!(
            to_transfer.new_layout,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL
        );
        assert_eq!(to_present.old_layout, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
        assert_eq!(to_present.new_layout, vk::ImageLayout::PRESENT_SRC_KHR);
    }

    // ── ReusablePool：租 / 还 / 容量 / 重置 / 析构 ──

    #[test]
    fn semaphore_pool_reclaims_after_return() {
        // N = 3 张图像 + 1 余量（ACQUIRE_SEMAPHORE_SLACK = 2，这里手动取 4 作上限）。
        let mut pool = ReusablePool::<usize>::new(4);
        let mut created = 0usize;
        for _ in 0..100 {
            let handle = pool.lease(|| {
                created += 1;
                created
            });
            assert_eq!(pool.leased(), 1);
            pool.release(handle, |_| panic!("容量未满时不应销毁"));
        }
        assert_eq!(created, 1, "100 次循环只应创建 1 个信号量");
        assert!(pool.live() <= 4);
        assert_eq!(pool.live(), 1);
        assert_eq!(pool.idle(), 1);
        assert_eq!(pool.leased(), 0);
    }

    #[test]
    fn semaphore_pool_bounds_live_count_and_destroys_excess_returns() {
        let mut pool = ReusablePool::<usize>::new(3);
        // 8 个并发 in-flight：池来不及复用，只能全部新建。
        for h in 1..=8usize {
            assert_eq!(pool.try_lease(|| Ok::<usize, ()>(h)).unwrap(), h);
        }
        assert_eq!(pool.live(), 8);
        assert_eq!(pool.leased(), 8);

        let mut destroyed = Vec::new();
        for h in 1..=8usize {
            pool.release(h, |x| destroyed.push(x));
        }
        assert_eq!(pool.idle(), 3, "只保留容量内的空闲对象");
        assert_eq!(pool.live(), 3, "live 数被容量封顶");
        assert_eq!(destroyed, vec![4, 5, 6, 7, 8]);
        assert_eq!(pool.leased(), 0);
    }

    #[test]
    fn semaphore_pool_reset_and_drop_release_idle_only() {
        let mut pool = ReusablePool::<usize>::new(4);
        let a = pool.lease(|| 1);
        let b = pool.lease(|| 2);
        pool.release(a, |_| panic!());
        pool.release(b, |_| panic!());
        assert_eq!(pool.live(), 2);

        // `drain_idle`（Drop 路径）：销毁全部空闲对象，租出的不受影响。
        let mut drained = Vec::new();
        pool.drain_idle(|h| drained.push(h));
        assert_eq!(drained, vec![1, 2]);
        assert_eq!((pool.live(), pool.idle(), pool.leased()), (0, 0, 0));

        // `set_capacity`（resize 路径）：收缩上限并销毁超出的空闲对象。
        let x = pool.lease(|| 10);
        let y = pool.lease(|| 11);
        pool.release(x, |_| panic!());
        pool.release(y, |_| panic!());
        let mut shrunk = Vec::new();
        pool.set_capacity(1, |h| shrunk.push(h));
        assert_eq!(pool.capacity(), 1);
        assert_eq!(pool.idle(), 1);
        assert_eq!(shrunk.len(), 1);
        assert_eq!(pool.live(), 1);
    }

    #[test]
    fn semaphore_pool_zero_capacity_never_retains() {
        let mut pool = ReusablePool::<usize>::new(0);
        let handle = pool.lease(|| 7);
        let mut destroyed = Vec::new();
        pool.release(handle, |h| destroyed.push(h));
        assert_eq!(destroyed, vec![7]);
        assert_eq!((pool.live(), pool.idle(), pool.leased()), (0, 0, 0));
    }

    // ── GenerationRetire：按提交代次延迟销毁（CPU 侧确定性单测） ──

    /// 销毁必须等对应代次的围栏：晚于它的代次先完成，不能提前回收。
    #[test]
    fn retire_queue_only_destroys_generations_through_the_confirmed_one() {
        let mut q = GenerationRetire::<u64>::new();
        q.defer(7, 70, |_| panic!("gen 7 的围栏还没确认"));
        q.defer(9, 90, |_| panic!("gen 9 的围栏还没确认"));
        q.defer(11, 110, |_| panic!("gen 11 的围栏还没确认"));
        assert_eq!(q.len(), 3);

        let mut destroyed = Vec::new();
        // 先确认第 6 代：低于所有已 defer 的代次（7/9/11），因此没有任何条目可回收。
        assert!(q.drain_through(6, |h| destroyed.push(h)).is_empty());
        assert_eq!(q.len(), 3);

        // 第 10 代确认：回收 gen 7 + gen 9，保留 gen 11。
        assert_eq!(q.drain_through(10, |h| destroyed.push(h)), vec![7, 9]);
        assert_eq!(destroyed, vec![70, 90]);
        assert_eq!(q.len(), 1);

        // 倒退 / 重复调用必须是空操作（幂等），不能重复销毁同一句柄。
        assert!(q.drain_through(8, |h| destroyed.push(h)).is_empty());
        assert!(q.drain_through(10, |h| destroyed.push(h)).is_empty());
        assert_eq!(destroyed, vec![70, 90]);
        assert_eq!(q.len(), 1);

        assert_eq!(q.drain_through(11, |h| destroyed.push(h)), vec![11]);
        assert_eq!(destroyed, vec![70, 90, 110]);
        assert!(q.is_empty());
        assert_eq!(q.retired_through(), Some(11));
    }

    /// 已确认完成的代次再 defer：立即销毁，不入队（否则永远等不到 drain）。
    #[test]
    fn retire_queue_defers_completed_generation_immediately() {
        let mut q = GenerationRetire::<u64>::new();
        q.drain_through(5, |_| {});
        let mut destroyed = Vec::new();
        q.defer(5, 55, |h| destroyed.push(h));
        q.defer(4, 44, |h| destroyed.push(h));
        assert_eq!(destroyed, vec![55, 44]);
        assert!(q.is_empty());

        // 更新的代次仍要排队。
        q.defer(6, 66, |h| destroyed.push(h));
        assert_eq!(q.len(), 1);
        assert_eq!(q.drain_through(6, |h| destroyed.push(h)), vec![6]);
        assert_eq!(destroyed, vec![55, 44, 66]);
    }

    /// 错误路径：围栏没确认就不回收；后续确认后仍可完整回收，句柄一个不少。
    #[test]
    fn retire_queue_survives_failed_wait_and_drains_all_on_shutdown() {
        let mut q = GenerationRetire::<u64>::new();
        for g in [3u64, 1, 2] {
            q.defer(g, g * 10, |_| panic!("围栏未确认就销毁"));
        }
        // 模拟一次失败的 wait：什么都不做，资源继续活着。
        assert_eq!(q.len(), 3);
        let mut destroyed = Vec::new();
        assert_eq!(q.drain_all(|h| destroyed.push(h)), vec![3, 1, 2]);
        destroyed.sort_unstable();
        assert_eq!(destroyed, vec![10, 20, 30]);
        assert!(q.is_empty());
    }
}
