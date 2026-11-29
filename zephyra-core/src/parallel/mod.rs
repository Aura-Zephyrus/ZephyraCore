//! 并行调度基座（WP0）。
//!
//! # 为什么只有一个调度器
//!
//! 本模块是框架**唯一**的并行计算入口，底层只允许 [`rayon`]——不写第二套线程池、
//! 不碰全局池。每个 [`ParallelRuntime`] 独占一个 `rayon::ThreadPool`，`Drop` 时
//! join 全部 worker，进程退出不留游离线程。
//!
//! 上层（样式 / 布局 / 绘制）只调用本模块暴露的 API，不直接接触 `rayon`；
//! 这样“并行”是一个可替换的实现细节，而不是渗进各层的依赖。
//!
//! # 三条硬契约
//!
//! 1. **严格有序**：[`ParallelRuntime::par_map_ordered`] 基于
//!    `IndexedParallelIterator`，`collect::<Vec<_>>()` 的下标与串行 `map` 一一对应。
//! 2. **panic 不出线程**：worker 的闭包在任务边界被 `catch_unwind` 包住；一旦有
//!    panic，该帧回退到串行重算并写入 [`ParallelReport`]，panic 永远不跨到 UI 线程。
//! 3. **迟到结果不发布**：[`JobEpoch`] 记录请求纪元；新请求推进纪元后，旧请求的
//!    结果即使算完也会被 [`JobEpoch::publish`] 拒绝。
//!
//! # 最小用法
//!
//! ```no_run
//! use zephyra_core::parallel::{ParallelOptions, ParallelRuntime};
//!
//! let rt = ParallelRuntime::new(ParallelOptions::default()); // 默认串行
//! let squares = rt.par_map_ordered(8, |i| i * i);
//! assert_eq!(squares, (0..8).map(|i| i * i).collect::<Vec<_>>());
//! ```
//!
//! 注意：本模块只提供“怎么并行”，不决定“哪些节点值得并行”。
//! [`ParallelOptions::min_nodes`] 是给上层使用的阈值建议，调度器本身不替上层
//! 拆分业务数据。

mod cancel;
mod epoch;
mod options;
mod report;
mod runtime;

pub use cancel::CancelToken;
pub use epoch::JobEpoch;
pub use options::ParallelOptions;
pub use report::{ParallelReport, WorkerPanic};
pub use runtime::ParallelRuntime;

// 测试住在 tests/unit/parallel/，src 侧只保留 #[path] 声明。
#[cfg(test)]
#[path = "../../tests/unit/parallel/cancel_tests.rs"]
mod cancel_tests;
#[cfg(test)]
#[path = "../../tests/unit/parallel/drop_tests.rs"]
mod drop_tests;
#[cfg(test)]
#[path = "../../tests/unit/parallel/epoch_tests.rs"]
mod epoch_tests;
#[cfg(test)]
#[path = "../../tests/unit/parallel/ordering_tests.rs"]
mod ordering_tests;
#[cfg(test)]
#[path = "../../tests/unit/parallel/panic_tests.rs"]
mod panic_tests;
#[cfg(test)]
#[path = "../../tests/unit/parallel/workers_tests.rs"]
mod workers_tests;
