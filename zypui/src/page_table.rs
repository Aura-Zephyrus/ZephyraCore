//! ZYP2 页表：按需 `decode_page` + 小 LRU（当前页 + 1）。
//!
//! 旧路径在启动时把整份 blob 的所有页全部解码。8 页 / 1300 节点时那是一次
//! 线性成本；新路径只读 TOC 与目标页块，LRU 保留当前页与上一页，因此来回切页
//! 时两页都不需要重解。组件表在所有页之间共享，TOC 的 `deps` 记录 `<Use>` 闭包。

use crate::decode::{decode_page, page_toc, PageTocEntry};
use crate::ir::RawUi;
use crate::ZypuiError;

/// 按需解码的页表。
pub struct PageTable {
    blob: Vec<u8>,
    toc: Vec<PageTocEntry>,
    /// 已解码页，按 LRU 顺序（最旧在前、最新在后）。容量固定为 2。
    decoded: Vec<(usize, RawUi)>,
    hits: u64,
    misses: u64,
}

impl PageTable {
    /// 「当前 + 1」的容量。切页往返时两页都热。
    pub const CAPACITY: usize = 2;

    /// 从 ZYP2 blob 建表（只读 TOC，不解码任何页块）。
    pub fn new(blob: Vec<u8>) -> Result<Self, ZypuiError> {
        let toc = page_toc(&blob)?;
        Ok(Self {
            blob,
            toc,
            decoded: Vec::with_capacity(Self::CAPACITY),
            hits: 0,
            misses: 0,
        })
    }

    /// TOC 中的全部页（只读）。
    pub fn toc(&self) -> &[PageTocEntry] {
        &self.toc
    }

    /// 页名是否存在。
    pub fn has_page(&self, name: &str) -> bool {
        self.toc.iter().any(|e| e.name == name)
    }

    /// 当前驻留的页数。
    pub fn resident(&self) -> usize {
        self.decoded.len()
    }

    /// 命中 / 未命中次数。
    pub fn stats(&self) -> (u64, u64) {
        (self.hits, self.misses)
    }

    /// 取一页：命中直接借用，未命中只解码该页并按 LRU 淘汰最旧项。
    pub fn page(&mut self, name: &str) -> Result<&RawUi, ZypuiError> {
        let idx = self
            .toc
            .iter()
            .position(|e| e.name == name)
            .ok_or_else(|| ZypuiError {
                msg: format!("工件中没有页 `{name}`"),
            })?;
        if let Some(pos) = self.decoded.iter().position(|(i, _)| *i == idx) {
            let entry = self.decoded.remove(pos);
            self.decoded.push(entry);
            self.hits += 1;
            return Ok(&self.decoded.last().unwrap().1);
        }

        let raw = decode_page(&self.blob, name)?;
        self.misses += 1;
        if self.decoded.len() >= Self::CAPACITY {
            self.decoded.remove(0);
        }
        self.decoded.push((idx, raw));
        Ok(&self.decoded.last().unwrap().1)
    }

    /// 对应页的 `<Use>` 闭包（来自 TOC，无需解码页块）。
    pub fn page_deps(&self, name: &str) -> &[&'static str] {
        self.toc
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.deps.as_slice())
            .unwrap_or(&[])
    }
}

// PageTable 的 LRU 用例住在 `zypui-compile`（它依赖 zypui，可以合法构造 ZYP2 blob），
// 见 `zypui-compile/src/encode.rs` 的 `page_table_lru_*` 测试。
