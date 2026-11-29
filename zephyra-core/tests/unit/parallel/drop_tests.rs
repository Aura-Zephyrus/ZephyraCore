//! `Drop` 必须 join 所有 worker：返回时不允许还有用户闭包在跑，也不允许有
//! worker 线程存活。
//!
//! rayon 自带的 `ThreadPool::drop` 只发出终止信号、不等待线程退出，所以
//! `ParallelRuntime` 用自定义 spawn_handler 留住 OS 线程句柄并在自己的
//! `Drop` 里 join。本模块两条测试分别钉住“任务跑完”与“线程真的退出”。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::{ParallelOptions, ParallelRuntime};

#[test]
fn drop_joins_spawned_workers() {
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    {
        let rt = ParallelRuntime::new(ParallelOptions {
            enabled: true,
            workers: Some(2),
            ..ParallelOptions::default()
        });
        rt.spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            flag.store(true, Ordering::SeqCst);
        });
        // rt 在此析构；此刻之后不允许还有任务在飞。
    }
    assert!(done.load(Ordering::SeqCst), "Drop 必须 join 所有 worker");
}

#[test]
fn drop_blocks_until_in_flight_job_is_released() {
    let started = Arc::new(AtomicBool::new(false));
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let (dropped_tx, dropped_rx) = std::sync::mpsc::channel::<()>();

    let rt = ParallelRuntime::new(ParallelOptions {
        enabled: true,
        workers: Some(2),
        ..ParallelOptions::default()
    });
    let flag = Arc::clone(&started);
    rt.spawn(move || {
        flag.store(true, Ordering::SeqCst);
        // 卡住 worker，直到主线程放行；此时 drop 必须阻塞等待。
        let _ = release_rx.recv();
    });

    while !started.load(Ordering::SeqCst) {
        std::thread::yield_now();
    }

    std::thread::spawn(move || {
        drop(rt);
        let _ = dropped_tx.send(());
    });

    assert!(
        dropped_rx.recv_timeout(Duration::from_millis(80)).is_err(),
        "任务未结束前 Drop 不应返回"
    );
    release_tx.send(()).expect("放行通道必须可用");
    dropped_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("任务结束后 Drop 必须完成 join 并返回");
}

#[test]
fn repeated_create_drop_finishes_all_work() {
    let opts = ParallelOptions {
        enabled: true,
        workers: Some(3),
        ..ParallelOptions::default()
    };
    let total = Arc::new(AtomicUsize::new(0));
    for round in 0..12usize {
        let seen = Arc::clone(&total);
        let rt = ParallelRuntime::new(opts);
        let out = rt.par_map_ordered(128, |i| {
            seen.fetch_add(1, Ordering::SeqCst);
            i
        });
        assert_eq!(
            out,
            (0..128).collect::<Vec<_>>(),
            "第 {round} 轮结果必须完整"
        );
    }
    assert_eq!(total.load(Ordering::SeqCst), 12 * 128);
}
