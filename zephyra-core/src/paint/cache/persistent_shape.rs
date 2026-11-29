//! 跨帧整形缓存（有界 LRU + 世代失效）。
//!
//! `paint::ShapeCache` 原本只活在一次 `render()` 内：同一趟里重复的文字只排一次，
//! 但跨帧每次都要重排。本层把结果留在**当前线程**的有界存储里，下一帧用同一个
//! `(engine, text, style 指纹, max_width, font hash, epoch)` 键直接命中。
//!
//! 为什么线程私有：paint 本身是单线程阶段；避免全局锁，也避免测试之间串味。
//! 为什么有界：页面滚动 / 文字逐帧变化时，键会持续增长 —— 必须有硬上限，
//! 否则内存无界。LRU 尾部先淘汰。
//!
//! 失效有三条独立路径，缺一不可：
//!
//! 1. 键本身：文本 / 样式指纹 / `max_width` / 字体字节哈希任一变化即 miss；
//! 2. engine 更换：同一线程里 engine 指针变化时整层清空（含指针复用场景）；
//! 3. `epoch`：字体文件被热替换、LUT / 栅格算法版本号变化时由调用方 bump，
//!    整层清空。环境变量 `ZEPHYRA_TEXT_EPOCH` 提供进程级诊断入口。
//!
//! `ZEPHYRA_TEXT_CACHE=0` 关闭跨帧层（退化为原来的每帧缓存），用于同二进制
//! before/after 对照；此时本层完全不参与命中也不写回。

use std::cell::RefCell;
use std::collections::HashMap;

use crate::text::ShapedText;

use super::ShapeKey;

/// 跨帧层默认最多保留多少条整形结果。
pub(crate) const DEFAULT_MAX_ENTRIES: usize = 1024;

/// 缓存命中计数（诊断 / A/B 用）。
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ShapeCacheCounters {
    pub(crate) lookups: u64,
    pub(crate) hits: u64,
    pub(crate) misses: u64,
    pub(crate) evictions: u64,
    pub(crate) epoch_bumps: u64,
}

/// 基于单调 tick 的有界 LRU。命中刷新 tick，超限时淘汰 tick 最小的项。
#[derive(Debug)]
struct Store {
    entries: HashMap<ShapeKey, (ShapedText, u64)>,
    max_entries: usize,
    tick: u64,
    epoch: u64,
    /// 上一次接触的 engine 指针。换 engine ⇒ 整层作废（含地址复用场景）。
    engine: Option<usize>,
    counters: ShapeCacheCounters,
}

impl Store {
    fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries: max_entries.max(1),
            tick: 0,
            epoch: 0,
            engine: None,
            counters: ShapeCacheCounters::default(),
        }
    }

    fn check_engine(&mut self, engine: usize) {
        if self.engine == Some(engine) {
            return;
        }
        self.clear();
        self.engine = Some(engine);
    }

    fn get(&mut self, key: &ShapeKey) -> Option<ShapedText> {
        self.check_engine(key.engine);
        self.counters.lookups += 1;
        let hit = self.entries.get_mut(key).map(|slot| {
            self.tick = self.tick.wrapping_add(1);
            slot.1 = self.tick;
            slot.0.clone()
        });
        if hit.is_some() {
            self.counters.hits += 1;
        } else {
            self.counters.misses += 1;
        }
        hit
    }

    fn insert(&mut self, key: ShapeKey, shaped: ShapedText) {
        self.check_engine(key.engine);
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(key, (shaped, self.tick));
        while self.entries.len() > self.max_entries {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, (_, tick))| *tick)
                .map(|(key, _)| key.clone());
            let Some(victim) = victim else { break };
            self.entries.remove(&victim);
            self.counters.evictions += 1;
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    fn set_epoch(&mut self, epoch: u64) -> bool {
        if self.epoch == epoch {
            return false;
        }
        self.epoch = epoch;
        self.clear();
        self.counters.epoch_bumps += 1;
        true
    }
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store::new(DEFAULT_MAX_ENTRIES));
}

fn with_store<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    STORE.with(|slot| f(&mut slot.borrow_mut()))
}

/// `ShapeCache` 的跨帧句柄。它自己不持有结果，只持有本帧身份与开关。
#[derive(Debug)]
pub(super) struct PersistentShapeCache {
    enabled: bool,
    engine: Option<usize>,
    epoch: u64,
}

impl Default for PersistentShapeCache {
    fn default() -> Self {
        Self::new()
    }
}

impl PersistentShapeCache {
    pub(super) fn new() -> Self {
        let enabled = !matches!(
            std::env::var("ZEPHYRA_TEXT_CACHE").ok().as_deref(),
            Some("0" | "false" | "off")
        );
        let epoch = std::env::var("ZEPHYRA_TEXT_EPOCH")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let epoch = if enabled {
            with_store(|s| {
                // 世代只能前进：显式 bump 之后，进程级环境变量的默认值不能把它
                // 倒退回去（否则陈旧条目会被重新认作有效）。
                if epoch > s.epoch {
                    s.set_epoch(epoch);
                }
                s.epoch.max(epoch)
            })
        } else {
            epoch
        };
        Self {
            enabled,
            engine: None,
            epoch,
        }
    }

    #[inline]
    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    /// 查跨帧层。未开启 / engine 更换时永远 miss。
    pub(super) fn get(&mut self, key: &ShapeKey) -> Option<ShapedText> {
        if !self.enabled {
            return None;
        }
        if self.engine.is_none() {
            self.engine = Some(key.engine);
        } else if self.engine != Some(key.engine) {
            // 指针换成另一台引擎：整层作废，避免地址复用带出旧字形。
            with_store(|s| s.clear());
            self.engine = Some(key.engine);
        }
        with_store(|s| s.get(key))
    }

    pub(super) fn insert(&mut self, key: ShapeKey, shaped: &ShapedText) {
        if !self.enabled {
            return;
        }
        if self.engine.is_none() {
            self.engine = Some(key.engine);
        } else if self.engine != Some(key.engine) {
            with_store(|s| s.clear());
            self.engine = Some(key.engine);
        }
        with_store(|s| s.insert(key, shaped.clone()));
    }

    /// 显式 bump：字体字节热替换 / LUT 变化时调用，整层作废。
    pub(super) fn bump_epoch(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        with_store(|s| {
            s.set_epoch(self.epoch);
        });
    }

    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(super) fn stats(&self) -> ShapeCacheCounters {
        with_store(|s| s.counters)
    }

    /// 仅供单元测试重置线程局部状态。
    #[cfg(test)]
    pub(super) fn reset_for_test(max_entries: usize, epoch: u64) {
        with_store(|s| {
            *s = Store::new(max_entries);
            s.epoch = epoch;
        });
    }

    #[cfg(test)]
    pub(super) fn len() -> usize {
        with_store(|s| s.entries.len())
    }

    #[cfg(test)]
    pub(super) fn keys() -> Vec<ShapeKey> {
        with_store(|s| {
            let mut keys: Vec<(u64, ShapeKey)> = s
                .entries
                .iter()
                .map(|(k, (_, tick))| (*tick, k.clone()))
                .collect();
            keys.sort_by_key(|(tick, _)| *tick);
            keys.into_iter().map(|(_, k)| k).collect()
        })
    }
}
