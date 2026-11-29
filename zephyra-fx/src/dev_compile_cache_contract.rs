//! Dev 缓存的 **std-only 契约层**：内容键 / 资源桶 / 变更批处理。
//!
//! 这一小段刻意与并行运行时分开：`zstyle-compile` / `zypui-compile` 通过
//! `#[path] = ".../dev_compile_cache.rs"` 拿到完整实现，而 `zephyra-cli` 只
//! 需要同一份 [`ChangeBatcher`] / [`ResourceKey`] 契约来给 watcher 去抖 ——
//! CLI 不能依赖主仓任何运行时 crate，于是它直接 `#[path]` 包含**本文件**。
//! 同一份源码、同一套测试，没有第二份实现，也没有新增依赖。
//!
//! 资源键是 `(kind, id, gen)`：
//! - `kind` 区分 `.zstyle` 与 `.zypui` 命名空间，同名文件不会串桶；
//! - `id` 是文件名（或产物的逻辑名，如 ZYP2 的 TOC 桶）；
//! - `gen` 是名字 + 全部字节的 FNV-1a（或由多个 gen 派生的 TOC gen）。
//!
//! 缓存是**按桶**的：`get_or_insert` 只触碰传入的那一个键，改一份文件不会
//! 清空其它桶，也不会重算其它文件。命中时逐字节复核原文（哈希碰撞不会
//! 造成错误结果），并返回 `Arc`，所以「热路径零解析」可以靠指针同一性证明。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0001_0000_01b3;

/// FNV-1a 64 位哈希。纯函数、无依赖，与 `zephyra-core` 的样式缓存同一族。
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = FNV_OFFSET;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// 内容键：名字 + 源码字节的哈希，加两个长度做二次区分。
///
/// 名字进键是必须的：同一段 CSS/XML 挂在不同的文件名下，诊断里的 `file`
/// 字段不同，产出并不相同。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContentKey {
    hash: u64,
    name_len: u32,
    len: u32,
}

/// 由名字和字节算键。分隔符把「名字末尾 + 字节开头」区分开，避免
/// `("ab", "c")` 与 `("a", "bc")` 落到同一个哈希流。
pub fn key_of(name: &str, bytes: &[u8]) -> ContentKey {
    let mut h = FNV_OFFSET;
    for &b in name.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h ^= 0xff;
    h = h.wrapping_mul(FNV_PRIME);
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    ContentKey {
        hash: h,
        name_len: name.len() as u32,
        len: bytes.len() as u32,
    }
}

impl ContentKey {
    pub fn hash(&self) -> u64 {
        self.hash
    }
}

/// 资源命名空间。同名源文件在不同编译器里必须是不同的桶。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    Zstyle,
    Zypui,
}

/// 内容寻址的资源键：`(kind, id, gen)`。
///
/// 每个源文件一个桶；产物桶（例如 ZYP2 的 TOC gen）也走同一个类型，但用
/// 不同的 `id`，因此不会出现旧代码里那个粗糙的整包键。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ResourceKey {
    kind: ResourceKind,
    id: Box<str>,
    gen: u64,
}

impl ResourceKey {
    pub fn new(kind: ResourceKind, id: impl Into<Box<str>>, gen: u64) -> Self {
        Self {
            kind,
            id: id.into(),
            gen,
        }
    }

    /// `.zstyle` 源文件的桶键：文件名 + 全部字节参与哈希。
    pub fn zstyle(name: &str, bytes: &[u8]) -> Self {
        Self::new(ResourceKind::Zstyle, name, key_of(name, bytes).hash())
    }

    /// `.zypui` 源文件的桶键：文件名 + 全部字节参与哈希。
    pub fn zypui(name: &str, bytes: &[u8]) -> Self {
        Self::new(ResourceKind::Zypui, name, key_of(name, bytes).hash())
    }

    /// 用新的 gen 派生同一命名空间下的另一个桶键（ZYP2 TOC 产物桶）。
    pub fn with_gen(&self, gen: u64) -> Self {
        Self::new(self.kind, self.id.as_ref(), gen)
    }

    /// 把若干资源 gen 与额外字节链成一个新 gen（FNV-1a 流）。
    pub fn chain_gen(gens: impl IntoIterator<Item = u64>, extra: &[u8]) -> u64 {
        let mut h = FNV_OFFSET;
        for g in gens {
            for b in g.to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(FNV_PRIME);
            }
        }
        for &b in extra {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
        h
    }

    pub fn kind(&self) -> ResourceKind {
        self.kind
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn gen(&self) -> u64 {
        self.gen
    }
}

struct Bucket<V> {
    /// 原文留着做逐字节复核（哈希碰撞时视为未命中）。
    bytes: Box<[u8]>,
    value: Arc<V>,
}

/// 按 [`ResourceKey`] 分桶的线程安全缓存。
///
/// 与旧 `DevCompileCache` 的差别是键里显式带 `kind` / `id` / `gen`，且
/// `get_or_insert` 只锁住整张桶表做一次查找/插入，不会有一个「所有文件
/// 共用的整包键」被任意一次编辑 invalidate。
pub struct ResourceBuckets<V> {
    buckets: RwLock<HashMap<ResourceKey, Bucket<V>>>,
}

impl<V> Default for ResourceBuckets<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V> ResourceBuckets<V> {
    pub fn new() -> Self {
        Self {
            buckets: RwLock::new(HashMap::new()),
        }
    }

    /// 命中返回 `Arc`；原文不一致（理论上只有哈希碰撞）视为未命中。
    pub fn get(&self, key: &ResourceKey, bytes: &[u8]) -> Option<Arc<V>> {
        let guard = self.buckets.read().unwrap_or_else(|e| e.into_inner());
        guard.get(key).and_then(|b| {
            if b.bytes.as_ref() == bytes {
                Some(Arc::clone(&b.value))
            } else {
                None
            }
        })
    }

    /// 命中直接返回同一个 `Arc`；未命中算一次并只填这一个桶。
    pub fn get_or_insert(
        &self,
        key: ResourceKey,
        bytes: &[u8],
        compute: impl FnOnce() -> V,
    ) -> Arc<V> {
        if let Some(value) = self.get(&key, bytes) {
            return value;
        }
        let value = Arc::new(compute());
        let mut guard = self.buckets.write().unwrap_or_else(|e| e.into_inner());
        let bucket = guard.entry(key).or_insert_with(|| Bucket {
            bytes: bytes.into(),
            value,
        });
        Arc::clone(&bucket.value)
    }

    /// 仅测试/诊断用：清空所有桶并报告条目数。
    pub fn clear(&self) {
        self.buckets
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub fn len(&self) -> usize {
        self.buckets.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 变更批处理器：把一小段时间窗内的多次文件变更合并成**一次**重建。
///
/// `push` 记录（去重后的）变更 id 与最后一次事件时间；`ready(now)` 只在
/// 距最后一次变更已过去整个窗口时才为真，`take` 取走整批。这样编辑器分两遍
/// 保存、或一次写多个 `.zstyle`，都只触发一轮编译。
#[derive(Debug)]
pub struct ChangeBatcher {
    pending: Vec<Box<str>>,
    last_change: Option<Instant>,
    window: Duration,
}

impl ChangeBatcher {
    pub fn new(window: Duration) -> Self {
        Self {
            pending: Vec::new(),
            last_change: None,
            window,
        }
    }

    /// 记录一个变更 id；同一 id 在批内只保留一次。
    pub fn push(&mut self, id: impl Into<Box<str>>, now: Instant) {
        let id = id.into();
        if !self.pending.iter().any(|p| p.as_ref() == id.as_ref()) {
            self.pending.push(id);
        }
        self.last_change = Some(now);
    }

    /// 有未交付的批次且安静够久 => 可以交付这一批。
    pub fn ready(&self, now: Instant) -> bool {
        !self.pending.is_empty()
            && self
                .last_change
                .is_some_and(|t| now.saturating_duration_since(t) >= self.window)
    }

    /// 取走整批（清空内部状态，包括计时基点）。
    pub fn take(&mut self) -> Vec<Box<str>> {
        self.last_change = None;
        std::mem::take(&mut self.pending)
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a64_is_stable_and_content_sensitive() {
        let a = fnv1a64(b"a.zstyle");
        assert_eq!(a, fnv1a64(b"a.zstyle"));
        assert_ne!(a, fnv1a64(b"b.zstyle"));
        assert_ne!(a, fnv1a64(b""));
        assert_eq!(fnv1a64(b""), FNV_OFFSET);
    }

    #[test]
    fn cache_key_changes_with_name_and_content() {
        let k = key_of("a", b"body{}");
        assert_eq!(k, key_of("a", b"body{}"));
        assert_ne!(k, key_of("b", b"body{}"), "名字必须进键");
        assert_ne!(k, key_of("a", b"body{ }"), "内容必须进键");
        assert_ne!(
            key_of("ab", b"c"),
            key_of("a", b"bc"),
            "名字/内容边界不能碰"
        );
    }

    #[test]
    fn resource_key_changes_only_for_its_own_file() {
        let a = ResourceKey::zstyle("a.zstyle", b"x:1;");
        assert_eq!(a, ResourceKey::zstyle("a.zstyle", b"x:1;"));
        assert_ne!(a, ResourceKey::zstyle("b.zstyle", b"x:1;"), "文件名进键");
        let a2 = ResourceKey::zstyle("a.zstyle", b"x:2;");
        assert_ne!(a, a2, "内容变化只换 a 自己的 gen");
        assert_eq!(a.id(), "a.zstyle");
        assert_eq!(a.kind(), ResourceKind::Zstyle);
        assert_eq!(a2.kind(), ResourceKind::Zstyle);
        assert_eq!(a2.id(), "a.zstyle");
        // 同名文件在两套命名空间里必须是不同的桶。
        assert_ne!(a, ResourceKey::zypui("a.zstyle", b"x:1;"));
        // 产物桶有独立 id，不等于任何一个源文件桶。
        assert_ne!(
            a,
            ResourceKey::new(ResourceKind::Zypui, "zypui-toc", a.gen())
        );
    }

    #[test]
    fn resource_buckets_are_isolated_per_file() {
        let buckets = ResourceBuckets::<u32>::new();
        let ka = ResourceKey::zstyle("a.zstyle", b"1");
        let kb = ResourceKey::zstyle("b.zstyle", b"2");
        let va = buckets.get_or_insert(ka.clone(), b"1", || 1);
        let vb = buckets.get_or_insert(kb.clone(), b"2", || 2);
        assert_eq!(*va, 1);
        assert_eq!(*vb, 2);
        assert_eq!(buckets.len(), 2);

        // 只改 a：b 的 Arc 必须原样保留（指针同一），桶数只增不减。
        let ka2 = ResourceKey::zstyle("a.zstyle", b"3");
        let va2 = buckets.get_or_insert(ka2, b"3", || 3);
        assert!(Arc::ptr_eq(
            &vb,
            &buckets.get(&kb, b"2").expect("b untouched")
        ));
        assert!(!Arc::ptr_eq(&va, &va2));
        assert_eq!(buckets.len(), 3);
        assert_eq!(*buckets.get(&ka, b"1").expect("old a bucket kept"), 1);
        assert!(buckets.get(&ka, b"9").is_none(), "原文复核必须挡住碰撞");
    }

    #[test]
    fn chain_gen_includes_every_source_gen_and_extra_bytes() {
        let a = ResourceKey::zypui("a.zypui", b"x");
        let b = ResourceKey::zypui("b.zypui", b"y");
        let g = ResourceKey::chain_gen([a.gen(), b.gen()], b"toc");
        assert_eq!(g, ResourceKey::chain_gen([a.gen(), b.gen()], b"toc"));
        assert_ne!(g, ResourceKey::chain_gen([a.gen()], b"toc"));
        assert_ne!(g, ResourceKey::chain_gen([a.gen(), b.gen()], b"toc!"));
        // 一个文件变了，派生 gen 也跟着变。
        let b2 = ResourceKey::zypui("b.zypui", b"y!");
        assert_ne!(g, ResourceKey::chain_gen([a.gen(), b2.gen()], b"toc"));
    }

    #[test]
    fn change_batcher_coalesces_a_burst_into_one_batch() {
        let t0 = Instant::now();
        let mut b = ChangeBatcher::new(Duration::from_millis(250));
        b.push("a.zstyle", t0);
        b.push("b.zstyle", t0 + Duration::from_millis(50));
        b.push("a.zstyle", t0 + Duration::from_millis(90)); // 去重
        assert!(!b.ready(t0 + Duration::from_millis(200)));
        // 最后一次变更在 t0+90ms，窗口 250ms ⇒ t0+340ms 才就绪。
        assert!(!b.ready(t0 + Duration::from_millis(339)));
        assert!(b.ready(t0 + Duration::from_millis(340)));

        let batch = b.take();
        assert_eq!(batch.len(), 2, "一批只交付一次: {batch:?}");
        assert!(batch.iter().any(|p| p.as_ref() == "a.zstyle"));
        assert!(batch.iter().any(|p| p.as_ref() == "b.zstyle"));
        assert!(b.is_empty());
        assert!(
            !b.ready(t0 + Duration::from_millis(400)),
            "空批不该再报就绪"
        );
    }

    #[test]
    fn change_batcher_resets_its_window_on_every_change() {
        let t0 = Instant::now();
        let window = Duration::from_millis(250);
        let mut b = ChangeBatcher::new(window);
        b.push("a.zstyle", t0);
        assert!(b.ready(t0 + window));
        // 窗口快到了又来一份保存：计时基点必须重置。
        b.push("b.zstyle", t0 + window - Duration::from_millis(1));
        assert!(!b.ready(t0 + window));
        assert!(b.ready(t0 + window + window - Duration::from_millis(1)));
        assert_eq!(b.take().len(), 2);
    }
}
