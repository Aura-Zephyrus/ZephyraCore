//! worker 数解析：`Some(0)` 必须夹到 1，`None` 不能低于 1。

use super::{ParallelOptions, ParallelRuntime};

#[test]
fn workers_zero_is_clamped_to_one() {
    let opts = ParallelOptions {
        enabled: true,
        workers: Some(0),
        min_nodes: 64,
    };
    assert_eq!(opts.effective_workers(), 1);

    let rt = ParallelRuntime::new(opts);
    assert!(rt.enabled());
    assert_eq!(rt.workers(), 1);
    assert_eq!(
        rt.par_map_ordered(64, |i| i + 1),
        (1..=64).collect::<Vec<_>>()
    );
}

#[test]
fn explicit_worker_count_is_preserved() {
    let opts = ParallelOptions {
        enabled: true,
        workers: Some(3),
        ..ParallelOptions::default()
    };
    assert_eq!(opts.effective_workers(), 3);
    assert_eq!(ParallelRuntime::new(opts).workers(), 3);
}

#[test]
fn default_options_are_serial_with_sane_defaults() {
    let opts = ParallelOptions::default();
    assert!(!opts.enabled);
    assert_eq!(opts.workers, None);
    assert_eq!(opts.min_nodes, 64);
    assert!(opts.effective_workers() >= 1);

    let rt = ParallelRuntime::new(opts);
    assert!(!rt.enabled());
    assert_eq!(rt.workers(), opts.effective_workers());
    assert_eq!(rt.min_nodes(), opts.min_nodes);
    assert_eq!(rt.options(), &opts);
}
