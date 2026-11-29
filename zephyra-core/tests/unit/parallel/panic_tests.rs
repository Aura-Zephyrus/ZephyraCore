//! worker panic 必须在任务边界被接住：该帧串行回退并留下报告。

use super::{ParallelOptions, ParallelReport, ParallelRuntime};

#[test]
fn worker_panic_falls_back_to_serial_and_reports() {
    let rt = ParallelRuntime::new(ParallelOptions {
        enabled: true,
        workers: Some(4),
        ..ParallelOptions::default()
    });
    let n = 200usize;
    let out = rt.par_map_ordered(n, |i| {
        if i == 137 {
            panic!("boom at 137");
        }
        i * 2
    });

    assert_eq!(out.len(), n);
    assert_eq!(out[137], 0, "panic 槽位填 T::default()");
    for i in (0..n).filter(|&i| i != 137) {
        assert_eq!(out[i], i * 2, "回退后的其余下标必须仍然有序正确");
    }

    let report: ParallelReport = rt.report();
    assert!(report.had_panic());
    assert!(report.used_serial_fallback());
    assert!(report.panics.iter().any(|p| p.index == 137));
    assert!(report
        .panics
        .iter()
        .any(|p| p.message.contains("boom at 137")));
}

#[test]
fn install_contains_panic_and_returns_default() {
    let rt = ParallelRuntime::new(ParallelOptions {
        enabled: true,
        workers: Some(2),
        ..ParallelOptions::default()
    });
    let value: usize = rt.install(|| panic!("install boom"));
    assert_eq!(value, 0);
    let report = rt.report();
    assert!(report.had_panic());
    assert!(report
        .panics
        .iter()
        .any(|p| p.index == usize::MAX && p.message.contains("install boom")));
}

#[test]
fn disabled_runtime_reports_panic_without_counting_fallback() {
    let rt = ParallelRuntime::new(ParallelOptions::default());
    let out = rt.par_map_ordered(8, |i| {
        if i == 3 {
            panic!("serial boom");
        }
        i
    });
    assert_eq!(out, vec![0, 1, 2, 0, 4, 5, 6, 7]);

    let report = rt.take_report();
    assert!(report.had_panic());
    assert!(!report.used_serial_fallback(), "本来就是串行，不算回退");
    assert_eq!(report.panics[0].index, 3);
    assert!(rt.report().panics.is_empty(), "take_report 必须清空");
}
