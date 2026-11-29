//! Local measurement harness (dev tool, not shipped): time cold vs. warm
//! `zypui_compile::parse_all` / `compile` over a real set of `.zypui` files.
//!
//! Usage: `cargo run --release --example parse_bench -- <dir-or-file>...`
//! Pass directories (recursively scanned for `*.zypui`) and/or explicit files.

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
                        .is_some_and(|e| e == "zypui")
            })
            .collect();
        entries.sort();
        for p in entries {
            collect(&p, out);
        }
    } else if path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e == "zypui")
    {
        out.push(path.to_path_buf());
    }
}

fn refs<'a>(files: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    files.iter().map(|(n, s)| (*n, s.as_str())).collect()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    assert!(!args.is_empty(), "pass at least one .zypui dir or file");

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

    let r = refs(&files);
    let t0 = Instant::now();
    let raw = zypui_compile::parse_all(&r).expect("parse_all");
    let cold_parse = t0.elapsed();
    let counts = (raw.components.len(), raw.pages.len());

    let t1 = Instant::now();
    let raw2 = zypui_compile::parse_all(&r).expect("parse_all warm");
    let warm_parse = t1.elapsed();
    assert_eq!(counts, (raw2.components.len(), raw2.pages.len()));

    let t2 = Instant::now();
    let bytes = zypui_compile::compile(&r).expect("compile");
    let cold_compile = t2.elapsed();

    let t3 = Instant::now();
    let bytes2 = zypui_compile::compile(&r).expect("compile warm");
    let warm_compile = t3.elapsed();
    assert_eq!(bytes, bytes2, "warm encode differs");

    // 内容寻址缓存：冷/热 parse 与整包二进制 must be byte-identical。
    let t4 = Instant::now();
    let cached = zypui_compile::parse_all_cached(&r).expect("cached parse");
    let cached_parse = t4.elapsed();
    assert_eq!(
        (cached.components.len(), cached.pages.len()),
        counts,
        "cached parse differs"
    );

    let t5 = Instant::now();
    let _ = zypui_compile::parse_all_cached(&r).expect("cached parse warm");
    let cached_parse_warm = t5.elapsed();

    let t6 = Instant::now();
    let cached_bytes = zypui_compile::compile_all_cached(&r);
    let cached_compile = t6.elapsed();
    assert_eq!(
        cached_bytes.as_slice(),
        bytes.as_slice(),
        "cached bytes differ"
    );

    let t7 = Instant::now();
    let _ = zypui_compile::compile_all_cached(&r);
    let cached_compile_warm = t7.elapsed();

    println!(
        "ui files={} components={} pages={} bytes={} cold_parse_ms={:.3} warm_parse_ms={:.3} cold_compile_ms={:.3} warm_compile_ms={:.3} cached_parse_ms={:.3} cached_parse_warm_ms={:.3} cached_compile_ms={:.3} cached_compile_warm_ms={:.3}",
        files.len(),
        counts.0,
        counts.1,
        bytes.len(),
        cold_parse.as_secs_f64() * 1000.0,
        warm_parse.as_secs_f64() * 1000.0,
        cold_compile.as_secs_f64() * 1000.0,
        warm_compile.as_secs_f64() * 1000.0,
        cached_parse.as_secs_f64() * 1000.0,
        cached_parse_warm.as_secs_f64() * 1000.0,
        cached_compile.as_secs_f64() * 1000.0,
        cached_compile_warm.as_secs_f64() * 1000.0
    );
}
