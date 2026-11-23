# 跨平台底层支持现状（窗口 + GPU）

> 本文是「初步底层支持」的**真值表**。只描述**已经写进代码、并且做过验证**的事实；
> 未验证的写「未验证」，未实现的写「未实现」，不用「理论上可行」冒充支持。
> 维护范围：`zephyra-winit` / `zephyra-vulkan` 的 cfg 与分派；平台 crate 归平台层，
> `zephyra-winit-d3d12` 按设计保持 Windows-only。

## 1. 一句话结论

- **Windows**：窗口 + GPU 是**原生完整**的（D3D11 与 D3D12 两条渲染器，另有 Vulkan/Win32 surface）。
- **Linux**：窗口 + GPU 有**一条真实可用**的路径 —— `zephyra-vulkan` 的 Wayland surface；仓库既有记录显示已在 WSLg 实测（非本次审计执行）。**X11 未接**。
- **macOS**：**窗口层能编译**（winit 0.30 自带 AppKit 后端），`zephyra-vulkan` 也能编译，
  但 **GPU surface 与渲染后端都没有**：没有 `VK_EXT_metal_surface` / `VK_MVK_macos_surface`
  桥接，没有 MoltenVK 集成，没有 Metal 渲染器。`Surface::new` 会明确返回「未实现」。
  **macOS 没有做过运行时测试**（构建主机是 Windows）。

## 2. 矩阵：crate × 平台

状态含义：`native` = 原生 API 实现并有实测；`via MoltenVK` = 仅 Vulkan 映射层（本仓尚未接）；
`stub` = 能编译但无功能 / 空实现；`not-implemented` = 代码中明确拒绝或缺失；
`Windows-only` = 按设计不跨平台的独立后端。

| crate | Windows | Linux | macOS | 证据（文件 / 特性） |
|---|---|---|---|---|
| `zephyra-winit`（winit + **D3D11**） | **native**（实测） | **stub：空 crate** | **stub：空 crate** | `zephyra-winit/src/lib.rs` 的 `#![cfg(windows)]`；`Cargo.toml` 的 `[target.'cfg(windows)'.dependencies]`（`windows 0.62` / `zephyra-dcomp` / `zephyra-uia` / `zephyra-platform-win`）；`src/surface.rs`、`src/renderer.rs`、`src/shader.rs` 全为 D3D11/DXGI/DComp FFI |
| `zephyra-winit-d3d12` | **native**（实测） | **Windows-only**（空 crate） | **Windows-only**（空 crate） | 每个源文件头 `#![cfg(windows)]`；`Cargo.toml` 全量依赖 `windows 0.62`。按设计不移植 |
| `zephyra-vulkan`（winit + ash 裸 Vulkan） | **native**（Win32 surface，`VK_KHR_win32_surface`） | **native / Wayland only**（`VK_KHR_wayland_surface`，WSLg 实测） | **编译通过但 surface not-implemented** | `src/surface.rs` `Device::new` 扩展名列表 + `create_platform_surface()` + `wayland_handles()` / `win32_handles()`；macOS 分支返回明确错误 |
| `zephyra-vulkan` 的 GPU 管线（渲染器 / 纹理 / 读回） | **native** | **native**（同一份 SPIR-V，无平台分支） | **编译通过，运行时无入口** | `src/renderer.rs` 纯 `ash::vk` 调用；`build.rs` 用 naga 把 WGSL 编成 `OUT_DIR/zephyra.spv`（纯 Rust，跨平台） |
| `zephyra-platform-win` | **native**（DWM / 版本 / 主题 / 语言 / 遥测） | 不参与构建 | 不参与构建 | `[target.'cfg(windows)'.dependencies]`；`#![cfg(windows)]` |
| `zephyra-platform-linux` | 不参与构建 | **native**（gsettings / GTK_THEME / LANGUAGE，`#[path]` 编进 `zephyra-platform`） | 不参与构建 | `zephyra-platform/src/lib.rs` 的 `#[cfg(target_os = "linux")] #[path = "../../zephyra-platform-linux/src/linux.rs"]` |
| `zephyra-platform-macos` | 不参与构建 | 不参与构建 | **native（仅 std 子进程探测；能力位如实报不支持的项）**，未运行时验证 | 同上 `#[path = "../../zephyra-platform-macos/src/macos.rs"]`；`Cargo.toml` 无 FFI、无 unsafe |
| `zephyra-platform`（trait + 目标分派） | **stub**（通用 `current()` 在 Windows 落到 stub；应用/后端直接调 `zephyra_platform_win::current()` 拿真实实现） | native（分派到 linux impl） | native（分派到 macos impl） | `zephyra-platform/src/lib.rs::current()`（用 `#[path]` 把 linux/macos impl 编进本 crate）；`zephyra-vulkan/src/host.rs::platform_current()` |
| `zephyra-window` / `zephyra-winit-input` / `zephyra-fx` | native | native（平台无关） | native（平台无关） | 三个后端共用的契约与翻译层，无 GPU / OS FFI |
| Metal 渲染后端 | — | — | **not-implemented** | 仓库内不存在 Metal / objc GPU 代码；搜索 `metal_surface|CAMetalLayer|AppKit` 在 base 层只命中平台 crate 的注释 |

## 3. 各后端细节与证据

### 3.1 `zephyra-winit` —— 不是通用 winit 宿主

名字容易误导：它是 **winit 窗口 + D3D11 渲染**的 Windows 适配器，不是「winit 通用宿主」。

- 窗口创建部分（`Window::default_attributes()` / `create_window` / 事件翻译）本身是 winit 0.30 的跨平台 API；
- 但设备、交换链、着色器、纹理、DComp、UIA、资源遥测全部是 Windows 边界：
  `windows 0.62` 的 `Direct3D11` / `Dxgi` feature、`zephyra-dcomp`、`zephyra-uia`、
  `zephyra_platform_win::ProcessTelemetry`、`HWND` 存储（`src/lib.rs` 的 `hwnd: Option<isize>`）；
- `src/lib.rs` 用 `#![cfg(windows)]` 把整个 crate 框住。**非 Windows 目标上 `cargo check` 会绿，
  但产物是空 crate**（没有任何公开项）。早期 `Cargo.toml` 注释声称会 `compile_error!`，与实际不符，
  已改为诚实描述。这不是「能编译就能跑」。

### 3.2 `zephyra-vulkan` —— 真正的跨平台 GPU 后端（但平台覆盖不全）

- **构建**：`ash 0.37`（动态加载 `libvulkan`，不需要 Vulkan 头文件 / pkg-config）、`winit 0.30`、
  `raw-window-handle 0.6`；`build.rs` 用 `naga 30` 在构建期把 WGSL 编成 SPIR-V（纯 Rust）。
  因此 Windows / Linux / macOS 三个目标都能 `cargo check`。
- **Windows**：实例扩展 `VK_KHR_surface` + `VK_KHR_win32_surface`；`win32_handles()` 从 winit 取 `HWND`/`HINSTANCE`；
  `GetModuleHandleW` 直接 extern kernel32。有实测。
- **Linux**：实例扩展 `VK_KHR_surface` + `VK_KHR_wayland_surface`；`wayland_handles()` 要求 winit
  给 `RawDisplayHandle::Wayland` / `RawWindowHandle::Wayland`。`caps.current_extent == u32::MAX`
  时退回 `window.inner_size()`（Wayland 常见）。WSLg 实测可用。
  **X11 未实现**：Xorg / winit X11 后端给的是 Xlib/Xcb handle，会在 `wayland_handles()` 明确报错。
- **macOS**：实例只启用 `VK_KHR_surface`；`create_platform_surface()` 的 macOS 分支直接返回
  `SurfaceError("macOS surface", "not implemented: no VK_EXT_metal_surface / VK_MVK_macos_surface WSI ...")`。
  winit 本身能在 macOS 上建窗（AppKit），但本后端建不了GPU surface。**没有 Metal 渲染器**。
- **共享设备 / 平台分派**：`host.rs::SHARED_DEVICE` 是进程级 `OnceLock<Arc<Mutex<Device>>>`；
  `platform_current()` 现在 Windows 走 `zephyra_platform_win::current()`，其余目标统一走
  `zephyra_platform::current()`（Linux/macOS 由平台层分派）。原先 Linux 分支误写成自我递归，
  已在本次审计中修复（详见第 5 节）。

### 3.3 Metal / MoltenVK

- 仓库中**没有** Metal 渲染后端，也没有 MoltenVK 的 surface 桥接。
- MoltenVK 提供 `VK_EXT_metal_surface`（现代）与 `VK_MVK_macos_surface`（旧），
  需要把 winit 的 AppKit `NSView` 转成 `CAMetalLayer`；本仓没有这段 FFI。
- 因此 macOS 上即使装了 MoltenVK，**本 crate 仍然建不出 surface**；这不是「装个驱动就行」。

## 4. 已知限制（明确写下来，避免被当成「已完成」）

1. **macOS GPU 完全缺位**：无 WSI、无 MoltenVK 集成、无 Metal 渲染器；未做运行时测试（Windows 主机构建）。
2. **Linux X11 缺位**：仅 Wayland；X11 会话会明确失败。
3. **Vulkan 需要运行时支撑**：Linux 需要 Vulkan ICD / WSLg 的 Wayland + Vulkan；Windows 需要可用 ICD；
   macOS 即使有 MoltenVK 也仍缺 WSI 代码。验证层（`ZEPHYRA_VK_DEBUG=1`）需 LunarG SDK，缺了会静默跳过。
4. **`zephyra-winit` 在非 Windows 上是空 crate**：`cargo check` 绿不代表可用；它的测试 / examples 在非 Windows
   上也不适用。
5. **D3D12 按设计 Windows-only**，不计划移植。
6. **资源遥测**：`BridgeHost::resources()` 在 `zephyra-vulkan` 中仅 Windows 有真实实现，
   其它平台返回「仅 Windows 支持」。

## 5. 本次审计修复（file:line）

| 文件 | 改动 | 原因 |
|---|---|---|
| `zephyra-vulkan/src/host.rs:1695` `platform_current()` | Linux 分支由 `platform_current()`（自我递归）改为统一委托 `zephyra_platform::current()`；仅 Windows 仍直连 `zephyra_platform_win::current()` | Linux 建窗首帧即栈溢出；编译期只有 `unconditional_recursion` 警告。该警告在本次 Linux 交叉检查中已消失 |
| `zephyra-vulkan/src/host.rs:1719` `platform_dispatch_tests::platform_current_dispatches_to_target_impl` | 新增纯函数回归测试：调一次分派函数并断言平台名（linux/macos/windows/stub），且非 Windows 上与 `zephyra_platform::current()` 一致 | 旧代码在 Linux 上会在该测试里栈溢出，而不是只在真实建窗时才炸 |
| `zephyra-vulkan/src/renderer_tests.rs:21,54` | Linux-only 测试跟随 `HookCtx` 新 API：去掉过期的 `HookCtx<'_>` 生命周期参数；裸指针改走 `HookCtx::device()` 访问器 | `cargo check --tests --target x86_64-unknown-linux-gnu` 原先 3 个 E0107/E0599 编译错误，现为零错误 |
| `zephyra-vulkan/Cargo.toml` | 移除已不再使用的 `[target.'cfg(target_os = "linux")'.dependencies] zephyra-platform-linux` | 分派已集中在 `zephyra-platform`，后端不再抄平台 cfg 表 |
| `zephyra-vulkan/src/surface.rs` 模块文档 / `create_platform_surface()` / `Device::new` | 明确写出 Linux=Wayland only、macOS=surface 未实现，并把 catch-all 的 `"unsupported platform"` 换成 macOS 专属的明确错误 | 避免「编译通过但画面永远空白」的无声失败；与本文对齐 |
| `zephyra-vulkan/src/lib.rs` 模块文档 | 写明三平台真实状态，指向本文 | 同上 |
| `zephyra-winit/src/lib.rs` 模块文档 / `Cargo.toml` 注释 | 把「非 Windows 会 compile_error!」的假陈述改为「非 Windows 是空 crate」 | 诚实原则；不改 `#![cfg(windows)]`，避免破坏当前构建 |

## 6. 验证记录

| 目标 | 命令 | 结果 |
|---|---|---|
| Windows（宿主，x86_64-pc-windows-msvc） | `cargo check -p zephyra-winit -p zephyra-vulkan` | ✅ 通过（仅有既存的 `EMBEDDED_CONFIG` 未使用警告） |
| Windows（宿主） | `cargo test -p zephyra-vulkan platform_current_dispatches_to_target_impl` | ✅ `1 passed`（测试名 `host::platform_dispatch_tests::platform_current_dispatches_to_target_impl`） |
| Linux（交叉目标 x86_64-unknown-linux-gnu） | `cargo check --target x86_64-unknown-linux-gnu -p zephyra-winit -p zephyra-vulkan` | ✅ 通过；修复前 `platform_current` 有 `unconditional_recursion` 警告，修复后消失。`zephyra-winit` 在该目标上是空 crate |
| Linux（交叉目标，含测试） | `cargo check --target x86_64-unknown-linux-gnu -p zephyra-winit -p zephyra-vulkan --tests` | ✅ 通过；修复前 Linux-only `renderer_tests.rs` 有 3 个编译错误（E0107 ×1、E0599 ×2），已修复 |
| macOS（交叉目标 x86_64-apple-darwin） | `cargo check --target x86_64-apple-darwin -p zephyra-winit -p zephyra-vulkan` | ✅ 通过；**这只证明能编译，不证明 GPU 能用** —— surface 路径按设计返回未实现 |
| macOS（交叉目标，含测试） | `cargo check --target x86_64-apple-darwin -p zephyra-winit -p zephyra-vulkan --tests` | ✅ 通过（含新增平台分派测试的编译；无法在本机运行 macOS 二进制） |
| WSL2 Ubuntu 24.04 | `cargo --version` | ❌ 环境内没有 Rust 工具链（`cargo: not found`）；未安装系统包，因此 WSL 本地构建未执行。Linux 验证改用 Windows 上的 Linux 交叉目标完成；Linux 真实运行时验证由 Linux 平台 agent 在 WSL 进行 |

## 7. 「初步底层支持」到底意味着什么

**它只承诺**：

1. 窗口/事件层在 Win / Linux / macOS 三个目标上都**能编译**（winit 0.30 的功劳）；
2. 有**一条**跨出 Windows 的真实 GPU 路径：`zephyra-vulkan` + Wayland（WSLg 实测）；
3. 平台能力查询按目标分派，且不支持的能力**如实降级**而不是报错；
4. 不支持的路径（macOS WSI、Linux X11、非 Windows 的 D3D11/D3D12）**明确报错或为空**，
   不伪装成「可用」。

**它不承诺**：

- macOS 能出画面（不能）；Linux 在 X11 下能出画面（不能）；
- `zephyra-winit` 在 Linux/macOS 上有任何 API（没有）；
- 三平台渲染结果逐像素一致（只有 Windows D3D11/D3D12 做过跨后端对照，Vulkan 仅与 Windows D3D12 做过颜色语义对齐）。

换句话说：**「初步底层支持」= 编译与窗口层跨平台 + 一条 Linux/Wayland GPU 真通路 + 缺口全部显式化**，
不是三平台 GPU 全通。
