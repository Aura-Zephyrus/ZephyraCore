//! Local measurement harness (dev tool, not shipped): time cold vs. warm
//! `zstyle_compile::parse` over a real set of `.zstyle` files.
//!
//! Usage: `cargo run --release --example parse_bench -- <dir-or-file>...`
//! Pass directories (recursively scanned for `*.zstyle`) and/or explicit files.

use std::path::{Path, PathBuf};
use std::time::Instant;

fn collect(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(path)
            .expect("read_dir")
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    || p.extension()
                        .and_then(|s| s.to_str())
                        .is_some_and(|e| e == "zstyle")
            })
            .collect();
        entries.sort();
        for p in entries {
            collect(&p, out);
        }
    } else if path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e == "zstyle")
    {
        out.push(path.to_path_buf());
    }
}

fn run(files: &[(&'static str, String)]) -> (usize, usize) {
    let mut rules = 0usize;
    let mut errors = 0usize;
    for (name, src) in files {
        let result = zstyle_compile::parse(name, src);
        rules += result.sheet.rules().len();
        errors += result.errors.len();
    }
    (rules, errors)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    assert!(!args.is_empty(), "pass at least one .zstyle dir or file");

    let mut paths = Vec::new();
    for a in &args {
        collect(Path::new(a), &mut paths);
    }
    paths.sort();
    paths.dedup();

    let files: Vec<(&'static str, String)> = paths
        .iter()
        .map(|p| {
            let src =
                std::fs::read_to_string(p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
            let name: &'static str = Box::leak(p.display().to_string().into_boxed_str());
            (name, src)
        })
        .collect();

    let t0 = Instant::now();
    let (rules, errors) = run(&files);
    let cold = t0.elapsed();

    let t1 = Instant::now();
    let (rules2, errors2) = run(&files);
    let warm = t1.elapsed();

    assert_eq!((rules, errors), (rules2, errors2), "warm parse differs");

    // 内容寻址缓存 + 增量样式栈：冷建栈 / 全同更新 / 单文件改动更新。
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(name, src)| (*name, src.as_str()))
        .collect();
    let t2 = Instant::now();
    let mut stack = zstyle_compile::SheetStack::new(&refs);
    let cold_stack = t2.elapsed();

    let t3 = Instant::now();
    stack.update(&refs);
    let warm_stack = t3.elapsed();

    let mut changed_srcs: Vec<String> = files.iter().map(|(_, src)| (*src).clone()).collect();
    if let Some(first) = changed_srcs.first_mut() {
        first.push_str("/* dev edit */\n");
    }
    let changed_refs: Vec<(&str, &str)> = files
        .iter()
        .zip(&changed_srcs)
        .map(|((name, _), src)| (*name, src.as_str()))
        .collect();
    let t4 = Instant::now();
    stack.update(&changed_refs);
    let incremental = t4.elapsed();

    assert_eq!(stack.rules(), rules, "增量栈规则数必须与全量解析一致");

    println!(
        "style files={} rules={} errors={} cold_ms={:.3} warm_ms={:.3} cold_stack_ms={:.3} noop_update_ms={:.3} one_edit_ms={:.3}",
        files.len(),
        rules,
        errors,
        cold.as_secs_f64() * 1000.0,
        warm.as_secs_f64() * 1000.0,
        cold_stack.as_secs_f64() * 1000.0,
        warm_stack.as_secs_f64() * 1000.0,
        incremental.as_secs_f64() * 1000.0
    );
}
