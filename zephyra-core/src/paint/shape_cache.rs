//! 整形缓存（`paint` 阶段）。
//!
//! # 它解决什么
//!
//! `text_command` 在图集 revision 变化后必须重算字形四边形的 uv，但**整形结果
//! 与图集无关**：同样的 `(engine, text, style 指纹, max_width, font hash)` 永远给出
//! 同一个 `ShapedText`（行、字素簇、步进、基线）。旧代码把 uv 和整形结果绑在同一个
//! `GlyphQuadCache` 上，revision 一变就两者一起重算 —— 而 `render_stable` 在图集
//! 淘汰重排时会重跑整趟，于是**本来不必重算的整形被重复执行**。
//!
//! # 两层结构
//!
//! - **本帧层**（`local`）：一次 `render()` 调用内（含它的所有重跑趟）去重；
//!   同一页里重复出现的同一段文字只整形一次。随 `ShapeCache` 一起销毁。
//! - **跨帧层**（[`persistent_shape`]）：线程私有的有界 LRU，同样的输入在下一帧
//!   直接命中，省掉逐帧重复整形。默认开启；`ZEPHYRA_TEXT_CACHE=0` 关闭以做
//!   同二进制 A/B 对照。字体字节 / 样式 / 文本 / 约束任一变化自动 miss，
//!   engine 更换或显式 epoch bump 整层作废。
//!
//! 两层都只存**度量与位置**（`ShapedText`），不存 uv / 图集句柄，所以不存在
//! 陈旧 uv 被钉住的问题；图集 revision 仍由节点上的 `GlyphQuadCache` 独立把关。

// 指纹 / 世代 / 命中计数是给集成方与诊断用的入口，未必在每个 crate 配置里
// 都被调用；-D warnings 下显式声明这一点，避免误报。
#![allow(dead_code)]

use std::collections::HashMap;

use crate::text::ShapedText;

#[allow(dead_code)]
#[path = "cache/persistent_shape.rs"]
mod persistent_shape;

pub(crate) use persistent_shape::ShapeCacheCounters;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[inline]
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = FNV_OFFSET;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

#[inline]
fn fnv_word(h: &mut u64, word: u64) {
    for b in word.to_le_bytes() {
        *h ^= b as u64;
        *h = h.wrapping_mul(FNV_PRIME);
    }
}

/// 整形输入指纹。`text` 存自有副本而不是借用：属性每帧由 diff 重新对账，
/// 借来的 `&str` 可能在下一帧指向别处。
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) struct ShapeKey {
    engine: usize,
    text: Box<str>,
    style_fingerprint: u64,
    max_width_bits: u64,
    /// 字体字节哈希。0 = 调用方未提供（保持旧调用点兼容）；真实宿主可填入，
    /// 于是字体热替换也会自动 miss，不需要 bump epoch。
    font_hash: u64,
    /// 栅格器 / LUT 世代。由调用方显式递增；环境变量 `ZEPHYRA_TEXT_EPOCH`
    /// 提供进程级诊断入口。
    epoch: u64,
}

#[allow(dead_code)] // 由集成方热替换字体 / bump 世代时调用
impl ShapeKey {
    /// 构造一个缓存键（旧签名，额外维度取默认值 0）。
    pub(crate) fn new(
        engine: usize,
        text: &str,
        style_fingerprint: u64,
        max_width: Option<f32>,
    ) -> Self {
        Self {
            engine,
            text: text.into(),
            style_fingerprint,
            max_width_bits: max_width.map(|v| v.to_bits() as u64).unwrap_or(u64::MAX),
            font_hash: 0,
            epoch: 0,
        }
    }

    /// 把字体字节哈希并入键。`0` 表示"未知"（不参与区分）。
    pub(crate) fn with_font_hash(mut self, font_hash: u64) -> Self {
        self.font_hash = font_hash;
        self
    }

    /// 把显式世代并入键。
    pub(crate) fn with_epoch(mut self, epoch: u64) -> Self {
        self.epoch = epoch;
        self
    }

    /// 文本是否相同（命中路径用，避免为比较再分配）。
    #[cfg(test)]
    pub(crate) fn text_matches(&self, text: &str) -> bool {
        self.text.as_ref() == text
    }

    /// 确定性 64 位摘要：同一组输入在任意进程 / 任意构建都给出同一个值。
    pub(crate) fn digest_fnv1a64(&self) -> u64 {
        let mut h = fnv1a64(self.text.as_bytes());
        fnv_word(&mut h, self.engine as u64);
        fnv_word(&mut h, self.style_fingerprint);
        fnv_word(&mut h, self.max_width_bits);
        fnv_word(&mut h, self.font_hash);
        fnv_word(&mut h, self.epoch);
        h
    }
}

/// 一次 `render()` 调用内的整形缓存 + 跨帧层句柄。
#[derive(Debug)]
pub(crate) struct ShapeCache {
    local: HashMap<ShapeKey, ShapedText>,
    persistent: persistent_shape::PersistentShapeCache,
}

impl Default for ShapeCache {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)] // 诊断 / 显式世代失效入口，供集成方按需调用
impl ShapeCache {
    /// 空缓存（本帧层）；跨帧层按环境开关启用。
    pub(crate) fn new() -> Self {
        Self {
            local: HashMap::new(),
            persistent: persistent_shape::PersistentShapeCache::new(),
        }
    }

    /// 查缓存。`key` 必须按本帧的
    /// `(engine, text, style, max_width, font hash, epoch)` 构造。
    ///
    /// 跨帧命中时把结果克隆进本帧层 —— `ShapedText` 只是度量/位置，克隆远比
    /// 重新整形便宜，而且让返回类型保持借用，调用点无需改动。
    pub(crate) fn get(&mut self, key: &ShapeKey) -> Option<&ShapedText> {
        if self.local.contains_key(key) {
            return self.local.get(key);
        }
        if let Some(shaped) = self.persistent.get(key) {
            self.local.insert(key.clone(), shaped);
            return self.local.get(key);
        }
        None
    }

    /// 写入一份整形结果；同键后来者覆盖（内容相同，覆盖只为保持简洁）。
    pub(crate) fn insert(&mut self, key: ShapeKey, shaped: ShapedText) {
        self.persistent.insert(key.clone(), &shaped);
        self.local.insert(key, shaped);
    }

    /// 显式 bump 世代：整层作废（字体字节热替换 / 栅格算法版本变化）。
    pub(crate) fn bump_epoch(&mut self) {
        self.persistent.bump_epoch();
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.persistent.epoch()
    }

    /// 命中计数（诊断用）。
    pub(crate) fn stats(&self) -> ShapeCacheCounters {
        self.persistent.stats()
    }

    pub(crate) fn persistent_enabled(&self) -> bool {
        self.persistent.enabled()
    }

    /// 本帧缓存项数（单元测试用）。跨帧层的项数见
    /// `persistent_shape::PersistentShapeCache::len()`。
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.local.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Size;

    fn fresh() -> ShapeCache {
        persistent_shape::PersistentShapeCache::reset_for_test(
            persistent_shape::DEFAULT_MAX_ENTRIES,
            0,
        );
        ShapeCache::new()
    }

    fn shaped(width: f32) -> ShapedText {
        ShapedText {
            size: Size::new(width, 16.0),
            lines: Vec::new(),
            px_size: 16.0,
        }
    }

    #[test]
    fn hit_and_miss_on_identical_inputs() {
        let mut cache = fresh();
        let key = ShapeKey::new(0x1234, "Hello", 42, Some(120.0));
        assert!(cache.get(&key).is_none(), "空缓存必须 miss");
        cache.insert(key.clone(), shaped(50.0));
        assert_eq!(cache.get(&key).map(|s| s.size.width), Some(50.0));
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn style_and_width_change_invalidate() {
        let mut cache = fresh();
        let base = ShapeKey::new(1, "Hello", 10, Some(100.0));
        cache.insert(base.clone(), shaped(10.0));

        let style = ShapeKey::new(1, "Hello", 11, Some(100.0));
        let width = ShapeKey::new(1, "Hello", 10, Some(101.0));
        let engine = ShapeKey::new(2, "Hello", 10, Some(100.0));
        let text = ShapeKey::new(1, "World", 10, Some(100.0));
        for changed in [&style, &width, &engine, &text] {
            assert!(cache.get(changed).is_none(), "任一输入变化都必须 miss");
        }
        assert!(base.text_matches("Hello"));
        assert!(!base.text_matches("World"));
    }

    #[test]
    fn none_max_width_is_a_distinct_key() {
        let mut cache = fresh();
        let some = ShapeKey::new(1, "x", 7, Some(1.0));
        let none = ShapeKey::new(1, "x", 7, None);
        cache.insert(some.clone(), shaped(1.0));
        assert!(cache.get(&none).is_none());
        cache.insert(none, shaped(2.0));
        assert_eq!(cache.get(&some).map(|s| s.size.width), Some(1.0));
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn cached_result_is_identical_to_uncached_shaping() {
        use crate::text::{NullEngine, TextEngine, TextStyle};

        let mut engine = NullEngine { char_width: 7.0 };
        let style = TextStyle::default();
        let uncached = engine.shape("Hello world", &style, Some(80.0));

        let mut cache = fresh();
        let key = ShapeKey::new(0x55, "Hello world", 0, Some(80.0));
        cache.insert(key.clone(), engine.shape("Hello world", &style, Some(80.0)));
        assert_eq!(cache.get(&key).unwrap(), &uncached);
    }

    #[test]
    fn negative_zero_and_finite_bits_are_distinct() {
        let a = ShapeKey::new(1, "x", 1, Some(0.0));
        let b = ShapeKey::new(1, "x", 1, Some(-0.0));
        assert_ne!(a, b, "f32 位型差异必须区分，否则 0/-0 会串位");
    }

    // ---- cross-frame cache (this task) ------------------------------------

    #[test]
    fn cross_frame_hit_is_byte_identical_to_fresh_shape() {
        use crate::text::{NullEngine, TextEngine, TextStyle};

        persistent_shape::PersistentShapeCache::reset_for_test(
            persistent_shape::DEFAULT_MAX_ENTRIES,
            0,
        );
        let style = TextStyle::default();
        let key = ShapeKey::new(0xABCD, "跨帧标题", 77, Some(180.0));
        let mut engine = NullEngine { char_width: 9.0 };
        let fresh_shape = engine.shape("跨帧标题", &style, Some(180.0));

        let mut frame1 = ShapeCache::new();
        frame1.insert(key.clone(), fresh_shape.clone());
        drop(frame1);

        // 全新一帧：本帧层为空，但跨帧层命中。
        let mut frame2 = ShapeCache::new();
        assert!(frame2.local.is_empty());
        assert_eq!(frame2.get(&key), Some(&fresh_shape));
        assert_eq!(
            frame2.get(&key).unwrap(),
            &engine.shape("跨帧标题", &style, Some(180.0))
        );
    }

    #[test]
    fn sixty_frames_all_hit_and_stay_identical() {
        use crate::text::{NullEngine, TextEngine, TextStyle};

        persistent_shape::PersistentShapeCache::reset_for_test(
            persistent_shape::DEFAULT_MAX_ENTRIES,
            0,
        );
        let style = TextStyle::default();
        let mut engine = NullEngine { char_width: 4.0 };
        let expected = engine.shape("stable text", &style, Some(90.0));
        let key = ShapeKey::new(0x99, "stable text", 5, Some(90.0));
        ShapeCache::new().insert(key.clone(), expected.clone());

        for frame in 0..60 {
            let mut cache = ShapeCache::new();
            assert_eq!(
                cache.get(&key),
                Some(&expected),
                "frame {frame} must hit the same bytes"
            );
        }
        let stats = ShapeCache::new().stats();
        assert!(stats.hits >= 60, "60 帧至少 60 次跨帧命中: {stats:?}");
        assert_eq!(stats.misses, 0, "60 帧全部命中，不应有 miss: {stats:?}");
    }

    #[test]
    fn font_hash_size_style_theme_and_epoch_invalidate() {
        let mut cache = fresh();
        let key = ShapeKey::new(1, "Hello", 10, Some(100.0)).with_font_hash(0xF00D);
        cache.insert(key.clone(), shaped(10.0));
        assert!(cache.get(&key).is_some());

        let font = ShapeKey::new(1, "Hello", 10, Some(100.0)).with_font_hash(0xBEEF);
        let size = ShapeKey::new(1, "Hello", 10, Some(100.0))
            .with_font_hash(0xF00D)
            .with_epoch(1);
        let theme = ShapeKey::new(1, "Hello", 11, Some(100.0)).with_font_hash(0xF00D);
        for changed in [&font, &size, &theme] {
            assert!(cache.get(changed).is_none(), "任一输入变化都必须 miss");
        }

        // 显式 epoch bump 让整个跨帧层作废（含原键）。用新帧读，绕开本帧层。
        cache.bump_epoch();
        let mut next_frame = ShapeCache::new();
        assert!(
            next_frame.get(&key).is_none(),
            "epoch bump 后不得有陈旧结果"
        );
        assert_eq!(next_frame.epoch(), 1);
        let bumped = key.clone().with_epoch(1);
        cache.insert(bumped.clone(), shaped(12.0));
        assert_eq!(cache.get(&bumped).map(|s| s.size.width), Some(12.0));
    }

    #[test]
    fn engine_swap_clears_cross_frame_layer() {
        persistent_shape::PersistentShapeCache::reset_for_test(
            persistent_shape::DEFAULT_MAX_ENTRIES,
            0,
        );
        let key = ShapeKey::new(0x1111, "same text", 3, None);
        ShapeCache::new().insert(key.clone(), shaped(10.0));
        let mut other = ShapeCache::new();
        let swapped = ShapeKey::new(0x2222, "same text", 3, None);
        assert!(other.get(&swapped).is_none(), "engine 指针变化 ⇒ 整层作废");
        assert_eq!(
            persistent_shape::PersistentShapeCache::len(),
            0,
            "旧 engine 的结果不得留下"
        );
    }

    #[test]
    fn cross_frame_lru_eviction_order_and_memory_bound() {
        persistent_shape::PersistentShapeCache::reset_for_test(4, 0);
        let mut cache = ShapeCache::new();
        for i in 0..4u32 {
            cache.insert(
                ShapeKey::new(7, &format!("text-{i}"), 1, None),
                shaped(i as f32),
            );
        }
        // 用**新的一帧**命中 key0，使其成为跨帧层的 MRU（本帧层命中不会刷新
        // 跨帧 recency）；随后插入两个新键，LRU 尾部 key1 / key2 被淘汰。
        let k0 = ShapeKey::new(7, "text-0", 1, None);
        let mut touch = ShapeCache::new();
        assert!(touch.get(&k0).is_some());
        for i in 4..6u32 {
            cache.insert(
                ShapeKey::new(7, &format!("text-{i}"), 1, None),
                shaped(i as f32),
            );
        }
        assert_eq!(persistent_shape::PersistentShapeCache::len(), 4);
        // 用全新的 ShapeCache 读，避免本帧层里还留有旧键掩盖淘汰。
        let mut reader = ShapeCache::new();
        for i in [1u32, 2] {
            let gone = ShapeKey::new(7, &format!("text-{i}"), 1, None);
            assert!(
                reader.get(&gone).is_none(),
                "text-{i} 是 LRU 尾部，应先淘汰"
            );
        }
        for i in [0u32, 3, 4, 5] {
            let live = ShapeKey::new(7, &format!("text-{i}"), 1, None);
            assert!(reader.get(&live).is_some(), "text-{i} 应仍在缓存");
        }
        let stats = reader.stats();
        assert!(stats.evictions >= 2, "记录淘汰次数: {stats:?}");
    }

    #[test]
    fn deterministic_key_digest() {
        let a = ShapeKey::new(0x1234, "文本", 42, Some(100.0))
            .with_font_hash(9)
            .with_epoch(2);
        let b = ShapeKey::new(0x1234, "文本", 42, Some(100.0))
            .with_font_hash(9)
            .with_epoch(2);
        assert_eq!(a.digest_fnv1a64(), b.digest_fnv1a64());
        let c = b.clone().with_font_hash(10);
        assert_ne!(a.digest_fnv1a64(), c.digest_fnv1a64());
        let d = b.clone().with_epoch(3);
        assert_ne!(a.digest_fnv1a64(), d.digest_fnv1a64());
    }

    #[test]
    fn persistent_layer_never_grows_unbounded() {
        persistent_shape::PersistentShapeCache::reset_for_test(8, 0);
        let mut cache = ShapeCache::new();
        for frame in 0..60u32 {
            for i in 0..40u32 {
                cache.insert(
                    ShapeKey::new(1, &format!("frame-{frame}-text-{i}"), 1, None),
                    shaped(i as f32),
                );
            }
            assert!(
                persistent_shape::PersistentShapeCache::len() <= 8,
                "frame {frame} exceeded bound"
            );
        }
    }
}
