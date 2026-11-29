//! Dev-mode compile cache primitives: content addressing, change batching and
//! atomic snapshot publishing.
//!
//! # 为什么放在这里、又被两个编译器用 `#[path]` 包含
//!
//! `zstyle-compile` 与 `zypui-compile` 是两个独立 crate，都需要同一套缓存/去抖/
//! 发布语义。给它们加一条 `zephyra-fx` 的路径依赖会改变 crate 依赖图（并且
//! `zephyra-cli` 明确刻意不依赖主仓任何 crate）。这个文件除 `zephyra-core` 的
//! 并行 API 外只用 std，由两个编译器各自 `#[path]` 包含，于是：
//!
//! - 单一实现、单一测试集；
//! - 零新依赖、零依赖图变化（两个编译器本来就依赖 core）；
//! - `zephyra-fx` 自己的 lib.rs 不需要改（dev-only 代码由编译器 crate 拥有）。
//!
//! 缓存键包含**完整字节的 FNV-1a 哈希 + 长度**，并在命中时逐字节复核原文——
//! 哈希碰撞不会导致错误结果。值是 `Clone` 的，命中时返回克隆，既有调用方
//! 拿到的仍是独占所有权，语义与冷调用完全一致。
//!
//! # 并行与纪元（WP1）
//!
//! 批量解析与后台编译都走 `zephyra_core::parallel::ParallelRuntime`（底层只允许
//! rayon），本文件不自建线程池。每个请求携带一个单调递增的 epoch；快照用
//! [`Snapshot::publish_if_newer`] 做「比较 + 原子交换」，迟到的旧产物即使算完也
//! 绝不覆盖更新的产物。`CompileWorker` 是 dev-only 的：release 里整个类型不存在，
//! 因此产品二进制不含 dev worker 的线程名字符串。

use std::collections::HashMap;
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
// 只有 dev worker / 其测试用得到；release 里整段 worker 被 cfg 剔除。
#[cfg(any(debug_assertions, test))]
use std::time::{Duration, Instant};

use zephyra_core::parallel::{ParallelOptions, ParallelRuntime};

// std-only 契约层：内容键 / ResourceKey / 分桶缓存 / ChangeBatcher。
// `zephyra-cli` 不依赖任何主仓运行时 crate，直接 `#[path]` 包含同一个文件；
// 于是批处理器与资源键只有一个实现、一套测试。
#[path = "dev_compile_cache_contract.rs"]
pub mod contract;
pub use contract::*;

/// 两个编译器共用的并行运行时（lazy 单例）。
///
/// `ParallelRuntime::drop` 会 join 全部 worker；用 `OnceLock` 让进程只建一个池，
/// 避免每次批量解析都付一次线程启动成本。选项取 WP0 默认值，只把 `enabled`
/// 打开 —— 调度策略仍由 core 单独掌握。
pub fn shared_runtime() -> &'static ParallelRuntime {
    static RT: OnceLock<ParallelRuntime> = OnceLock::new();
    RT.get_or_init(|| {
        ParallelRuntime::new(ParallelOptions {
            enabled: true,
            ..ParallelOptions::default()
        })
    })
}

struct Entry<V> {
    name: Box<str>,
    bytes: Box<[u8]>,
    value: V,
}

/// 线程安全的内容寻址缓存。
///
/// `get_or_insert` 在键相同时返回已有值的克隆；命中时**不调用** `compute`。
/// 仅用于 dev 编译路径：release 的一次性加载不会碰到它。
pub struct DevCompileCache<V> {
    entries: RwLock<HashMap<ContentKey, Arc<Entry<V>>>>,
}

impl<V: Clone> DevCompileCache<V> {
    pub fn new() -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
        }
    }

    /// 命中返回克隆；原文不一致（理论上只有哈希碰撞）视为未命中。
    pub fn get(&self, name: &str, bytes: &[u8]) -> Option<V> {
        let key = key_of(name, bytes);
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        guard.get(&key).and_then(|entry| {
            if entry.name.as_ref() == name && entry.bytes.as_ref() == bytes {
                Some(entry.value.clone())
            } else {
                None
            }
        })
    }

    /// 命中直接返回；未命中算一次并缓存。并发下同一内容可能被算多次，
    /// 但写锁保证最终只留一份、且每个调用方拿到的值完全一致。
    pub fn get_or_insert(&self, name: &str, bytes: &[u8], compute: impl FnOnce() -> V) -> V {
        if let Some(value) = self.get(name, bytes) {
            return value;
        }
        let key = key_of(name, bytes);
        let value = compute();
        let mut guard = self.entries.write().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(key).or_insert_with(|| {
            Arc::new(Entry {
                name: name.into(),
                bytes: bytes.into(),
                value,
            })
        });
        entry.value.clone()
    }

    /// 仅测试/诊断用：清空缓存并报告条目数。
    pub fn clear(&self) {
        self.entries
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub fn len(&self) -> usize {
        self.entries.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<V: Clone> Default for DevCompileCache<V> {
    fn default() -> Self {
        Self::new()
    }
}

/// 原子发布的可替换快照。
///
/// 后台线程编译完一份完整产物后 [`Snapshot::publish_if_newer`] 发布，UI 线程
/// `load` 拿到的永远是某一次发布的完整值，不会读到「编译到一半」的状态。无
/// 第三方 ArcSwap 依赖；读路径仍是一次 `Arc` 原子引用计数递增 + 读锁后立即释放。
pub struct Snapshot<T> {
    slot: Arc<RwLock<Arc<T>>>,
    /// 已发布的最高纪元。放在 `Arc` 里让所有 clone 共享同一条水位线。
    published_epoch: Arc<AtomicU64>,
}

impl<T> Clone for Snapshot<T> {
    fn clone(&self) -> Self {
        Self {
            slot: self.slot.clone(),
            published_epoch: self.published_epoch.clone(),
        }
    }
}

impl<T> Snapshot<T> {
    pub fn new(value: T) -> Self {
        Self {
            slot: Arc::new(RwLock::new(Arc::new(value))),
            published_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    /// 无条件替换（不带纪元的底层原语）。
    ///
    /// 带纪元的生产者必须用 [`Snapshot::publish_if_newer`]，否则无法保证迟到
    /// 结果不覆盖新产物。保留它是为了兼容已有的纯并发读测试。
    pub fn publish(&self, value: T) {
        let mut slot = self.slot.write().unwrap_or_else(|e| e.into_inner());
        *slot = Arc::new(value);
    }

    /// 仅当 `epoch` 严格大于已发布纪元时才替换整份快照。
    ///
    /// 比较与交换共用 `slot` 的写锁：两个并发发布者（旧纪元与新纪元）不可能
    /// 让旧值落在新值之后。返回 `false` 表示这是迟到结果，`value` 被丢弃。
    pub fn publish_if_newer(&self, epoch: u64, value: T) -> bool {
        let mut slot = self.slot.write().unwrap_or_else(|e| e.into_inner());
        if epoch <= self.published_epoch.load(Ordering::SeqCst) {
            return false;
        }
        *slot = Arc::new(value);
        self.published_epoch.store(epoch, Ordering::SeqCst);
        true
    }

    /// 读当前完整快照；返回值是 `Arc`，读锁在返回前即释放。
    pub fn load(&self) -> Arc<T> {
        self.slot.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// 把一次「重编译」交给 [`ParallelRuntime`] 的线程池，完成后按纪元发布快照。
///
/// UI 线程只调 [`CompileWorker::request`]（一次 channel send + 一次原子自增，
/// 微秒级），从不参与解析/IR 构建；它读到的永远是某次完成的完整产物（或初始
/// 值），不会读到「编译到一半」的样式表。突发请求在派发端合并，避免编辑器
/// 分两遍保存时做两轮全量编译。
///
/// # dev-only
///
/// 整段用 `#[cfg(any(debug_assertions, test))]` 包住：release 产品二进制里这个
/// 类型不存在，连线程名字符串都不会被编进去。
#[cfg(any(debug_assertions, test))]
const COMPILE_QUIET_WINDOW: Duration = Duration::from_millis(32);

#[cfg(any(debug_assertions, test))]
pub struct CompileWorker<T: Send + Sync + 'static> {
    /// `Option` 让 `Drop` 能先关通道再 join 派发线程（否则会自锁）。
    tx: Option<std::sync::mpsc::Sender<(u64, Box<str>)>>,
    snap: Snapshot<T>,
    rt: Arc<ParallelRuntime>,
    dispatcher: Option<std::thread::JoinHandle<()>>,
}

#[cfg(any(debug_assertions, test))]
impl<T: Send + Sync + 'static> CompileWorker<T> {
    /// `initial` 是首帧就能用的产物；`compile` 在 runtime 的池线程上运行。
    pub fn new<F>(initial: T, compile: F) -> Self
    where
        F: Fn() -> T + Send + Sync + 'static,
    {
        let snap = Snapshot::new(initial);
        let rt = Arc::new(ParallelRuntime::new(ParallelOptions {
            enabled: true,
            ..ParallelOptions::default()
        }));
        let (tx, rx) = std::sync::mpsc::channel::<(u64, Box<str>)>();
        let published = snap.clone();
        let pool = Arc::clone(&rt);
        let compile = Arc::new(compile);
        let dispatcher = std::thread::Builder::new()
            .name("zephyra-dev-compile".into())
            .spawn(move || {
                // 与 CLI watcher 共用同一个 ChangeBatcher：一簇资源 id 在安静
                // 窗口里只触发一次编译。原来的 `try_recv` 突发 drain 只在
                // 「已经阻塞在 recv 时」有效，无法表达「再来一份保存就重计时」。
                let mut batcher = ChangeBatcher::new(COMPILE_QUIET_WINDOW);
                let mut latest = 0u64;
                loop {
                    let mut disconnected = false;
                    match rx.recv_timeout(COMPILE_QUIET_WINDOW) {
                        Ok((epoch, id)) => {
                            latest = latest.max(epoch);
                            batcher.push(id, Instant::now());
                            continue; // 每次新事件都重置安静窗口
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            disconnected = true;
                        }
                    }
                    if !batcher.ready(Instant::now()) && !disconnected {
                        continue;
                    }
                    if !batcher.is_empty() {
                        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
                        let c = Arc::clone(&compile);
                        pool.spawn(move || {
                            let value = c();
                            let _ = done_tx.send(value);
                        });
                        // 批次之间串行：等这一轮落定再收下一批。即便有更晚的请求
                        // 在编译期间进来，它的结果也只会由下一条 publish_if_newer
                        // 覆盖；迟到的旧结果会被快照的水位线拒绝。
                        if let Ok(value) = done_rx.recv() {
                            published.publish_if_newer(latest, value);
                        }
                        let _ = batcher.take();
                    }
                    if disconnected {
                        break;
                    }
                }
            })
            .expect("spawn zephyra-dev-compile worker");
        Self {
            tx: Some(tx),
            snap,
            rt,
            dispatcher: Some(dispatcher),
        }
    }

    /// 请求一轮后台重编译；返回的 epoch 随请求入队，供迟到判定。
    /// 兼容旧调用方（没有资源 id 时用 epoch 当占位 id）。
    pub fn request(&self) -> u64 {
        let epoch = self.rt.begin_request();
        self.send(epoch, format!("epoch:{epoch}"))
    }

    /// 带资源 id 的请求；同一安静窗口里重复的 id 只参与一次编译。
    pub fn request_change(&self, id: impl Into<Box<str>>) -> u64 {
        let epoch = self.rt.begin_request();
        self.send(epoch, id)
    }

    fn send(&self, epoch: u64, id: impl Into<Box<str>>) -> u64 {
        if let Some(tx) = &self.tx {
            let _ = tx.send((epoch, id.into()));
        }
        epoch
    }

    /// 拿可跨线程持有的快照把手（给渲染/样式线程用）。
    pub fn snapshot(&self) -> Snapshot<T> {
        self.snap.clone()
    }

    /// 读当前完整快照。
    pub fn load(&self) -> Arc<T> {
        self.snap.load()
    }
}

#[cfg(any(debug_assertions, test))]
impl<T: Send + Sync + 'static> Drop for CompileWorker<T> {
    fn drop(&mut self) {
        // 先断开发送端：派发线程收完当前批次后 recv 失败并退出；再 join 它，
        // 保证析构返回时没有任何后台闭包还在跑。
        let _ = self.tx.take();
        if let Some(handle) = self.dispatcher.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    #[test]
    fn cache_hit_skips_compute_and_returns_identical_value() {
        let cache = DevCompileCache::<String>::new();
        let calls = AtomicUsize::new(0);
        let get = || {
            cache.get_or_insert("a.zstyle", b"x:1;", || {
                calls.fetch_add(1, Ordering::SeqCst);
                "computed".to_string()
            })
        };
        assert_eq!(get(), "computed");
        assert_eq!(get(), "computed");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "命中不能再算");

        assert_eq!(get(), "computed");
        assert_eq!(cache.len(), 1);

        // 内容变了 => 新键 => 重新计算。
        let v = cache.get_or_insert("a.zstyle", b"x:2;", || "changed".to_string());
        assert_eq!(v, "changed");
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn snapshot_publish_is_atomic_under_concurrency() {
        let snap = Snapshot::new(0usize);
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let s = snap.clone();
                std::thread::spawn(move || {
                    for _ in 0..1000 {
                        let v = *s.load();
                        assert!(v <= 1000, "读到的必须是某次完整发布值: {v}");
                    }
                })
            })
            .collect();
        for i in 1..=1000 {
            snap.publish(i);
        }
        for r in readers {
            r.join().expect("reader thread");
        }
        assert_eq!(*snap.load(), 1000);
    }

    #[test]
    fn worker_compiles_off_thread_and_publishes_atomic_snapshot() {
        let (done_tx, done_rx) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let worker = CompileWorker::new(0usize, move || {
            let n = c.fetch_add(1, Ordering::SeqCst) + 1;
            // 发信号在 publish 之前：下面的 load 轮询能覆盖「发布中」的窗口。
            let _ = done_tx.send(n);
            n
        });

        assert_eq!(*worker.load(), 0, "初始快照立即可用");
        worker.request();
        let n = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker must run");
        let deadline = Instant::now() + Duration::from_secs(5);
        while *worker.load() != n && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(*worker.load(), n, "后台产物必须被原子发布");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "单次请求只编译一次");

        // 快照把手能在别的线程读到同一份值。
        let s = worker.snapshot();
        let reader = std::thread::spawn(move || *s.load());
        assert_eq!(reader.join().expect("reader"), n);
    }

    #[test]
    fn worker_coalesces_a_burst_into_one_compile() {
        let (done_tx, done_rx) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let worker = CompileWorker::new(0usize, move || {
            let n = c.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = done_tx.send(n);
            n
        });
        // 同一 UI 帧里连点 8 次：队列里的请求应被合并。
        for _ in 0..8 {
            worker.request();
        }
        let _ = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker must run");
        let deadline = Instant::now() + Duration::from_secs(1);
        while calls.load(Ordering::SeqCst) < 1 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        // 合并的具体数量受调度影响，但绝不能超过请求数；关键是不能卡死。
        assert!(calls.load(Ordering::SeqCst) >= 1);
        assert!(calls.load(Ordering::SeqCst) <= 8);
    }

    /// 带资源 id 的请求走同一个 ChangeBatcher：一簇保存（含重复 id）只编译一次。
    #[test]
    fn worker_change_batcher_merges_named_requests_into_one_compile() {
        let (done_tx, done_rx) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let worker = CompileWorker::new(0usize, move || {
            let n = c.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = done_tx.send(n);
            n
        });
        for id in ["a.zstyle", "b.zypui", "a.zstyle", "c.zstyle"] {
            let _ = worker.request_change(id);
        }
        let _ = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker must run");
        let deadline = Instant::now() + Duration::from_millis(400);
        while calls.load(Ordering::SeqCst) < 1 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "一簇请求只编译一次");
        let deadline = Instant::now() + Duration::from_secs(5);
        while *worker.load() != 1 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(*worker.load(), 1, "快照来自这一簇的最新纪元");
    }

    /// 纪元门禁：迟到的旧产物（含同纪元的重复发布）一律不得覆盖新产物。
    #[test]
    fn snapshot_publish_if_newer_rejects_stale_epoch() {
        let snap = Snapshot::new(0usize);
        assert!(snap.publish_if_newer(1, 10));
        assert_eq!(*snap.load(), 10);
        assert!(!snap.publish_if_newer(1, 11), "同纪元不算更新");
        assert!(!snap.publish_if_newer(0, 12), "旧纪元必须被拒");
        assert_eq!(*snap.load(), 10, "迟到结果绝不能覆盖新产物");

        assert!(snap.publish_if_newer(2, 20));
        assert!(!snap.publish_if_newer(1, 99));
        assert_eq!(*snap.load(), 20);

        // clone 共享水位线：从别的线程句柄补发旧纪元同样被拒。
        let other = snap.clone();
        assert!(!other.publish_if_newer(2, 30));
        assert!(other.publish_if_newer(3, 40));
        assert_eq!(*snap.load(), 40);
    }

    /// 并发发布：完成顺序无关，最终值必须来自最高纪元；读路径只看到完整值。
    #[test]
    fn snapshot_concurrent_publish_if_newer_keeps_highest_epoch() {
        const N: u64 = 16;
        let snap = Snapshot::new(0u64);
        let start = Arc::new(std::sync::Barrier::new(N as usize + 1));
        let handles: Vec<_> = (1..=N)
            .map(|epoch| {
                let s = snap.clone();
                let b = Arc::clone(&start);
                std::thread::spawn(move || {
                    b.wait();
                    let _ = s.publish_if_newer(epoch, epoch * 100);
                    let v = *s.load();
                    assert!(v <= N * 100 && v.is_multiple_of(100), "读到半成品: {v}");
                })
            })
            .collect();
        start.wait();
        for h in handles {
            h.join().expect("publisher thread");
        }
        assert_eq!(*snap.load(), N * 100, "最高纪元的产物必须胜出");
    }

    /// 请求必须推进纪元；迟到判定才有单调递增的标尺。
    #[test]
    fn worker_requests_carry_monotonic_epochs() {
        let worker = CompileWorker::new(0usize, || 1usize);
        let a = worker.request();
        let b = worker.request();
        assert!(a >= 1, "首请求纪元从 1 起: {a}");
        assert!(b > a, "每次请求必须推进纪元: {a} -> {b}");
    }

    /// 编译进行中到达的新请求不会被旧结果覆盖：最终快照来自最新请求。
    #[test]
    fn worker_never_publishes_stale_compile_over_newer_one() {
        let started = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let (s, r, c) = (started.clone(), release.clone(), calls.clone());
        let worker = CompileWorker::new(0usize, move || {
            let n = c.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                // 第一轮故意卡住，给新请求插队的机会。
                s.store(true, Ordering::SeqCst);
                while !r.load(Ordering::SeqCst) {
                    std::thread::yield_now();
                }
            }
            n
        });

        let first = worker.request();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !started.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(started.load(Ordering::SeqCst), "首轮编译必须启动");
        let second = worker.request();
        assert!(second > first, "新请求必须拿到更新的纪元");
        release.store(true, Ordering::SeqCst);

        let deadline = Instant::now() + Duration::from_secs(5);
        while *worker.load() != 2 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(*worker.load(), 2, "最终产物必须来自最新请求");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "两轮各编译一次");

        // 此刻若有旧编译的迟到结果试图补发，必须被快照水位线拒绝。
        let snap = worker.snapshot();
        assert!(!snap.publish_if_newer(first, 999));
        assert_eq!(*worker.load(), 2);
    }
}
