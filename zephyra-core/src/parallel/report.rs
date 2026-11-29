//! worker panic 的报告结构。
//!
//! panic 被 `catch_unwind` 挡在任务边界后不能悄悄吞掉：上层需要知道“这一帧
//! 走了串行回退”，诊断需要知道是哪个下标、什么消息。[`ParallelReport`] 就是
//! 这块可累积、可读取的诊断快照。

/// 一次 worker panic 的记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerPanic {
    /// 触发 panic 的输入下标（对应 `par_map_ordered(len, ..)` 的 `0..len`）；
    /// `install` 这类无下标的整段任务记为 `usize::MAX`。
    pub index: usize,
    /// 从 panic payload 提取的文本；非字符串 payload 记为占位文本。
    pub message: String,
}

impl WorkerPanic {
    pub(crate) fn from_panic(index: usize, payload: &(dyn std::any::Any + Send)) -> Self {
        let message = if let Some(s) = payload.downcast_ref::<&str>() {
            (*s).to_owned()
        } else if let Some(s) = payload.downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_owned()
        };
        Self { index, message }
    }
}

/// [`ParallelRuntime`](crate::parallel::ParallelRuntime) 累积的诊断快照。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParallelReport {
    /// 所有被接住的 worker panic。
    pub panics: Vec<WorkerPanic>,
    /// 因 panic 而触发串行回退的次数。
    pub serial_fallbacks: usize,
}

impl ParallelReport {
    /// 是否出现过 worker panic。
    pub fn had_panic(&self) -> bool {
        !self.panics.is_empty()
    }

    /// 是否触发过串行回退。
    pub fn used_serial_fallback(&self) -> bool {
        self.serial_fallbacks > 0
    }

    /// 清空快照（由上层在帧开始时调用）。
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}
