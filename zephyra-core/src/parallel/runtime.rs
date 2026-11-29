//! 并行运行时：每个实例独占一个 rayon 线程池。
//!
//! 这里不写第二套线程池，也不使用 `rayon` 的全局池：框架的并行度必须能被
//! 宿主按 runtime 精确控制与关闭。上层只看到本文件的公开 API。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};

use rayon::prelude::*;

use super::cancel::CancelToken;
use super::epoch::JobEpoch;
use super::options::ParallelOptions;
use super::report::{ParallelReport, WorkerPanic};

/// 单个任务的结果：正常值 / 已取消 / worker panic。
enum TaskOutcome<T> {
    Value(T),
    Cancelled,
    Panicked(WorkerPanic),
}

/// 独占线程池的并行调度器。
///
/// - `new` 在 `enabled = false` 时不创建线程池，所有 API 走串行。
/// - `Drop` 会 join 全部 worker，返回时用户闭包不可能仍在运行。
/// - `&self` 是 `Sync`，可被多个上层模块共享。
pub struct ParallelRuntime {
    pool: Option<rayon::ThreadPool>,
    /// rayon 自带的 `ThreadPool::drop` 只发终止信号、并不等待线程退出；这里
    /// 通过自定义 spawn_handler 留住 os 线程句柄，由本类型的 Drop 真正 join。
    threads: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>,
    options: ParallelOptions,
    epoch: JobEpoch,
    report: Mutex<ParallelReport>,
}

impl ParallelRuntime {
    /// 按选项构造运行时。
    ///
    /// 线程池创建失败是环境级错误（无法创建 OS 线程），此处直接 panic——
    /// 与“worker 闭包 panic 不跨线程”的契约无关。
    pub fn new(options: ParallelOptions) -> Self {
        let threads: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>> =
            Arc::new(Mutex::new(Vec::new()));
        let pool = if options.enabled {
            let captured = Arc::clone(&threads);
            let builder = rayon::ThreadPoolBuilder::new()
                .num_threads(options.effective_workers())
                .thread_name(|i| format!("zephyra-par-{i}"))
                .spawn_handler(move |thread| {
                    let mut os = std::thread::Builder::new();
                    if let Some(name) = thread.name() {
                        os = os.name(name.to_owned());
                    }
                    if let Some(stack_size) = thread.stack_size() {
                        os = os.stack_size(stack_size);
                    }
                    let handle = os.spawn(move || thread.run())?;
                    captured
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(handle);
                    Ok(())
                });
            Some(
                builder
                    .build()
                    .expect("zephyra-core: failed to build rayon thread pool"),
            )
        } else {
            None
        };
        Self {
            pool,
            threads,
            options,
            epoch: JobEpoch::new(),
            report: Mutex::new(ParallelReport::default()),
        }
    }

    /// 是否真正启用了线程池。
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.options.enabled
    }

    /// 交给 rayon 的 worker 数（`enabled = false` 时返回“若启用会用的数量”）。
    #[must_use]
    pub fn workers(&self) -> usize {
        self.options.effective_workers()
    }

    /// 上层用于自行判断“节点够不够多、值不值得并行”的阈值。
    #[must_use]
    pub fn min_nodes(&self) -> usize {
        self.options.min_nodes
    }

    /// 构造时的选项快照。
    #[must_use]
    pub fn options(&self) -> &ParallelOptions {
        &self.options
    }

    /// 内部纪元，供需要自定义发布逻辑的上层直接使用。
    #[must_use]
    pub fn epoch(&self) -> &JobEpoch {
        &self.epoch
    }

    /// 新请求到达：推进纪元并返回该请求的编号。
    #[must_use]
    pub fn begin_request(&self) -> u64 {
        self.epoch.advance()
    }

    /// 该请求的结果是否已经迟到。
    #[must_use]
    pub fn is_stale(&self, epoch: u64) -> bool {
        self.epoch.is_stale(epoch)
    }

    /// 条件发布：只有 `epoch` 仍是最新请求时才调用 `sink`。
    pub fn publish<T, S>(&self, epoch: u64, value: T, sink: S) -> bool
    where
        S: FnOnce(T),
    {
        self.epoch.publish(epoch, value, sink)
    }

    /// 在当前诊断快照上追加 panic 记录；`fallback` 表示这是串行回退引发的。
    fn record(&self, panics: Vec<WorkerPanic>, fallback: bool) {
        if panics.is_empty() && !fallback {
            return;
        }
        // 毒化保护：诊断记录不该因为别的线程在持锁时 panic 而再次 panic。
        let mut guard = self.report.lock().unwrap_or_else(|e| e.into_inner());
        guard.panics.extend(panics);
        if fallback {
            guard.serial_fallbacks += 1;
        }
    }

    /// 读取诊断快照（不清除）。
    #[must_use]
    pub fn report(&self) -> ParallelReport {
        self.report
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 取走并清空诊断快照，适合在每帧开始时调用。
    #[must_use]
    pub fn take_report(&self) -> ParallelReport {
        std::mem::take(&mut *self.report.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// 往本 runtime 的线程池投递一次性任务；未启用时同步执行。
    ///
    /// 与 [`ParallelRuntime::install`] 的区别：这里是异步投递，不等待结果；
    /// `Drop` 仍会等待任务结束。
    pub fn spawn<F>(&self, job: F)
    where
        F: FnOnce() + Send + 'static,
    {
        match &self.pool {
            Some(pool) => pool.spawn(job),
            None => job(),
        }
    }

    /// 在线程池上执行一个闭包并取得返回值；未启用时在当前线程直接执行。
    ///
    /// 这是给上层“把一整段已知可并行的业务塞进池里”的逃生口；逐项映射请用
    /// [`ParallelRuntime::par_map_ordered`]。闭包 panic 同样被接住、写入报告，
    /// 并返回 `R::default()`——panic 绝不跨回调用方线程。
    pub fn install<R, F>(&self, op: F) -> R
    where
        F: FnOnce() -> R + Send,
        R: Send + Default,
    {
        let outcome = catch_unwind(AssertUnwindSafe(|| match &self.pool {
            Some(pool) => pool.install(op),
            None => op(),
        }));
        match outcome {
            Ok(value) => value,
            Err(payload) => {
                // install 没有“下标”概念，用 usize::MAX 标记为整段任务失败。
                self.record(
                    vec![WorkerPanic::from_panic(usize::MAX, payload.as_ref())],
                    false,
                );
                R::default()
            }
        }
    }

    /// 严格有序的并行映射：`out[i]` 永远等于串行 `f(i)`。
    ///
    /// worker 闭包在任务边界被 `catch_unwind` 包住。一旦有 panic，本帧丢弃
    /// 并行结果、串行重算整段，并把 panic 写进 [`ParallelReport`]；因此 panic
    /// 永远不会跨回调用方（UI）线程。被 panic / 取消空出的槽位填 `T::default()`。
    #[must_use]
    pub fn par_map_ordered<T, F>(&self, len: usize, f: F) -> Vec<T>
    where
        T: Send + Default,
        F: Fn(usize) -> T + Sync,
    {
        self.map_inner(len, None, &f).0
    }

    /// 可取消版本：若在任何任务开始前或执行中发现取消，返回 `None` 让调用方
    /// 整帧丢弃结果；否则返回与串行完全一致的 `Vec<T>`。
    #[must_use]
    pub fn par_map_ordered_cancel<T, F>(
        &self,
        len: usize,
        cancel: &CancelToken,
        f: F,
    ) -> Option<Vec<T>>
    where
        T: Send + Default,
        F: Fn(usize) -> T + Sync,
    {
        if cancel.is_cancelled() {
            return None;
        }
        let (values, cancelled) = self.map_inner(len, Some(cancel), &f);
        if cancelled {
            None
        } else {
            Some(values)
        }
    }

    /// 并行 / 串行的统一映射内核，返回 `(结果, 是否取消)`。
    fn map_inner<T, F>(&self, len: usize, cancel: Option<&CancelToken>, f: &F) -> (Vec<T>, bool)
    where
        T: Send + Default,
        F: Fn(usize) -> T + Sync,
    {
        let mut panics = Vec::new();

        let Some(pool) = self.pool.as_ref() else {
            // 未启用：本来就串行，接住 panic 并报告，但不算“回退”。
            let values = self.serial_map(len, f, &mut panics);
            self.record(panics, false);
            return (values, false);
        };

        let outcomes: Vec<TaskOutcome<T>> = pool.install(|| {
            (0..len)
                .into_par_iter()
                .map(|i| {
                    if cancel.is_some_and(|c| c.is_cancelled()) {
                        return TaskOutcome::Cancelled;
                    }
                    match catch_unwind(AssertUnwindSafe(|| f(i))) {
                        Ok(value) => TaskOutcome::Value(value),
                        Err(payload) => {
                            TaskOutcome::Panicked(WorkerPanic::from_panic(i, payload.as_ref()))
                        }
                    }
                })
                .collect()
        });

        let mut cancelled = false;
        let mut values = Vec::with_capacity(len);
        for outcome in outcomes {
            match outcome {
                TaskOutcome::Value(value) => values.push(value),
                TaskOutcome::Cancelled => {
                    cancelled = true;
                    values.push(T::default());
                }
                TaskOutcome::Panicked(panic) => panics.push(panic),
            }
        }

        if !panics.is_empty() {
            self.record(panics, true);
            // 取消帧无需重算；否则整段串行重跑，保证结果完整且有序。
            if !cancelled {
                values = self.serial_map(len, f, &mut Vec::new());
            }
        }
        (values, cancelled)
    }

    /// 串行重跑：逐项接住 panic，空位填默认值，并把 panic 追加到 `panics`。
    fn serial_map<T, F>(&self, len: usize, f: &F, panics: &mut Vec<WorkerPanic>) -> Vec<T>
    where
        T: Send + Default,
        F: Fn(usize) -> T + Sync,
    {
        let mut values = Vec::with_capacity(len);
        for i in 0..len {
            match catch_unwind(AssertUnwindSafe(|| f(i))) {
                Ok(value) => values.push(value),
                Err(payload) => {
                    panics.push(WorkerPanic::from_panic(i, payload.as_ref()));
                    values.push(T::default());
                }
            }
        }
        values
    }
}

impl Drop for ParallelRuntime {
    fn drop(&mut self) {
        // rayon 的 ThreadPool::drop 只 *通知* worker 终止，不等待它们退出。
        // 先丢池触发通知，再 join 自建 spawn_handler 留下的 OS 线程句柄——
        // 这才是真正的“等到全部 worker 结束”，进程退出不会留下游离线程。
        if let Some(pool) = self.pool.take() {
            drop(pool);
        }
        let handles: Vec<_> =
            std::mem::take(&mut *self.threads.lock().unwrap_or_else(|e| e.into_inner()));
        for handle in handles {
            // worker 线程自身的 panic 已是灾难性环境错误，析构里不再二次 panic。
            let _ = handle.join();
        }
    }
}
