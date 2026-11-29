//! 纪元校验：新请求推进纪元后，旧请求的迟到结果必须被拒绝发布。

use std::sync::atomic::{AtomicUsize, Ordering};

use super::{JobEpoch, ParallelOptions, ParallelRuntime};

#[test]
fn job_epoch_rejects_stale_result() {
    let epoch = JobEpoch::new();
    let first = epoch.advance();
    let second = epoch.advance();
    assert_eq!(first, 1);
    assert_eq!(second, 2);
    assert!(!epoch.is_stale(second));
    assert!(epoch.is_stale(first));

    let published = AtomicUsize::new(0);
    let ok = epoch.publish(first, 10usize, |v| {
        published.store(v, Ordering::SeqCst);
    });
    assert!(!ok, "旧纪元不得发布");
    assert_eq!(published.load(Ordering::SeqCst), 0);

    let ok = epoch.publish(second, 20usize, |v| {
        published.store(v, Ordering::SeqCst);
    });
    assert!(ok, "当前纪元必须能发布");
    assert_eq!(published.load(Ordering::SeqCst), 20);
}

#[test]
fn runtime_begin_request_rejects_previous_frame() {
    let rt = ParallelRuntime::new(ParallelOptions {
        enabled: true,
        workers: Some(2),
        ..ParallelOptions::default()
    });
    let frame_a = rt.begin_request();
    let frame_b = rt.begin_request();
    assert!(rt.is_stale(frame_a));
    assert!(!rt.is_stale(frame_b));

    let published = AtomicUsize::new(0);
    assert!(!rt.publish(frame_a, 1, |v| {
        published.store(v, Ordering::SeqCst);
    }));
    assert!(rt.publish(frame_b, 2, |v| {
        published.store(v, Ordering::SeqCst);
    }));
    assert_eq!(published.load(Ordering::SeqCst), 2);
}
