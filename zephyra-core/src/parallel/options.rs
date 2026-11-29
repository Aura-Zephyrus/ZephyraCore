//! 并行运行时的构造选项。

/// [`ParallelRuntime`](crate::parallel::ParallelRuntime) 的构造参数。
///
/// 默认**关闭**并行：框架在没得到上层明确许可前一律走串行路径，避免默默
/// 改变帧行为的时序与可复现性。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParallelOptions {
    /// 是否创建线程池。`false`（默认）时所有 API 退化为串行执行。
    pub enabled: bool,
    /// worker 数。`None`（默认）= `max(1, available_parallelism() - 1)`：
    /// 给宿主主线程留一个核；`Some(0)` 会被夹到 `1`。
    pub workers: Option<usize>,
    /// 上层决定“是否值得并行”的节点数阈值建议（默认 64）。调度器不读取它，
    /// 由调用方在提交任务前自行判断。
    pub min_nodes: usize,
}

impl Default for ParallelOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            workers: None,
            min_nodes: 64,
        }
    }
}

impl ParallelOptions {
    /// 解析出真正交给 `rayon` 的 worker 数。
    ///
    /// - `Some(n)`：`n.max(1)`，因此 `Some(0)` 得到 1。
    /// - `None`：`available_parallelism()` 失败时保守取 1；成功时留一核给宿主，
    ///   再以 1 为下界，故单核机器也得到 1。
    pub fn effective_workers(&self) -> usize {
        match self.workers {
            Some(n) => n.max(1),
            None => std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .saturating_sub(1)
                .max(1),
        }
    }
}
