//! 协作式取消令牌。
//!
//! rayon 不能强杀线程；取消只能在任务边界**合作式**地完成。上层把同一个
//! [`CancelToken`] 引用传给
//! [`ParallelRuntime::par_map_ordered_cancel`](crate::parallel::ParallelRuntime::par_map_ordered_cancel)，
//! 调度器在每个任务开始前检查一次；用户闭包里也可以调用 [`CancelToken::poll`]
//! 自行提前退出。

use std::sync::atomic::{AtomicBool, Ordering};

/// 一个可被任意 worker 读取、由控制端置位的取消标志。
#[derive(Debug)]
pub struct CancelToken(AtomicBool);

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    /// 新建一个未取消的令牌。
    pub fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    /// 请求取消。幂等。
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// 当前是否已被取消。
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// 供闭包内部使用的协作检查点——语义等同 [`CancelToken::is_cancelled`]。
    pub fn poll(&self) -> bool {
        self.is_cancelled()
    }

    /// 复位，便于令牌复用（例如同一 runtime 上的连续帧）。
    pub fn reset(&self) {
        self.0.store(false, Ordering::SeqCst);
    }
}
