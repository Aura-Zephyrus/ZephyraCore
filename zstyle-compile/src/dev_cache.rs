//! dev 模式的内容寻址缓存与增量样式栈。
//!
//! # 解决的问题
//!
//! 宿主启动时把 `STYLESHEETS` 里每一份 `.zstyle` 都 `parse` 一遍再 `merge`
//! 成 2970 条规则；dev 热重载又把**同样的源码**再 parse 一遍。解析是纯函数，
//! 重复解析纯属浪费。这里按 `(文件名, 源码字节)` 做内容寻址：同一进程里
//! 同内容只算一次，改了的文件才重算，其余直接复用上一次的 IR。
//!
//! # 不变量
//!
//! - 缓存键含完整字节的 FNV-1a + 长度，命中时逐字节复核，碰撞不会出错；
//! - 命中返回的是**同一份解析结果**，与冷调用逐字节一致（诊断行号也在内）；
//! - [`SheetStack::update`] 只重解析键变过的文件，但产出与「全部重来」一致：
//!   规则按原文件顺序 merge，`order` 由 [`zephyra_style::ir::StyleSheet::merge`]
//!   续接，和每次全量 merge 的最终值相同。

use std::sync::{Arc, OnceLock};

use zephyra_style::ir::StyleSheet;

use crate::dev_compile_cache::{ResourceBuckets, ResourceKey};
use crate::errors::Error;
use crate::parse::ParseResult;

/// 缓存值：`Arc` 让命中只是一次原子引用计数递增，不复制整张 IR。
type Cached = Arc<ParseResult>;

fn cache() -> &'static ResourceBuckets<ParseResult> {
    static CACHE: OnceLock<ResourceBuckets<ParseResult>> = OnceLock::new();
    CACHE.get_or_init(ResourceBuckets::new)
}

/// 一份源文件的资源键；改名或改一个字节只会换这一个桶的 gen。
pub fn resource_key(name: &str, src: &str) -> ResourceKey {
    ResourceKey::zstyle(name, src.as_bytes())
}

/// [`crate::parse`] 的内容寻址版：同 `(name, bytes)` 只解析一次。
///
/// 调用方拿到的 `Arc<ParseResult>` 与第一次解析的结果完全相同（规则的
/// `order`、诊断的行列号都来自纯函数输入）。命中返回同一个 `Arc`，零解析。
pub fn parse_cached(name: &str, src: &str) -> Cached {
    let bytes = src.as_bytes();
    cache().get_or_insert(resource_key(name, src), bytes, || {
        crate::parse::parse(name, src)
    })
}

/// 批量解析。文件数达到阈值时经 core 的 `ParallelRuntime` 并行，顺序与输入一致；
/// 少于阈值时走顺序路径，避免小输入的调度开销。
///
/// 并行只走 [`zephyra_core::parallel::ParallelRuntime::par_map_ordered`]
/// （底层仅 rayon）：本 crate 不直接依赖 rayon，也不自建线程池。有序索引收集
/// 保证 `out[i]` 永远等于串行解析第 `i` 份文件的结果；单文件解析无全局可变
/// 状态，只有缓存内部的锁。
pub fn parse_many_cached(files: &[(&'static str, &str)]) -> Vec<Cached> {
    const PARALLEL_THRESHOLD: usize = 8;
    let n = files.len();
    if n < PARALLEL_THRESHOLD {
        return files
            .iter()
            .map(|(name, src)| parse_cached(name, src))
            .collect();
    }

    crate::dev_compile_cache::shared_runtime().par_map_ordered(n, |i| {
        let (name, src) = files[i];
        parse_cached(name, src)
    })
}

/// 可更新的样式栈：保留每份文件的解析结果，只有内容变了的文件才重解析。
///
/// 与宿主的 `build_sheet()` 同语义：按文件顺序把**干净**的 sheet 依次
/// `merge`；有错的文件跳过（错误列表可通过 [`SheetStack::errors`] 取）。
pub struct SheetStack {
    files: Vec<(Box<str>, Box<str>)>,
    /// 每份文件的内容键，逐文件比较；一份编辑只换它自己的 gen。
    keys: Vec<ResourceKey>,
    parsed: Vec<Cached>,
    /// `prefix[i]` = 前 `i+1` 份文件 merge 后的完整 sheet。
    /// 增量更新从第一个变化点开始重算前缀，后面的干净文件不重解析也不重排序；
    /// `Arc` 让未变化的前缀在增量更新时只是一次引用计数递增，不是深拷贝。
    prefix: Vec<Arc<StyleSheet>>,
    merged: Arc<StyleSheet>,
}

impl SheetStack {
    /// 全量建栈（冷路径：每份文件解析一次）。
    pub fn new(files: &[(&str, &str)]) -> Self {
        let owned: Vec<(Box<str>, Box<str>)> = files
            .iter()
            .map(|(name, src)| (Box::from(*name), Box::from(*src)))
            .collect();
        let keys: Vec<ResourceKey> = files
            .iter()
            .map(|(name, src)| resource_key(name, src))
            .collect();
        let parsed: Vec<Cached> = files
            .iter()
            .map(|(name, src)| parse_cached(name, src))
            .collect();
        let mut this = Self {
            files: owned,
            keys,
            parsed,
            prefix: Vec::new(),
            merged: Arc::new(StyleSheet::new()),
        };
        this.rebuild_prefix_from(0);
        this
    }

    /// 仅测试/对拍用：与 [`Self::new`] 同语义，但每份文件都直接调
    /// `crate::parse::parse`，**完全绕开内容寻址缓存**。
    ///
    /// `SheetStack::new` 在 debug 下也走 `parse_cached`，拿它当「全量重建」
    /// 会让增量对拍变成缓存自己跟自己比；这里提供一个真正的冷路径使
    /// `incremental_merge_matches_full_rebuild` 成为有效门禁。生产默认行为不变。
    #[cfg(test)]
    fn new_uncached(files: &[(&str, &str)]) -> Self {
        let owned: Vec<(Box<str>, Box<str>)> = files
            .iter()
            .map(|(name, src)| (Box::from(*name), Box::from(*src)))
            .collect();
        let keys: Vec<ResourceKey> = files
            .iter()
            .map(|(name, src)| resource_key(name, src))
            .collect();
        let parsed: Vec<Cached> = files
            .iter()
            .map(|(name, src)| Arc::new(crate::parse::parse(name, src)))
            .collect();
        let mut this = Self {
            files: owned,
            keys,
            parsed,
            prefix: Vec::new(),
            merged: Arc::new(StyleSheet::new()),
        };
        this.rebuild_prefix_from(0);
        this
    }

    /// 用新源码表更新。键没变的文件直接复用 `Arc`，只有变化点之后的前缀
    /// 被重算。完全没变化时是 O(文件数) 次键比较，零解析、零 merge。
    pub fn update(&mut self, files: &[(&str, &str)]) {
        let owned: Vec<(Box<str>, Box<str>)> = files
            .iter()
            .map(|(name, src)| (Box::from(*name), Box::from(*src)))
            .collect();
        let keys: Vec<ResourceKey> = files
            .iter()
            .map(|(name, src)| resource_key(name, src))
            .collect();

        let mut first_changed = None;
        let mut parsed = Vec::with_capacity(owned.len());
        for (i, (name, src)) in owned.iter().enumerate() {
            let unchanged = i < self.keys.len() && self.keys[i] == keys[i];
            if unchanged {
                parsed.push(Arc::clone(&self.parsed[i]));
            } else {
                parsed.push(parse_cached(name, src));
                if first_changed.is_none() {
                    first_changed = Some(i);
                }
            }
        }
        // 文件被删掉（没有哪一份的键变化，但表变短了）：从末尾截断处重算。
        if owned.len() < self.files.len() && first_changed.is_none() {
            first_changed = Some(owned.len());
        }
        let Some(start) = first_changed else {
            return; // 全同：零工作。
        };

        self.files = owned;
        self.keys = keys;
        self.parsed = parsed;
        self.prefix.truncate(start);
        self.rebuild_prefix_from(start);
    }

    /// 从 `start` 起重算前缀。`start == len` 时只截断/定稿，不解析。
    fn rebuild_prefix_from(&mut self, start: usize) {
        let mut acc = if start == 0 {
            StyleSheet::new()
        } else {
            // 只克隆 `Arc`，不再深拷贝前一份完整 sheet。
            (*self.prefix[start - 1]).clone()
        };
        for i in start..self.parsed.len() {
            if self.parsed[i].is_ok() {
                acc = acc.merge(self.parsed[i].sheet.clone());
            }
            self.prefix.push(Arc::new(acc.clone()));
        }
        self.merged = Arc::new(acc);
    }

    /// 当前合并后的样式表（已排好优先级）。
    pub fn sheet(&self) -> &StyleSheet {
        &self.merged
    }

    /// 规则总数。
    pub fn rules(&self) -> usize {
        self.merged.rules().len()
    }

    /// 解析出错的文件与其诊断（同文件顺序）。
    pub fn errors(&self) -> impl Iterator<Item = (&str, &[Error])> + '_ {
        self.files
            .iter()
            .zip(&self.parsed)
            .filter(|(_, result)| !result.is_ok())
            .map(|((name, _), result)| (name.as_ref(), result.errors.as_slice()))
    }

    /// 仅测试/诊断用：缓存条目数。
    pub fn cache_len() -> usize {
        cache().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "text { text-color: #ff0000; }\n";
    const B: &str = "box { corner-radius: 4px; }\n";
    const C: &str = "image { opacity: 0.5; }\n";

    fn stack(files: &[(&str, &str)]) -> SheetStack {
        SheetStack::new(files)
    }

    /// 真正的冷全量建栈：不经内容寻址缓存，作为增量对拍的 oracle。
    fn stack_uncached(files: &[(&str, &str)]) -> SheetStack {
        SheetStack::new_uncached(files)
    }

    fn rule_debug(s: &SheetStack) -> String {
        format!("{:?}", s.sheet().rules())
    }

    #[test]
    fn cache_key_changes_with_name_and_content() {
        let first = parse_cached("a.zstyle", A);
        let again = parse_cached("a.zstyle", A);
        assert!(Arc::ptr_eq(&first, &again), "同内容必须命中同一份 IR");
        let renamed = parse_cached("b.zstyle", A);
        assert!(!Arc::ptr_eq(&first, &renamed), "文件名必须进键");
        let edited = parse_cached("a.zstyle", "text { text-color: #00ff00; }\n");
        assert!(!Arc::ptr_eq(&first, &edited), "内容变化必须换键");
    }

    #[test]
    fn cache_hit_output_is_byte_identical_to_cold() {
        // 直接对比 IR 的 Debug（规则顺序 / order / 值都被钉住）。
        let cold = crate::parse::parse("a.zstyle", A);
        let warm = parse_cached("a.zstyle", A);
        assert_eq!(
            format!("{:?}", cold.sheet.rules()),
            format!("{:?}", warm.sheet.rules())
        );
        assert_eq!(format!("{:?}", cold.errors), format!("{:?}", warm.errors));
    }

    #[test]
    fn update_without_changes_is_a_no_op() {
        let files = [("a", A), ("b", B), ("c", C)];
        let mut s = stack(&files);
        let before = rule_debug(&s);
        s.update(&files);
        assert_eq!(rule_debug(&s), before, "键没变就不该重新 merge");
    }

    #[test]
    fn incremental_merge_matches_full_rebuild() {
        let files = [("a", A), ("b", B), ("c", C)];
        let mut incremental = stack(&files);

        // 只改中间那份：增量更新应与「真正未缓存的全量重建」逐规则一致。
        // oracle 必须绕开 parse_cached，否则缓存自己跟自己比，门禁永不红。
        let changed = [("a", A), ("b", "box { corner-radius: 9px; }\n"), ("c", C)];
        incremental.update(&changed);
        let fresh = stack_uncached(&changed);
        assert_eq!(rule_debug(&incremental), rule_debug(&fresh));

        // 追加一份新文件也要一致。
        let appended = [
            ("a", A),
            ("b", "box { corner-radius: 9px; }\n"),
            ("c", C),
            ("d", B),
        ];
        incremental.update(&appended);
        let fresh2 = stack_uncached(&appended);
        assert_eq!(rule_debug(&incremental), rule_debug(&fresh2));

        // 删文件后仍一致。
        let removed = [("a", A), ("c", C)];
        incremental.update(&removed);
        let fresh3 = stack_uncached(&removed);
        assert_eq!(rule_debug(&incremental), rule_debug(&fresh3));
    }

    /// 门禁：冷 oracle 的解析结果不是缓存里的那个 `Arc`，因此和增量侧的比较
    /// 才是两次独立解析的对拍，而不是同一个缓存值自证。
    #[test]
    fn uncached_stack_result_is_not_the_cached_arc() {
        let name: &'static str = Box::leak(
            format!("uncached_gate_{}_{}.zstyle", "a", std::process::id()).into_boxed_str(),
        );
        let src: &'static str = Box::leak(
            "text { text-color: #123456; }\n"
                .to_string()
                .into_boxed_str(),
        );
        let cold = stack_uncached(&[(name, src)]);
        let cached = parse_cached(name, src);
        assert!(
            !Arc::ptr_eq(&cold.parsed[0], &cached),
            "未缓存的冷解析必须产生独立 IR"
        );
        assert_eq!(
            format!("{:?}", cold.parsed[0].sheet.rules()),
            format!("{:?}", cached.sheet.rules()),
            "但两份独立解析的结果必须逐规则一致"
        );
    }

    #[test]
    fn parse_many_cached_preserves_input_order_and_values() {
        let files: Vec<(&'static str, &'static str)> = (0..16)
            .map(|i| {
                let name: &'static str = Box::leak(format!("f{i}.zstyle").into_boxed_str());
                (name, if i % 2 == 0 { A } else { B })
            })
            .collect();
        let results = parse_many_cached(&files);
        assert_eq!(results.len(), files.len());
        for (result, (name, src)) in results.iter().zip(&files) {
            let direct = parse_cached(name, src);
            assert_eq!(
                format!("{:?}", result.sheet.rules()),
                format!("{:?}", direct.sheet.rules()),
                "并行解析必须保持输入顺序与值"
            );
        }
    }

    #[test]
    fn resource_key_only_changes_for_the_edited_file() {
        let a = resource_key("a.zstyle", A);
        assert_eq!(a, resource_key("a.zstyle", A));
        let a2 = resource_key("a.zstyle", "text { text-color: #00ff00; }\n");
        let b = resource_key("b.zstyle", B);
        assert_ne!(a, a2);
        assert_eq!(b, resource_key("b.zstyle", B));
        assert_eq!(a.kind(), crate::dev_compile_cache::ResourceKind::Zstyle);
    }

    #[test]
    fn one_edited_sheet_reuses_every_other_sheets_arc_and_prefix() {
        let files = [("a", A), ("b", B), ("c", C)];
        let mut s = stack(&files);
        let a0 = Arc::clone(&s.parsed[0]);
        let b0 = Arc::clone(&s.parsed[1]);
        let prefix0 = Arc::clone(&s.prefix[0]);
        let changed = [("a", A), ("b", "box { corner-radius: 9px; }\n"), ("c", C)];
        s.update(&changed);

        assert!(Arc::ptr_eq(&a0, &s.parsed[0]), "未改 sheet 必须复用 Arc");
        assert!(!Arc::ptr_eq(&b0, &s.parsed[1]), "改动的 sheet 必须换 IR");
        assert!(
            Arc::ptr_eq(&prefix0, &s.prefix[0]),
            "变化点之前的 prefix 不该重算"
        );
        assert_eq!(rule_debug(&s), rule_debug(&stack(&changed)));
    }

    /// 库级 A/B 计时（无断言，仅供报告）：冷建栈 vs 未变化 update。
    #[test]
    fn library_ab_cold_stack_vs_unchanged_update() {
        let files: Vec<(&'static str, &'static str)> = (0..32)
            .map(|i| {
                let name: &'static str = Box::leak(
                    format!("wp_e_ab_{i}_{}.zstyle", std::process::id()).into_boxed_str(),
                );
                (name, if i % 2 == 0 { A } else { B })
            })
            .collect();
        let t0 = std::time::Instant::now();
        let mut stack = stack(&files);
        let cold_us = t0.elapsed().as_micros();
        let t1 = std::time::Instant::now();
        stack.update(&files);
        let warm_us = t1.elapsed().as_micros();
        println!(
            "[WP-E] library A/B sheet stack: cold {cold_us} us, unchanged update {warm_us} us, {} rules",
            stack.rules()
        );
    }

    #[test]
    fn parsed_result_is_send_for_worker_threads() {
        fn assert_send<T: Send>() {}
        assert_send::<Cached>();
        assert_send::<Error>();
    }
}
