//! dev 模式的内容寻址缓存：`.zypui` 文本 → XML 树 → ZYP2 二进制 blob。
//!
//! 与 `zstyle-compile::dev_cache` 同构：缓存键含完整字节的 FNV-1a + 长度，
//! 命中时逐字节复核；命中返回的是同一份解析结果，冷/热的 IR 与二进制
//! **逐字节一致**。跨文件命名空间构建（`build::build`）仍按输入顺序跑，
//! 因为那一步才是「组件跨文件共享」的语义所在。
//!
//! # 桶划分（WP-E）
//!
//! 旧实现把**所有**文件的字节拼成一个缓冲区，用单个粗粒度整包键缓存产物 ——
//! 改一个 fragment 就把所有东西都判为脏。现在分三层桶：
//!
//! 1. **文件桶**（`ResourceKey::zypui`）：每份 `.zypui` 的 XML 解析结果；
//! 2. **blob 桶**（同名键、`ResourceKind::Zypui`）：每份文件单独走
//!    [`crate::compile_zyp2`] 的产物（ZYP2，含 TOC），改哪个文件只重编那一个；
//! 3. **TOC 产物桶**（`id = "zypui-toc"`，`gen` 由所有文件 gen + TOC 签名派生）：
//!    最终整包工件。它不是粗粒度整包键：键里没有源文件字节，只有各桶的
//!    gen，而且旧 gen 的桶仍保留，不会全局清空。
//!
//! ZYP1 的 [`crate::compile`] 仍是公开的兼容/oracle 入口；dev 产物走 ZYP2，
//! 运行期入口是 `zypui::UiRuntime::from_blob`。

use std::sync::{Arc, OnceLock};

use crate::dev_compile_cache::{ResourceBuckets, ResourceKey};
use crate::xml::{parse_xml, Diag, XEl};
use zypui::RawUi;

type CachedFile = Arc<(Vec<XEl>, Vec<Diag>)>;

const TOC_BUCKET_ID: &str = "zypui-toc";

fn file_cache() -> &'static ResourceBuckets<(Vec<XEl>, Vec<Diag>)> {
    static CACHE: OnceLock<ResourceBuckets<(Vec<XEl>, Vec<Diag>)>> = OnceLock::new();
    CACHE.get_or_init(ResourceBuckets::new)
}

fn blob_cache() -> &'static ResourceBuckets<Vec<u8>> {
    static CACHE: OnceLock<ResourceBuckets<Vec<u8>>> = OnceLock::new();
    CACHE.get_or_init(ResourceBuckets::new)
}

fn artifact_cache() -> &'static ResourceBuckets<Vec<u8>> {
    static CACHE: OnceLock<ResourceBuckets<Vec<u8>>> = OnceLock::new();
    CACHE.get_or_init(ResourceBuckets::new)
}

/// 一份源文件的资源键；改名或改一个字节只会换这一个桶的 gen。
pub fn resource_key(name: &str, src: &str) -> ResourceKey {
    ResourceKey::zypui(name, src.as_bytes())
}

/// 单文件的 XML 解析（含诊断），按 `(name, bytes)` 内容寻址。
pub fn parse_file_cached(name: &'static str, src: &str) -> CachedFile {
    let bytes = src.as_bytes();
    file_cache().get_or_insert(resource_key(name, src), bytes, || parse_xml(src, name))
}

/// 解析 + 构建多份文件，逐文件命中缓存。
///
/// 等价 [`crate::parse_all`]，但 XML 词法/语法阶段对未变化的文件是零成本的。
pub fn parse_all_cached(files: &[(&'static str, &str)]) -> Result<RawUi, Vec<Diag>> {
    let mut parsed: Vec<(&'static str, Vec<XEl>)> = Vec::with_capacity(files.len());
    for (name, src) in files {
        let cached = parse_file_cached(name, src);
        if crate::has_errors(&cached.1) {
            return Err(cached.1.clone());
        }
        // `build` 吃的是 `Vec<XEl>`；克隆一份 IR 仍比重新跑词法分析便宜得多。
        parsed.push((*name, cached.0.clone()));
    }
    crate::build::build(&parsed)
}

/// 并行解析所有文件的 XML，再按输入顺序构建。
///
/// 阈值以下走顺序路径。并行只走 core 的
/// [`zephyra_core::parallel::ParallelRuntime::par_map_ordered`]（底层仅 rayon）：
/// 本 crate 不直接依赖 rayon。严格有序收集保证结果逐文件对应输入顺序；跨文件
/// 的命名空间构建仍按该顺序跑（那是语义的一部分）。
pub fn parse_all_parallel_cached(files: &[(&'static str, &str)]) -> Result<RawUi, Vec<Diag>> {
    const PARALLEL_THRESHOLD: usize = 8;
    let n = files.len();
    if n < PARALLEL_THRESHOLD {
        return parse_all_cached(files);
    }

    let parsed: Vec<CachedFile> =
        crate::dev_compile_cache::shared_runtime().par_map_ordered(n, |i| {
            let (name, src) = files[i];
            parse_file_cached(name, src)
        });

    let mut built: Vec<(&'static str, Vec<XEl>)> = Vec::with_capacity(n);
    for ((name, _), cached) in files.iter().zip(parsed) {
        if crate::has_errors(&cached.1) {
            return Err(cached.1.clone());
        }
        built.push((*name, cached.0.clone()));
    }
    crate::build::build(&built)
}

/// 把一份 ZYP2 blob 的 TOC 拍成字节，参与产物桶 gen。
///
/// 组件表里的模板体变化不改变 TOC，但会改变产物，所以源文件 gen 也一并链入。
fn feed_toc(toc: &[zypui::decode::PageTocEntry], extra: &mut Vec<u8>) {
    for entry in toc {
        extra.extend_from_slice(entry.name.as_bytes());
        extra.push(0xff);
        extra.extend_from_slice(&(entry.offset as u32).to_le_bytes());
        extra.extend_from_slice(&(entry.length as u32).to_le_bytes());
        for dep in &entry.deps {
            extra.extend_from_slice(dep.as_bytes());
            extra.push(0xfe);
        }
    }
}

/// 产物桶键：由每份文件的 gen + 每份 blob 的 TOC 签名派生，不是整包键。
fn toc_key(files: &[(&'static str, &str)]) -> ResourceKey {
    let mut gens = Vec::with_capacity(files.len());
    let mut extra = Vec::new();
    for (name, src) in files {
        let key = resource_key(name, src);
        gens.push(key.gen());
        if let Some(blob) = blob_cache().get(&key, src.as_bytes()) {
            if let Ok(toc) = zypui::decode::page_toc(&blob) {
                feed_toc(&toc, &mut extra);
            }
        }
    }
    ResourceKey::new(
        crate::dev_compile_cache::ResourceKind::Zypui,
        TOC_BUCKET_ID,
        ResourceKey::chain_gen(gens, &extra),
    )
}

fn blob_or_errors(result: Result<Vec<u8>, Vec<Diag>>) -> Vec<u8> {
    match result {
        Ok(bytes) => bytes,
        // 诊断也是 (name, bytes) 的纯函数，同样可缓存；哨兵前缀保证不会
        // 被误当成正常产物。源码修正后键会变，自然重新编译。
        Err(diags) => encode_errors(&diags),
    }
}

/// 编译成 ZYP2（单 blob + TOC + 每页独立块），逐文件分桶。
///
/// 命中返回与 [`crate::compile_zyp2`] 逐字节相同的产物且是同一个 `Arc`；
/// 只改一份文件时，其它文件的 blob 桶与解析桶保持指针同一。
pub fn compile_all_cached(files: &[(&'static str, &str)]) -> Arc<Vec<u8>> {
    // 先填/命中每份文件的 blob 桶（ZYP2 单文件产物）。
    for (name, src) in files {
        let bytes = src.as_bytes();
        blob_cache().get_or_insert(resource_key(name, src), bytes, || {
            blob_or_errors(crate::compile_zyp2(&[(*name, *src)]))
        });
    }
    artifact_cache().get_or_insert(toc_key(files), &[], || {
        blob_or_errors(crate::compile_zyp2(files))
    })
}

/// 把诊断编码成一个不可能与正常产物混淆的哨兵前缀。
/// 仅用于「缓存里不放半成品」；正常产物由编译器原样返回。
fn encode_errors(diags: &[Diag]) -> Vec<u8> {
    let mut out = b"ZYPUI-COMPILE-ERROR\0".to_vec();
    for d in diags {
        out.extend_from_slice(d.render().as_bytes());
        out.push(b'\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "<component name=\"A\"><box/></component>\n";
    const B: &str = "<component name=\"B\"><text key=\"t\"/></component>\n";

    #[test]
    fn file_cache_key_changes_with_name_and_content() {
        let first = parse_file_cached("a.zypui", A);
        let again = parse_file_cached("a.zypui", A);
        assert!(Arc::ptr_eq(&first, &again), "同内容必须命中");
        let renamed = parse_file_cached("b.zypui", A);
        assert!(!Arc::ptr_eq(&first, &renamed), "文件名必须进键");
        let edited = parse_file_cached(
            "a.zypui",
            "<component name=\"A\"><box key=\"x\"/></component>\n",
        );
        assert!(!Arc::ptr_eq(&first, &edited), "内容变化必须换键");
    }

    #[test]
    fn cached_parse_and_zyp2_compile_are_byte_identical_to_cold() {
        let files: [(&'static str, &str); 2] = [("a.zypui", A), ("b.zypui", B)];
        // debug 下 `crate::parse_all` 就是 `parse_all_cached`，拿它当「冷」会让
        // parity 自己跟自己比。这里直接走未缓存的 xml parse + build 与
        // encode，缓存热路径必须逐字节追平它。
        let cold = crate::parse_all_uncached(&files).expect("cold parse");
        let warm = parse_all_cached(&files).expect("warm parse");
        assert_eq!(
            format!("{:?}", cold.components),
            format!("{:?}", warm.components)
        );

        let cold_bytes = crate::encode::encode_zyp2(
            &crate::parse_all_uncached(&files).expect("cold parse for compile"),
        );
        let warm_bytes = compile_all_cached(&files);
        assert_eq!(
            cold_bytes,
            warm_bytes.as_slice(),
            "缓存命中产物必须与冷编译逐字节一致"
        );
        let again = compile_all_cached(&files);
        assert!(
            Arc::ptr_eq(&warm_bytes, &again),
            "编译缓存命中应是同一份 Arc"
        );
    }

    #[test]
    fn zyp2_dev_blob_is_decode_equivalent_to_zyp1_oracle() {
        let files: [(&'static str, &str); 2] = [("a.zypui", A), ("b.zypui", B)];
        let v1 = crate::compile(&files).expect("ZYP1");
        let v2 = compile_all_cached(&files);
        assert_eq!(
            format!("{:?}", zypui::decode::decode(&v1).expect("decode v1")),
            format!("{:?}", zypui::decode::decode(&v2).expect("decode v2")),
            "dev 产物切到 ZYP2 后，IR 仍须与 ZYP1 oracle 逐字段一致"
        );
        assert!(v2.starts_with(zypui::decode::MAGIC_V2));
        assert!(zypui::decode::page_toc(&v2).is_ok());
    }

    #[test]
    fn one_fragment_edit_only_replaces_its_own_blob_bucket() {
        let files: [(&'static str, &str); 2] = [("a.zypui", A), ("b.zypui", B)];
        let first = compile_all_cached(&files);
        let key_a = resource_key("a.zypui", A);
        let key_b = resource_key("b.zypui", B);
        let blob_a = blob_cache().get(&key_a, A.as_bytes()).expect("a blob");
        let blob_b = blob_cache().get(&key_b, B.as_bytes()).expect("b blob");
        let key_toc = toc_key(&files);
        assert_eq!(key_toc.id(), TOC_BUCKET_ID);
        let coarse: String = ['<', 'a', 'l', 'l', '>'].iter().collect();
        assert_ne!(key_toc.id(), coarse, "粗粒度整包键必须已移除");

        let edited: [(&'static str, &str); 2] = [
            (
                "a.zypui",
                "<component name=\"A\"><box key=\"x\"/></component>\n",
            ),
            ("b.zypui", B),
        ];
        let second = compile_all_cached(&edited);
        assert_ne!(first.as_slice(), second.as_slice(), "内容变了必须重编");

        let key_a2 = resource_key("a.zypui", edited[0].1);
        let new_a = blob_cache()
            .get(&key_a2, edited[0].1.as_bytes())
            .expect("new a blob");
        assert!(!Arc::ptr_eq(&blob_a, &new_a), "改动的 blob 必须重编");
        assert!(
            Arc::ptr_eq(
                &blob_b,
                &blob_cache().get(&key_b, B.as_bytes()).expect("b blob")
            ),
            "未改 fragment 的 blob 桶必须原样复用"
        );
        assert!(
            blob_cache().get(&key_a, A.as_bytes()).is_some(),
            "旧桶保留，不做全局清空"
        );

        let toc_a2 = toc_key(&edited);
        assert_ne!(key_toc.gen(), toc_a2.gen(), "TOC gen 必须随编辑变化");
        assert!(
            artifact_cache().get(&key_toc, &[]).is_some(),
            "旧 TOC gen 桶仍保留"
        );
        // 最终产物与未缓存的冷 ZYP2 编译一致（不能用 debug 下走缓存的 compile_zyp2）。
        let cold_edited = crate::encode::encode_zyp2(
            &crate::parse_all_uncached(&edited).expect("cold parse for edited"),
        );
        assert_eq!(second.as_slice(), cold_edited);
    }

    #[test]
    fn no_all_key_literal_survives_in_dev_cache() {
        // 这层是源码级门禁：缓存键只按文件/TOC 分桶，不允许粗粒度整包键。
        let src = include_str!("dev_cache.rs");
        let needle: String = ['<', 'a', 'l', 'l', '>'].iter().collect();
        assert!(!src.contains(&needle), "coarse whole-blob key is gone");
    }

    /// 库级 A/B 计时（无断言，仅供报告）：冷编译 vs 同内容命中。
    /// 用唯一文件名保证冷路径，不受同进程其它测试污染。
    #[test]
    fn library_ab_cold_vs_warm_zyp2_compile() {
        let name: &'static str =
            Box::leak(format!("wp_e_ab_{}.zypui", std::process::id()).into_boxed_str());
        let src: &'static str = Box::leak(
            "<component name=\"C\"><box/></component>\n\
             <page name=\"a\"><C/></page><page name=\"b\"><C/></page>\n\
             <page name=\"c\"><C/></page><page name=\"d\"><C/></page>\n"
                .to_string()
                .into_boxed_str(),
        );
        let files = [(name, src)];
        let t0 = std::time::Instant::now();
        let cold = compile_all_cached(&files);
        let cold_us = t0.elapsed().as_micros();
        let t1 = std::time::Instant::now();
        let warm = compile_all_cached(&files);
        let warm_us = t1.elapsed().as_micros();
        assert!(Arc::ptr_eq(&cold, &warm), "命中必须返回同一个 Arc");
        println!(
            "[WP-E] library A/B ZYP2 compile: cold {cold_us} us, warm {warm_us} us, {} bytes",
            cold.len()
        );
    }

    #[test]
    fn parallel_parse_matches_sequential() {
        // 每份文件的组件名必须唯一，否则 build 会报重名（那是语义错误，不是缓存问题）。
        let files: Vec<(&'static str, &'static str)> = (0..12)
            .map(|i| {
                let name: &'static str = Box::leak(format!("c{i}.zypui").into_boxed_str());
                let src: &'static str = Box::leak(
                    format!("<component name=\"C{i}\"><box/></component>\n").into_boxed_str(),
                );
                (name, src)
            })
            .collect();
        let sequential = parse_all_cached(&files).expect("sequential");
        let parallel = parse_all_parallel_cached(&files).expect("parallel");
        assert_eq!(
            format!("{:?}", sequential.components),
            format!("{:?}", parallel.components),
            "并行与顺序构建必须一致"
        );
    }
}
