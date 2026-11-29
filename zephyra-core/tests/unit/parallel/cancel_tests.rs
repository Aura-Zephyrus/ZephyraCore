//! 协作式取消：令牌置位后任务不再启动，整帧结果被丢弃。

use std::sync::atomic::{AtomicUsize, Ordering};

use super::{CancelToken, ParallelOptions, ParallelRuntime};

#[test]
fn cancel_exits_early_and_discards_result() {
    let rt = ParallelRuntime::new(ParallelOptions {
        enabled: true,
        workers: Some(1),
        ..ParallelOptions::default()
    });
    let cancel = CancelToken::new();
    let calls = AtomicUsize::new(0);

    let result = rt.par_map_ordered_cancel(4096, &cancel, |i| {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            cancel.cancel();
        }
        i
    });
    assert!(result.is_none(), "取消帧必须整帧丢弃");

    let n = calls.load(Ordering::SeqCst);
    assert!(n < 4096, "取消后不应继续调用全部任务，实际 {n} 次");
    assert!(n <= 4, "单 worker 下应在首个任务后停下，实际 {n} 次");
}

#[test]
fn pre_cancelled_token_skips_every_task_and_can_be_reset() {
    let rt = ParallelRuntime::new(ParallelOptions {
        enabled: true,
        workers: Some(2),
        ..ParallelOptions::default()
    });
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(cancel.poll());

    let calls = AtomicUsize::new(0);
    let result = rt.par_map_ordered_cancel(32, &cancel, |i| {
        calls.fetch_add(1, Ordering::SeqCst);
        i
    });
    assert!(result.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0, "预取消不应调用任何闭包");

    cancel.reset();
    assert!(!cancel.is_cancelled());
    assert_eq!(
        rt.par_map_ordered_cancel(8, &cancel, |i| i),
        Some((0..8).collect::<Vec<_>>())
    );
}
