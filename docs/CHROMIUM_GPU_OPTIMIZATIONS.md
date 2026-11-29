# Chromium GPU → ZephyraCore / ZephyraBase Optimization Inventory & Work-Package Spec

**Status:** read-only study. No source file and no `Cargo.toml` was modified by this study.
**Scope:** `E:\example\chromium\gpu` (trimmed Chromium GPU tree) read against the current
Zephyra sources in `E:\zephyra-workspace\ZephyraCore` plus the separately-versioned
`E:\zephyra-vector`.
**Date:** 2026-11-24.

---

## 0. Reading the map correctly (path corrections)

The task brief names a few paths that do not exist in this checkout. Ground truth, verified on disk:

| Brief said | Actual location |
|---|---|
| `ZephyraCore\zephyra-base\zephyra-fx\src\` | `E:\zephyra-workspace\ZephyraCore\zephyra-fx\src\` (`lib.rs`, `bridge.rs`, `cpu_only.rs`, `dev_reload.rs`) |
| `zephyra-fx/src/{texture_table,shader_cache,*}.rs` | No such files. `quad` / `text` / `texture` / `cpu_raster` / `shaders` live in the **separate repo** `E:\zephyra-vector\src\` and are re-exported by `zephyra-fx/src/lib.rs:80` (`pub use zephyra_vector::{cpu_raster, geom_clip, offscreen, pixels, quad, shaders, texture};`) |
| `ZephyraCore/AGENTS.md` | `E:\zephyra-workspace\ZephyraUI\AGENTS.md` (authoritative hard rules) |
| Vulkan backend at `zephyra-vulkan\src\` | `E:\zephyra-workspace\ZephyraCore\zephyra-base\zephyra-vulkan\src\` |

Relevant Chromium tree actually present: `command_buffer/` (common, service, client, shared_image),
`config/`, `GLES2/`, `ipc/`, `perftests/`, `vulkan/`, `webgpu/`, plus root `BUILD.gn` / `DEPS`.
There is **no** `dawn/` tree and no `gpu/`-level shader-compiler source in this snapshot; Dawn
integration is only visible through `command_buffer/service/dawn_*` and `webgpu/BUILD.gn`.

Hard rules that constrain every work package below (`ZephyraUI/AGENTS.md:159-179`):

1. `FrameCache` alone decides *what to draw this frame*; hosts only decide whether to present.
2. `zephyra-core` and `zephyra-fx` are `forbid(unsafe_code)`; unsafe only in `zephyra-base`.
   `zephyra-vector` is a separate repo with `forbid(unsafe_code)` (`zephyra-vector/src/lib.rs:1`).
3. No new unregistered syntax; appearance stays in `.zstyle`.
4. The three backends (D3D11 / D3D12 / Vulkan) stay independent; no `#[cfg]` backend selection
   inside a host. Shaders are offline-compiled (DXBC via `fxc`, SPIR-V via naga in
   `zephyra-vulkan/build.rs:1-52`) — there is no runtime shader source compilation to cache.
5. `--workspace` gates are mandatory; `ignored` GPU tests must not be un-ignored for counting.

---

## 1. Executive summary

- **45 distinct concepts inventoried**: **33 transferable** (of which 9 are *already realized*
  in our tree and need no work), **12 boundary** (must not be copied, or only their algorithm
  is transferable while the mechanism is not).
- The single most valuable finding is **not** a missing algorithm — it is a **debug-bridge-class
  leak**: the Vulkan backend allocates a fresh readback buffer/memory/command-buffer/fence per
  capture, and a fresh pair of semaphores per present (never destroyed). This is precisely the
  bug the D3D12 readback fix already solved, one backend over.
- Our pure-logic layer is already unusually strong: stable sorted `DisplayList`, zero-allocation
  `Scratch`, LRU glyph atlas with deterministic dry-run eviction, byte-identical frame skip,
  fixed-scratch reuse across frames. Chrome's "obvious" wins there are mostly **already present**.
  The real gaps are (a) bounded/memory-aware caches, (b) capability decision records, and
  (c) GPU-present lifecycle in the Vulkan backend.
- 6 disjoint work packages: 3 safe/quick wins in pure logic (WP1–WP3), 3 backend packages with
  increasing sync risk (WP4–WP6). Each owns exactly **one production file**.

---

## 2. Inventory table

Legend for **Transferable?**: `yes` = the algorithm/decision can be borrowed; `boundary` = Chrome
mechanism depends on IPC/sandbox/GPU-process/platform APIs we must not reproduce (an algorithm
note is included where one survives). `WP` = work package defined in §4; `—` = already realized
or deliberately out of scope.

### 2.1 Memory allocation, pooling, resource lifetime

| # | Chrome GPU concept | Chromium source:line | Our current equivalent (file + approach) | Gap / optimization opportunity | Transferable? | WP |
|---|---|---|---|---|---|---|
| T01 | Buffer shadow copy + per-range max-value cache; shadow only when cheap | `command_buffer/service/buffer_manager.h:36-57`, `:117-149`, `:183-216` | `zephyra-vector/src/render/quad.rs:1174-1232` (`Scratch` reuses 6–8 Vecs, capacity only grows); `DisplayList::clear` keeps capacity at `zephyra-vector/src/paint.rs:628-632` | No general *bounded* staging/shadow buffer pool; caches are per-structure, not centrally size-limited | yes | WP6 |
| T02 | Transfer-buffer registry with explicit create/destroy and byte accounting | `command_buffer/service/transfer_buffer_manager.h:22-49`; `command_buffer/common/command_buffer.h:108-129` | D3D12 `zephyra-base/zephyra-winit-d3d12/src/renderer.rs:313-325`, `:4022-4105` (`StreamBuffer`: grow-on-demand, retire list, frame-head reclaim, `last_vertex_bytes` skip) | Retired blocks are dropped at frame head instead of pooled across frames/sizes; no shared pool across windows | yes | WP6 |
| T03 | Readback shadow allocation reused across captures | `command_buffer/service/buffer_manager.h:108-110` (`SetReadbackShadowAllocation` / `TakeReadbackShadowAllocation`); `command_buffer/client/internal/mappable_buffer_ahb.cc:101-104` (`shared_memory_pool_->MaybeAllocateBuffer`); `mappable_buffer_dxgi.cc:135-158` (premapped memory reuse) | D3D12: fixed — `zephyra-base/zephyra-winit-d3d12/src/swapchain.rs:37-55` (`readback_can_reuse` pure fn), `:406-489` (cached `Staging`). **Vulkan: not fixed** — `zephyra-base/zephyra-vulkan/src/surface.rs:825-995` creates+destroys buffer, memory, command buffer and fence on **every** capture | Port the D3D12 `can_reuse` decision + Chrome `MaybeAllocateBuffer` pool to the Vulkan readback path | yes | **WP4** |
| T04 | `MemoryCache`: LRU + non-destructive limit update + forced eviction + hit trace event | `command_buffer/service/memory_cache.h:19-41`, `:43-101` | `zephyra-vector/src/text/atlas.rs:126-243` (pluggable `EvictionPolicy`, deterministic `LruEviction`), `:428-452` (revision/evictions). `zephyra-vector/src/icon/registry.rs:126-171` uses bounded 128-entry **clear-on-full**, deliberately not LRU | Icon mesh cache and PSO cache have no memory-pressure response; Atlas is bounded by fixed side, not by available memory | yes | WP1, WP6 |
| T05 | `ServiceTransferCache`: lock/unlock, reuse counters, LRU, timed prune, memory coordinator | `command_buffer/service/service_transfer_cache.h:37-45`, `:78-160` (note `num_reuse` at `:117`) | D3D12 `TextureTable` (`renderer.rs:577-633`), Vulkan `ExtPool` (`zephyra-base/zephyra-vulkan/src/ext.rs:294-298`); `dst_copy_revision` one-copy-per-frame (`renderer.rs:332-360`, `:1915-1920`) | No unified reuse-count telemetry or budget across texture/geometry caches | yes | WP3 |
| T06 | `IdAllocator` free-list/range reuse + `IdManager` client↔service mapping | `command_buffer/common/id_allocator.h:25-64`; `command_buffer/service/id_manager.h:20-47` | `zephyra-core/src/id.rs:46-78` (`ElementKey` is a value `str`/`u64`, no allocator/free-list) | Low value: keys are value-semantic; no numeric-ID exhaustion path. Do **not** add an allocator just for symmetry | yes | — |
| T07 | `MultiDrawManager` batches many draws into one call with reusable `ResultData` vectors | `command_buffer/service/multi_draw_manager.h:23-125` (esp. `:34-55`, `:64-95`) | `zephyra-vector/src/render/quad.rs:920-1071` (`DrawRun`, `push_run`, `merge_runs`): merges *adjacent* same-texture/same-blend runs, deliberately no reorder | We already batch at the contract level; no multi-draw API exists in D3D11/D3D12/Vulkan. Value is in exposing a **batch hint** to hosts, not in adding a draw API | yes | WP3 |
| T08 | `Flush(put_offset)` vs `OrderingBarrier(put_offset)` — separate "make visible now" from "order before later work" | `command_buffer/common/command_buffer.h:83-95` | D3D12 `Renderer::record` → one `ExecuteCommandLists`; `Gpu::wait_gpu` deferred until first present (`zephyra-base/zephyra-winit-d3d12/src/swapchain.rs:753-755`, `:795`, `:874`) | Already realized for D3D12. Vulkan does not defer: `device_wait_idle()` every frame (`zephyra-vulkan/src/host.rs:688-691`) | yes | WP5 |
| T09 | Ring-buffer generation / token / set-get-buffer count for out-of-order safety | `command_buffer/common/command_buffer.h:20-58` | `WindowTargets.frame_index` (`renderer.rs:1057`), `GlyphAtlas::revision` (`atlas.rs:442-447`), `dst_copy_revision` (`renderer.rs:332-360`) | Equivalent *revision* concept already realized; token/generation is IPC-specific | yes | — |
| T10 | Data-oriented raster command format (autogen structs, fixed enums) | `command_buffer/common/raster_cmd_format.h`, `raster_cmd_format_autogen.h`, `raster_cmd_ids.h` | `zephyra-vector/src/paint.rs:78` (`Command`), `:506-521` (`Item`/`DisplayList`), stable sort at `:534-540` | Already realized and better (stable sort is a cache-hit precondition, documented at `:536-537`). Do **not** copy the autogen machinery | yes | — |
| T11 | Draw merging only when legal; no reorder of translucent work | `multi_draw_manager.h:34-55` + `gles2_cmd_decoder` blend-state logic | `quad.rs:977-1009` (`push_run`) with explicit "adjacent only" rationale at `:914-918` and `:958-976` | Already realized, including the guard rail against stale runs | yes | — |
| T12 | Index generation/upload avoidance when contents unchanged | `command_buffer/common/raster_cmd_format*` + `quad.rs` equivalent | `quad.rs:270-330` (`expand_indices*`), D3D12 `last_index_bytes` comparison at `renderer.rs:3130-3149` and `clear_retired` at `:2743-2748` | Upload skip already realized; generation itself still O(quads) per frame but cheap and capacity-reused | yes | — |
| T13 | Dirty-state masks: only re-apply GL state whose tracked value changed | `gles2_cmd_decoder_unittest_drawing.cc:71`, `:494-556`; `command_buffer/service/context_state.h:38-148` (bound-resource shadow) | `zephyra-core/src/node.rs:10` (`Dirty` kinds), `zephyra-core/src/frame.rs:446-518` (dirty scan + full-frame fallback), `paint.rs` repaint-only keys | Already realized at the *tree* level. Missing: per-resource state shadow in backends (PSO/blend/descriptor), which WP6 addresses for PSOs | yes | WP6 |
| T14 | Framebuffer-completeness cache avoids repeated validation | `command_buffer/service/framebuffer_completeness_cache.h` (file-level) | `FrameOutcome::Unchanged` (`zephyra-core/src/frame.rs:115-134`, `:498-518`) — byte-identical frame ⇒ skip paint **and present** | Already realized; stronger than a completeness cache | yes | — |
| T15 | `ProgramCache`: SHA-1 shader/program signature, linked-status map, compiled-shader set, `Trim(limit)`, `Evict` | `command_buffer/service/program_cache.h:33-49`, `:80-149`, `:158-174`; `memory_program_cache.h:30-193` (LRU + `MemoryConsumer`) | D3D12 PSO cache key `(ps_index, mode, samples, nv12)` at `zephyra-base/zephyra-winit-d3d12/src/renderer.rs:1923-1951` — lazy, but **unbounded, no eviction/trim**. Vulkan: `vk::PipelineCache::null()` at `zephyra-vulkan/src/renderer.rs:3511`, `:3661` | Add a content-addressed, bounded key cache with deterministic eviction; then give Vulkan a real pipeline-cache handle and D3D12 a trim path | yes | **WP2** (key/LRU logic), WP6 (backend apply) |
| T16 | `GrShaderCache`: `HashingLRUCache`, pending disk write, prefetched flag, memory pressure, `StoreVkPipelineCacheIfNeeded` | `command_buffer/service/gr_shader_cache.h:28-39`, `:57-75`, `:94-149` | No cache module; shader *source* is offline-compiled only (`zephyra-vector/src/shaders.rs:11-43`, `zephyra-vulkan/build.rs:1-52`) | Algorithm (key → LRU → optional persistence, hit/miss counters) is transferable; disk backend is not | yes | WP2 |
| T17 | `GpuPersistentCache`: memory-cache front + disk backend, first-loaded-key metadata preload, async writes, hit/miss taxonomy | `command_buffer/service/gpu_persistent_cache.h:46-107`, `:172-238` | None | Transferable as a *contract* (cache prefix, `kHitMemory/kHitDisk/kMiss*`, metadata preload). Do not copy `persistent_cache::` component or disk plumbing | yes | WP2 |
| T18 | `GpuFeatureInfo`: per-feature **status enum** (Enabled / Blocklisted / Disabled / Software / Undefined) + applied-entry indices + disabled extensions | `config/gpu_feature_info.h:26-76` | `zephyra-base/zephyra-render-ext/src/capability.rs:5-122` — 6 booleans, builder, `enabled_list`/`disabled_list`; no status, reason, or precedence | Replace/augment with a decision record: status + reason + source, deterministic precedence, diagnostic list | yes | **WP1** |
| T19 | `GpuControlList` declarative rule matching (OS, numeric ops between/EQ/LT/…, version style, multi-GPU category) | `config/gpu_control_list.h:25-95` | None | Deterministic pure rule evaluator with explicit precedence; no JSON/control-list distribution | yes | WP1 |
| T20 | `GpuDriverBugWorkarounds::Append`: boolean `||`, integer `min()`, IDs → set | `config/gpu_driver_bug_workarounds.h:21-44` | None | Merge semantics needed when multiple backends/probes contribute constraints | yes | WP1 |
| T21 | `DevicePerfInfo`: perf tier inputs (RAM, disk, cores, feature level, discrete GPU, software rendering) | `config/device_perf_info.h:41-69` | `zephyra-base/zephyra-platform-win/src/telemetry.rs` (process telemetry) is measurement, not tiering; `capability.rs` has no tier | A `PerfTier` decision feeding cache sizes (atlas side, PSO budget, descriptor count) | yes | WP1 (+ WP6) |
| T22 | `skia_limits`: derive resource/glyph cache byte limits from available memory | `config/skia_limits.h:14-24` | Fixed `ATLAS_SIZE = 2048` (`zephyra-vector/src/text/atlas.rs:85`, 4 MB resident per `:474-479`); fixed PSO/descriptor counts | Derive limits from a tier/memory budget; keep the atlas side fixed only if justified by measurement | yes | WP1 (decision), WP6 (apply) |
| T23 | `FeatureInfo`: runtime extension/feature detection table feeding one shared record | `command_buffer/service/feature_info.h:33-120` | Backends probe ad hoc (D3D12 NV12 implicit-SRV probes in tests; Vulkan physical-device selection) | One `BackendFeatureRecord` with `probe()`/`degrade()` decisions, populated by each backend independently | yes | WP1 |
| T24 | `SwapBuffersFlags::kVSyncParams` / present flags | `command_buffer/common/swap_buffers_flags.h:11-16` | D3D12 `present_one(chain, sync_interval)` (`swapchain.rs:717-755`); Vulkan `PresentModeKHR::FIFO` (`surface.rs:684`, `:707`) | Already realized; no per-frame flag negotiation needed | yes | — |
| T25 | `Scheduler` priority, `ShouldYield`, task graph — *only* the present-decision part is transferable | `command_buffer/service/scheduler.h:30-170`, `task_graph.h` | Vulkan host `present_interval` + `last_present_at` + visibility gate (`zephyra-vulkan/src/host.rs:131-134`, `:1110-1163`) | Extract a deterministic `should_present(now, dirty, visible)` policy with unit tests; do **not** import the task graph | yes (partial) | WP3 |
| T26 | Vulkan swapchain owns **per-image** acquire/present semaphores and a `GetOrCreateSemaphores` / `ReturnSemaphores` pool | `vulkan/vulkan_swap_chain.h:115-122`, `:152-157`, `:198-204` | `zephyra-vulkan/src/surface.rs:766-778` creates a semaphore per `acquire()`; `host.rs:641-645` creates another per frame; **neither is destroyed** in production (tests do destroy them at `renderer_tests.rs:339-341`) | Highest-severity concrete gap: per-frame leak + avoidable driver object churn | yes | **WP4** (acquire side), WP5 (signal side) |
| T27 | `VulkanFenceHelper`: `GetFence` recycles, generation IDs, `EnqueueCleanupTaskForSubmittedWork`, `ProcessCleanupTasks` once per frame | `vulkan/vulkan_fence_helper.h:26-130`, `:135-169` | `zephyra-vulkan/src/host.rs:141-143` owns one persistent command buffer + one fence, but then calls `device_wait_idle()` (`:688-691`), and readback creates its own fence per capture (`surface.rs:960-965`) | Replace global idle wait with fence-signalled deferred cleanup (generation IDs); reuse readback fence | yes | **WP4**, WP5 |
| T28 | `VulkanCommandPool` created once, explicit `Destroy()` after GPU drain | `vulkan/vulkan_command_pool.h:20-48` | `Device.command_pool` created once (`zephyra-vulkan/src/surface.rs:471-505`); readback allocates/frees a command buffer per capture (`surface.rs:862-871`, `:990-991`) | Pool the readback command buffer alongside the staging buffer | yes | WP4 |
| T29 | D3D12 first-present flush / deferred `wait_gpu` | `swapchain.rs:753-755`, `:795`, `:874` (our side); Chromium analogue `command_buffer.h:83-95` | Already realized on D3D12; absent on Vulkan (T08) | Cross-backend parity only | yes | WP5 |
| T30 | Wall / CPU / GPU timing triad with named metrics and aggregation | `gpu/perftests/measurements.h:20-56` | `zephyra-core/src/frame.rs:136-176` (`StageTimings`, CPU µs, always-on), `zephyra-fx/src/cpu_only.rs:67-115` (`StageTimes`), debug-bridge `PerformanceProfiler` in `zephyra-fx/src/bridge.rs` | No GPU time, no rolling p50/p95, no hit/miss counters. Add deterministic counters/percentiles in core; GPU timing stays a host concern | yes | **WP3** |
| T31 | `GpuTracer` / `DebugMarkerManager` / memory-dump providers | `command_buffer/service/gpu_tracer.h`, `debug_marker_manager.h`, `memory_cache.h:61-70` | Bridge `FrameStats` + `ZEPHYRA_TRACE`; Windows `ProcessTelemetry` (`zephyra-platform-win/src/telemetry.rs`) | Add cache reuse / allocation counters to `FrameStats` (pure counters), not a tracing framework | yes (partial) | WP3 |
| T32 | Multi-backend abstraction via `DecoderContext` / implementation factory | `command_buffer/service/decoder_context.h`, `vulkan/vulkan_implementation.h`, `vulkan/init/vulkan_factory.h` | `zephyra-render-ext` traits (`capability.rs:120-122`, `registration.rs:688-796` incl. `pipeline_cache_version()` at `:796`) | Already realized; do not add a fourth abstraction layer | yes | — |
| T33 | Fixed-size descriptor pool with per-frame reset (state dedup) | `vulkan/vulkan_util` + `vulkan/renderer` patterns; `command_buffer/service/context_state.h:38-148` (bind shadow) | `zephyra-vulkan/src/renderer.rs:571`, `:848-871` (pool created once), `:1950-1955` (`reset_descriptor_pool` after `wait_for_fences`) | Already realized; keep. Only the pipeline cache handle is missing (T15) | yes | — |

### 2.2 Boundary / do-not-copy

| # | Chrome mechanism | Chromium source | Why it is a boundary | Transferable remnant |
|---|---|---|---|---|
| B01 | Mojo IPC, command-buffer proxy, GPU channel | `ipc/common/*.mojom`, `ipc/client/command_buffer_proxy_impl.*`, `ipc/service/gpu_channel.*` | Zephyra is single-process; `DisplayList` is the only core↔backend contract (`zephyra-vector/src/paint.rs:515-521`) | Batch hints only, not message passing |
| B02 | GPU process model, sandbox, watchdog, disk-cache host | `ipc/service/gpu_watchdog_thread.*`, `ipc/host/gpu_disk_cache.*`, `command_buffer/service/gpu_service*` | No process boundary, no sandbox, no Mojo | None; disk-cache *algorithm* already covered by T17 |
| B03 | Shared images, mailboxes, sync tokens across processes | `command_buffer/common/mailbox.h`, `sync_token.h`, `command_buffer/service/shared_image/` (hundreds of files) | Cross-process handle sharing is out of scope; our `TextureRef` is an opaque in-process name | Per-resource revision/generation (T09) |
| B04 | VMA suballocation / heap budget (`vma_wrapper`) | `vulkan/vma_wrapper.h:25-108`, `skia_vk_memory_allocator_impl.*` | Pulling in VMA would violate the zero-dep/unsafe rules; our Vulkan backend uses raw `ash` | *Idea*: budget-aware allocation; deferred to a future backend RFC |
| B05 | Dawn / WebGPU wire | `webgpu/BUILD.gn`, `command_buffer/service/dawn_wire_server.*`, `webgpu_decoder.*`, `dawn_caching_interface.*` | We explicitly do not use wgpu (Vulkan backend is raw ash per `AGENTS.md:170-179`) | Cache *interface* shape only (already in WP2) |
| B06 | ANGLE shader translation / GLES2 emulation | `command_buffer/service/shader_translator.*`, `gles2_cmd_decoder*` autogen, `GLES2/gl2extchromium.h` | We compile shaders offline; no runtime GLSL→HLSL translation exists | None |
| B07 | Vulkan validation layers / platform device-selection machinery | `vulkan/vulkan_instance.*`, `vulkan/win32/*`, `vulkan/android/*` | Platform plumbing; our device selection lives in `zephyra-vulkan/src/surface.rs:309-505` | Capability record (WP1) consumes its results |
| B08 | SIMD / hand-optimized texture copy and raster | `command_buffer/common/gles2_cmd_copy_texture_chromium_utils.*`, Skia/Ganesh | `forbid(unsafe_code)` in core/fx/vector; SIMD would have to live in `zephyra-base` and is not justified without a profile | None for now |
| B09 | Driver blocklist JSON distribution / control-list data pipeline | `config/gpu_control_list*.cc/.json`, `process_json.py`, `gpu_driver_bug_list.json` | This is release infrastructure, not an algorithm; no upstream feed exists for us | Hand-maintained deterministic rules only (WP1) |
| B10 | Chrome's command-buffer ring allocation / transfer-buffer shared-memory backing | `command_buffer/common/buffer.h:22-130`, `command_buffer/service/command_buffer_service.*` | Ring buffers exist to cross a process boundary; our `Scratch` already provides the in-process equivalent | Already realized (T01/T12) |
| B11 | Shared-image pool service (cross-process image pooling) | `command_buffer/service/shared_image/shared_image_pool_service.*` | Same as B03 | Texture-table reuse (T05) |
| B12 | Persistent cache component + async disk write task runner | `components/persistent_cache/…` via `gpu_persistent_cache.h:25-28`, `:57-73` | We have no disk-cache component and no GPU process to own it | In-memory bounded cache + optional byte serialization hook only |

**Tally:** transferable = 33 (T01–T33); boundary = 12 (B01–B12); total = 45.
Of the 33 transferable, **9 are already realized** (T06, T09, T10, T11, T12, T14, T24, T32,
T33 — the `—` rows in the WP column) and need no implementation. T29 is realized on D3D12 only
and needs a Vulkan parity pass (WP5).

---

## 3. Value vs risk prioritization

| Quadrant | Items | Rationale |
|---|---|---|
| **High value / low risk — do first** | WP1 capability decision record; WP2 cache key + LRU logic; WP3 frame counters + present policy | Pure logic in safe crates, deterministic unit tests, no device required; they also create the vocabulary WP4–WP6 consume |
| **High value / medium risk** | **WP4 Vulkan readback + acquire-semaphore pooling** (`surface.rs`) | Self-contained per-object reuse; failure modes are deterministic (double-free / layout not restored) and testable with counters. Directly analogous to the shipped D3D12 fix |
| **High value / high risk** | **WP5 Vulkan present sync** (`host.rs`) | Removing `device_wait_idle()` changes GPU/CPU overlap and lifetime rules. Must be staged behind fence-generation cleanup and validated on real hardware |
| **Medium value / medium risk** | WP6 D3D12 PSO cache budgeting (`renderer.rs`) | Bounded eviction is pure logic, but PSO creation/destruction timing needs a device. Lower urgency because D3D12 already has lazy caching and zero-allocation stream buffers |
| **Explicitly deferred** | B04 VMA, B08 SIMD, all B01–B03/B05–B07/B09–B12 | Wrong layer, wrong dependency profile, or wrong process model |

**Top quick wins (ranked):**
1. **WP4** — Vulkan readback/acquire object reuse. This is a *bug-shaped* gap, not a nice-to-have:
   production leaks two semaphores per frame and allocates a full staging chain per capture.
2. **WP2** — bounded, content-addressed pipeline/PSO cache logic. Chrome's `ProgramCache`
   (SHA-1 + LRU + `Trim`) and `GrShaderCache` (`StoreVkPipelineCacheIfNeeded`) map cleanly onto
   our unbounded D3D12 PSO map and `PipelineCache::null()` Vulkan calls.
3. **WP1** — capability decision record. Turns 6 booleans into an auditable, deterministic
   status with reasons; prerequisite for memory-derived limits.
4. **WP3** — frame counters + present policy. Extends the already-always-on `StageTimings`
   instead of adding a new profiling framework.

---

## 4. Work packages (6, disjoint, one owned production file each)

> **Test placement rule:** per `ZephyraUI/AGENTS.md:250-266`, test *bodies* do not live in the owned
> production file; they go under the crate's `tests/unit/` tree and are attached with
> `#[path = …] mod tests;`. Those test files are supporting artifacts, not additional owned
> package files. The Vulkan crate additionally has an existing `src/renderer_tests.rs` /
> `src/tests/` convention (`renderer_tests.rs:1-13`) — extend that rather than inventing a third.

### WP1 — Capability decision record and deterministic degradation rules

- **Owns exactly:** `E:\zephyra-workspace\ZephyraCore\zephyra-base\zephyra-render-ext\src\capability.rs`
- **Borrows from:** T18 (`config/gpu_feature_info.h:26-76`), T19 (`config/gpu_control_list.h:25-95`),
  T20 (`gpu_driver_bug_workarounds.h:21-44`), T21 (`device_perf_info.h:41-69`),
  T22 (`skia_limits.h:14-24`), T23 (`feature_info.h:33-120`).
- **Scope:** add `FeatureStatus { Enabled, Disabled, Blocklisted, Software, Unknown }`,
  `FeatureDecision { status, reason, source }`, a `BackendFeatureReport` holding decisions keyed by
  feature name, deterministic `merge()` (boolean OR for flags, `min` for numeric caps — same
  semantics as `GpuDriverBugWorkarounds::Append`), and `PerfTier` → suggested cache-budget values.
  Keep the existing 6 booleans as a compatibility view built from the report. No JSON, no
  OS/version parsing data feed (B09), no backend imports.
- **Acceptance (no GPU):**
  - `status_precedence_is_deterministic`: blocklisted beats software beats disabled beats enabled
    regardless of merge order (property: 20 randomized orderings → same report).
  - `workaround_merge_uses_or_and_min`: mirrors `gpu_driver_bug_workarounds.h:30-33`.
  - `perf_tier_selects_cache_budget`: low tier yields strictly smaller atlas/PSO/descriptor budgets.
  - `legacy_booleans_match_report`: for every feature, `BackendCapabilities::has(cap)` equals the
    derived view; existing 5 unit tests in `capability.rs:124-230` still pass unchanged.
  - `unknown_never_enables`: a missing probe yields `Unknown`, and `enabled()` is false.
- **Needs live GPU:** none for the decision record. Backend probing that *feeds* it is validated
  where each backend already probes today (not part of this package).

### WP2 — Content-addressed, bounded cache key + LRU logic

- **Owns exactly:** `E:\zephyra-workspace\zephyra-vector\src\shaders.rs`
- **Borrows from:** T15 (`program_cache.h:33-49`, `:80-149`; `memory_program_cache.h:30-193`),
  T16 (`gr_shader_cache.h:94-149`, `:75`), T17 (`gpu_persistent_cache.h:172-218`).
- **Scope:** add a pure, `forbid(unsafe_code)` module section providing
  `PipelineCacheKey` (backend id, shader stage/entry, target format, blend mode, sample count,
  device/driver fingerprint) with a stable byte serialization and a 64-bit non-cryptographic hash
  (we do **not** need SHA-1's security properties), plus a bounded `CacheStore<K,V>` with LRU
  eviction, byte accounting, `shrink_to(limit)`, hit/miss/eviction counters and an optional
  `serialize()/deserialize()` byte hook for a future persistent backend. **Do not** implement
  disk I/O (B12) or mutable global state. Do not change the existing precompiled-DXBC constants
  (`shaders.rs:40-43`, `:145-180`).
- **Acceptance (no GPU):**
  - `key_is_stable_across_runs`: same logical inputs → identical serialized bytes and hash.
  - `key_distinguishes_every_dimension`: flipping each of the 6 fields changes the hash.
  - `lru_evicts_least_recently_used`: deterministic sequence, exact survivor set asserted.
  - `byte_accounting_matches_sum`: `total_bytes()` equals sum of `value.len()` for all entries.
  - `shrink_to_releases_exact_excess` and `zero_limit_empties_store`.
  - `counters_are_monotonic`: hits + misses = lookups; evictions ≤ insertions.
  - `no_unsafe`: `cargo tree -p zephyra-vector --depth 1` still only shows the declared pure deps.
- **Needs live GPU:** only the *application* of this store to real PSO/pipeline handles (WP6 and a
  future Vulkan hookup). Key/LRU correctness is fully CPU-testable.
- **Boundary:** no disk cache, no `persistent_cache::` component, no Dawn wire interface.

### WP3 — Frame-level counters and a deterministic present policy

- **Owns exactly:** `E:\zephyra-workspace\ZephyraCore\zephyra-core\src\frame.rs`
- **Borrows from:** T30 (`perftests/measurements.h:20-56`), T31 (`gpu_tracer.h`,
  `memory_cache.h:61-70`), T05 (`service_transfer_cache.h:117`), T07 (`multi_draw_manager.h:23-125`),
  T25 (`scheduler.h:149-150`).
- **Scope:** extend `StageTimings` with a fixed-size ring of recent frames and
  `p50_us()/p95_us()` (integer arithmetic, no float), add `FrameCounters` with cached/unchanged
  frame counts, paint-skip count, and a `batch_hint` derived from the `DisplayList` (command count
  and layer count — already available via `zephyra-vector/src/paint.rs:542-573`). Add a pure
  `should_present(now, dirty, visible, last_present_at, interval) -> bool` helper used by hosts;
  **never** let core decide presentation itself, only expose the decision (`AGENTS.md:161-164`).
  Keep `FrameOutcome::Unchanged` and all existing staging fields byte-for-byte compatible.
- **Acceptance (no GPU):**
  - `percentiles_ignore_zero_and_are_monotonic`: p50 ≤ p95; a single 10 000 µs outlier moves p95
    but not p50 of a 20-frame ring.
  - `unchanged_frame_does_not_increment_paint_count` and `counters_saturate_not_wrap`.
  - `should_present_respects_interval_and_visibility`: dirty but occluded ⇒ false; clean ⇒ false;
    dirty + visible + interval elapsed ⇒ true; deterministic with an injected `Instant`.
  - `stage_timings_sum_stays_consistent` (`frame.rs:169-176`) with the ring added.
  - `zero_allocation_steady_state`: `RenderFrame::frame` does not grow its counter Vec after warmup.
- **Needs live GPU:** none. GPU timestamp queries, if ever added, belong to hosts, not to core.

### WP4 — Vulkan readback and acquire-object reuse pool (the readback analogy package)

- **Owns exactly:** `E:\zephyra-workspace\ZephyraCore\zephyra-base\zephyra-vulkan\src\surface.rs`
- **Borrows from:** T03 (`buffer_manager.h:108-110`, `mappable_buffer_ahb.cc:101-104`),
  T26 (`vulkan_swap_chain.h:115-122`, `:152-157`, `:198-204`), T27 (`vulkan_fence_helper.h:26-130`),
  T28 (`vulkan_command_pool.h:20-48`).
- **Scope:** inside `Surface`, add (1) a cached readback staging set `(buffer, memory, command
  buffer, fence)` with a pure `can_reuse(cached_footprint, needed) -> bool` decision mirroring
  `readback_can_reuse` (`zephyra-winit-d3d12/src/swapchain.rs:37-55`), reused by `read_back()`
  (`surface.rs:825-995`); (2) a bounded semaphore pool for `acquire()` (`:766-778`) with
  `get_or_create()` / `return_semaphore()` and a documented in-flight cap; (3) reuse the single
  existing `Device.command_pool` command buffer instead of allocate/free per capture. All objects
  are still destroyed in `Drop`/resize, and the swapchain image layout round-trip at
  `:883-957` stays untouched.
- **Acceptance (no GPU):**
  - `readback_can_reuse_exact_footprint`: bit-for-bit parity with the D3D12 helper's truth table
    (same 4 cases as `zephyra-winit-d3d12/tests/unit/tests/swapchain_tests.rs:12-28`) using a
    pure helper in this file.
  - `staging_pool_does_not_grow_on_equal_or_smaller_capture`: deterministic fake allocator counts
    `create_buffer`/`allocate_memory`/`create_fence` calls; warm-up 1, then 12 captures of equal
    and smaller size ⇒ **0** new allocations (mirrors D3D12's consecutive-capture regression test
    at `zephyra-fx/tests/unit/bridge.rs:280-300`).
  - `staging_pool_reallocates_only_when_viewport_grows`, and the new pitch is propagated to the
    copy region.
  - `semaphore_pool_reclaims_after_return`: 100 acquire/return cycles ⇒ ≤ N live semaphores
    (N = swapchain image count + small slack), count exposed for the test.
  - `layout_is_restored_on_reuse`: assertion that a reused staging path still emits both barriers.
- **Needs live GPU:** consecutive MCP `capture_animation` shots without OOM; `ZEPHYRA_FRAME_DUMP`
  byte-identical before/after; Vulkan validation layers report no use-after-free; resize stress.

### WP5 — Vulkan present synchronization without a global stall

- **Owns exactly:** `E:\zephyra-workspace\ZephyraCore\zephyra-base\zephyra-vulkan\src\host.rs`
- **Borrows from:** T08 (`command_buffer.h:83-95`), T26 (`vulkan_swap_chain.h:152-157`),
  T27 (`vulkan_fence_helper.h:56-130`), T29 (our D3D12 `swapchain.rs:753-755`).
- **Scope:** replace the per-frame `create_semaphore` at `host.rs:641-645` with a per-window
  reusable signal semaphore returned to a small pool; replace `device_wait_idle()` at `:688-691`
  with a fence-generation scheme: submit with a rotating fence set, `wait_for_fences` on the
  *oldest* fence, run deferred cleanup only for retired generations, and keep the existing
  `present_interval` visibility gate (`:1110-1163`). Keep the one-command-buffer/one-fence fast
  path for the first frame. Do not touch `surface.rs` (WP4) or introduce a second backend.
- **Acceptance (no GPU):**
  - `fence_generation_order_is_monotonic` and `cleanup_runs_only_for_retired_generations`
    (pure state machine with fake fence handles).
  - `signal_semaphore_pool_has_bounded_live_count`: 200 present cycles with timely returns ⇒
    live count ≤ 3 (asserted via a test-only counter).
  - `present_decision_matches_wp3_helper`: host uses `frame::should_present` rather than its own
    duplicated interval math.
  - `no_object_created_in_steady_state_present`: counters for create/submit/wait show only waits
    after warmup.
- **Needs live GPU:** mandatory. FPS/frame-time comparison before/after (`zephyra dev` +
  `analyze_performance`), validation-layer clean run, device-loss and resize/occlusion recovery,
  and a deliberate slow-frame test to prove no use-after-free when cleanup lags 2–3 frames.
  This package is **not** shippable on unit tests alone.

### WP6 — Bounded PSO/pipeline state cache and memory-pressure trim (D3D12)

- **Owns exactly:** `E:\zephyra-workspace\ZephyraCore\zephyra-base\zephyra-winit-d3d12\src\renderer.rs`
- **Borrows from:** T01/T02 (`buffer_manager.h:36-57`, `transfer_buffer_manager.h:22-49`),
  T13 (`context_state.h:38-148`), T15 (`program_cache.h:124-149`), T22 (`skia_limits.h:14-24`),
  T33 (`renderer.rs:848-871`, `:1950-1955` on the Vulkan side as the parity reference).
- **Scope:** replace the unbounded `psos` map (`renderer.rs:1923-1951`) with a bounded store keyed
  by the existing `(ps_index, mode, samples, nv12)` tuple, using WP2's key/LRU logic through a
  small backend adapter; add `trim_cache_to(budget)` called from frame start; derive the budget
  from WP1's `PerfTier`. Preserve the lazy-create behaviour and the `verify-byte-identical` PSO
  diagnostics. **Do not** change `StreamBuffer` semantics (`reserve`/`record_upload`/`clear_retired`
  at `:4022-4176`) — that is already the correct analogue of Chrome's buffer reuse; only ensure
  the retire list does not grow across frames when no resize occurs.
- **Acceptance (no GPU):**
  - `pso_key_round_trip_and_lru_order`: key tuple survives serialize/deserialize; eviction order
    asserted with a fake PSO value type.
  - `trim_removes_only_unused_entries`: entries with a live refcount are never evicted.
  - `budget_from_low_tier_is_strictly_smaller` than default; zero budget disables caching without
    changing rendered output (fake command list).
  - `retire_list_is_empty_after_clear_retired` across 100 simulated frames at constant load.
- **Needs live GPU:** PSO creation counts before/after under a long session with many blend modes
  and resolutions; `pso_bisect` / `nv12_probe` / `command_validation` ignored suites; a real
  memory-pressure scenario. No pixel-difference expected.

### Dependency order

```
WP1 (capability vocabulary) ─┐
WP2 (cache key + LRU logic) ─┼─> WP6 (D3D12 PSO budget)
WP3 (counters + present helper) ──> WP5 (Vulkan host uses the helper)
WP4 (Vulkan surface pooling) ──> WP5 (fence/semaphore lifetime assumptions)
```

WP1–WP3 are independent of each other and can land in parallel. WP4 should precede WP5. WP6
depends on WP1+WP2 but not on WP4/WP5.

---

## 5. Honest boundaries — what must NOT be copied

1. **Mojo IPC / command-buffer proxy / GPU channel** (`ipc/`, `command_buffer/client/command_buffer_proxy_impl.*`).
   Zephyra has one process and one contract (`DisplayList`). Adding a command transport would
   violate `AGENTS.md:161-166`.
2. **GPU process, sandbox, watchdog, out-of-process disk cache** (`ipc/service/gpu_watchdog_thread.*`,
   `ipc/host/gpu_disk_cache.*`). No analogue; do not simulate.
3. **Mailboxes, sync tokens, shared-image pools, cross-process handles**
   (`command_buffer/common/mailbox.h`, `sync_token.h`, `command_buffer/service/shared_image/`).
   Our `TextureRef` is an in-process opaque name; cross-process lifetime is not a problem we have.
4. **Dawn / WebGPU wire and shader-cache interfaces** (`webgpu/`, `command_buffer/service/dawn_*`).
   Our Vulkan backend is raw ash, explicitly not wgpu (`AGENTS.md:170-179`).
5. **ANGLE shader translation / GLES2 emulation / extension autogen**
   (`command_buffer/service/shader_translator*`, `GLES2/`). Our shaders are offline-compiled;
   there is no runtime source to cache.
6. **Driver blocklist data pipeline** (`config/gpu_control_list*.json`, `process_json.py`). Copy the
   *decision record* (WP1), not the release infrastructure.
7. **VMA, Skia/Ganesh, SIMD copy kernels** (`vulkan/vma_wrapper.*`, `gles2_cmd_copy_texture_chromium_utils.*`).
   New dependencies and/or unsafe would break the isolation gates (`AGENTS.md:33`, `:165-166`).
8. **Ring-buffer transfer allocation** (`command_buffer/common/buffer.h:22-130`,
   `common/command_buffer.h`). Its reason for existing is a process boundary we do not have; our
   `Scratch` (T01) plus `StreamBuffer` (T02) already cover the in-process case.
9. **"Just un-ignore the GPU tests" is not a boundary crossing but a gate violation.**
   `AGENTS.md:87-95` forbids deleting `#[ignore]` to improve counts.

---

## 6. Special note — the readback fix and its analogues

**What we just fixed:** D3D12 `record_readback` previously allocated a new committed READBACK
resource on every capture; consecutive screenshots exhausted memory. The fix is
`zephyra-base/zephyra-winit-d3d12/src/swapchain.rs:37-55` (`readback_can_reuse`, a pure footprint
predicate) plus `:406-489` (cached `Staging`, with the driver pitch written back into the
footprint) and the regression tests at `zephyra-winit-d3d12/tests/unit/tests/swapchain_tests.rs:12-28`
and `zephyra-fx/tests/unit/bridge.rs:280-300` (transient failure must not latch "unsupported").

**Chromium analogues that validate the pattern:**

- `command_buffer/service/buffer_manager.h:108-110` — `SetReadbackShadowAllocation` /
  `TakeReadbackShadowAllocation`: the readback staging allocation is *owned by the buffer object*
  and taken/returned, not allocated at the capture site.
- `command_buffer/client/internal/mappable_buffer_ahb.cc:101-104` and
  `mappable_buffer_dxgi.cc:135-158` — `shared_memory_pool_->MaybeAllocateBuffer(buffer_size)` and
  premapped-memory reuse: pooled staging memory, allocated once per size class.
- `command_buffer/service/service_transfer_cache.h:42-45`, `:106-118` — reuse counts
  (`num_reuse`) and LRU/prune are the observability that makes such a pool safe.

**Where the same pattern is still missing:**

| Place | Current behaviour | Action |
|---|---|---|
| `zephyra-vulkan/src/surface.rs:825-995` | **Every** capture creates+destroys buffer, device memory, command buffer and fence | **WP4** — exact analogue of the D3D12 fix |
| `zephyra-vulkan/src/surface.rs:766-778` + `host.rs:641-645` | Two semaphores created per frame, never destroyed; Chrome reuses per-image semaphores | WP4 + WP5 |
| `zephyra-winit-d3d12/src/renderer.rs:313-325`, `:4022-4105` | Vertex/index `StreamBuffer` **already** reuses storage, skips identical uploads, and retires old blocks until frame end — no change needed; retire list should be asserted empty at frame head (WP6) | verify only |
| `zephyra-vulkan/src/renderer.rs:848-871`, `:1950-1955` | Descriptor pool already created once and reset per frame — already correct | verify only |
| `zephyra-winit-d3d12/src/renderer.rs:1923-1951` | PSO map caches handles but never evicts; Chrome's `ProgramCache::Trim` / `MemoryCache` bound and trim caches | WP6 |
| `zephyra-vector/src/icon/registry.rs:126-171` | 128-entry clear-on-full (deliberate; avoids per-hit LRU cost). Bounded, so not a leak — changing it needs a profile first | defer |

**Decision rule for future pools:** apply the Chrome pattern only where an object is created on a
*per-capture/per-frame* cadence with identical parameters. Do not pool objects whose parameters
change every frame (that is what `StreamBuffer::reserve` + `last_*_bytes` already handles).

---

## 7. Verification gates for any implementation of this spec

```
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                      # includes 72 ignored GPU suites by default? no: ignored stay ignored
cargo doc --no-deps --workspace             # no NEW warnings
cargo test -p zephyra-render-ext            # WP1
cargo test --manifest-path ../zephyra-vector/Cargo.toml --workspace   # WP2/WP3 (vector side)
cargo test -p zephyra-core <filter>          # WP3
cargo test -p zephyra-vulkan <filter>        # WP4/WP5 CPU-side counters
cargo test -p zephyra-winit-d3d12 <filter>   # WP6
```

Live-GPU suites (`--ignored`, manual) relevant here: `zephyra-winit-d3d12/tests/{command_validation,
d3d12_draw,glyph_draw,swapchain_draw,pso_bisect,nv12_probe}.rs`; Vulkan
`src/renderer_tests.rs`; MCP `capture_animation` / `get_stats` / `get_resources` for consecutive
captures and semaphore-leak observation. Report measurements with conditions (resolution, node
count, frame count) per `AGENTS.md:219-225`.

---

## 8. Confirmation

- This study wrote **exactly one file**: `E:\zephyra-workspace\ZephyraCore\docs\CHROMIUM_GPU_OPTIMIZATIONS.md`.
- No `.rs` file, no `Cargo.toml`, no test file, no config file was created or modified.
- No build, test, mutation run, or live-GPU action was performed; all claims above are from source
  reading with file:line evidence. Live-GPU verification items are explicitly marked as *not
  performed*.
