//! 任务纪元：迟到的旧结果不得发布。
//!
//! 帧可能异步完成，而新帧已经开始。若没有纪元校验，旧帧的结果会覆盖新帧的
//! 显示列表——症状是“偶发的上一帧残影”。[`JobEpoch`] 用单调递增的计数把
//! 请求与结果配对；发布前校验一次，过期就直接丢弃。

use std::sync::atomic::{AtomicU64, Ordering};

/// 单调递增的请求纪元（初值 0，第一次 [`JobEpoch::advance`] 得到 1）。
#[derive(Debug)]
pub struct JobEpoch(AtomicU64);

impl Default for JobEpoch {
    fn default() -> Self {
        Self::new()
    }
}

impl JobEpoch {
    /// 新建一个处于第 0 纪元的计数器。
    pub fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// 新请求到达：推进纪元并返回它拿到的编号。
    pub fn advance(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// 当前最新纪元。
    pub fn current(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    /// `observed` 是否已经过期。
    pub fn is_stale(&self, observed: u64) -> bool {
        observed != self.current()
    }

    /// 条件发布：仅当 `observed` 仍是最新纪元时，把 `value` 交给 `sink`。
    ///
    /// 返回 `true` 表示已发布；`false` 表示这是迟到结果，`value` 被丢弃且
    /// `sink` 不会被调用。
    pub fn publish<T, F>(&self, observed: u64, value: T, sink: F) -> bool
    where
        F: FnOnce(T),
    {
        if self.is_stale(observed) {
            return false;
        }
        sink(value);
        true
    }
}
