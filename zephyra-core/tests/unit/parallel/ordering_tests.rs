//! 硬约束：`par_map_ordered` 的结果必须与串行 `Vec` 逐下标相等。
//!
//! 有序性不是“碰巧对”：rayon 的 `IndexedParallelIterator::collect::<Vec<_>>()`
//! 按输入下标安放结果，而不是按完成先后。第二条测试故意让后面的任务更慢，
//! 用来抓住“按完成顺序收集”这类实现错误。

use std::time::Duration;

use super::{ParallelOptions, ParallelRuntime};

#[test]
fn par_map_ordered_matches_serial_vec() {
    let rt = ParallelRuntime::new(ParallelOptions {
        enabled: true,
        workers: Some(4),
        ..ParallelOptions::default()
    });
    let n = 2048usize;
    let got = rt.par_map_ordered(n, |i| i * 3 + 1);
    let expected: Vec<usize> = (0..n).map(|i| i * 3 + 1).collect();
    assert_eq!(got, expected);
}

#[test]
fn ordering_is_index_not_completion_order() {
    let rt = ParallelRuntime::new(ParallelOptions {
        enabled: true,
        workers: Some(4),
        ..ParallelOptions::default()
    });
    let n = 120usize;
    let got = rt.par_map_ordered(n, |i| {
        // 越靠前的任务睡得越久；若按完成顺序收集，结果必然逆序。
        std::thread::sleep(Duration::from_millis(((n - i) % 7) as u64));
        i
    });
    assert_eq!(got, (0..n).collect::<Vec<_>>());
}

#[test]
fn disabled_runtime_is_also_strictly_ordered() {
    let rt = ParallelRuntime::new(ParallelOptions::default());
    let n = 128usize;
    assert_eq!(
        rt.par_map_ordered(n, |i| i * 2),
        (0..n).map(|i| i * 2).collect::<Vec<_>>()
    );
}
