#![deny(rustdoc::broken_intra_doc_links)]
//! 声明层：样式表 → 属性值。
//!
//! # 这个 crate 负责什么
//!
//! 一件半事：
//!
//! 1. **完整的那件**：把 `.zstyle`（CSS 语法）解析成 [`ir::StyleSheet`]，
//!    再把这份 IR `apply` 到 `zephyra_core::node::Node` 上。
//! 2. **半件**：`apply` 需要的 [`zephyra_core::property::PropertyKey`] / [`zephyra_core::property::PropertyValue`] 全部来自
//!    `zephyra-core`——本 crate **不定义任何属性**。
//!
//! # 为什么不并进 core
//!
//! `zephyra-core` 外部依赖极少（`cargo tree -p zephyra-core --depth 1` 恰好出现三行：
//! `zephyra-core` / `zephyra-vector` / `rayon`；`zephyra-vector` 仍只依赖 `ab_glyph` / `bytemuck`；
//! `forbid(unsafe_code)` 不变——rayon 是安全依赖，我们的源码仍零 unsafe）。CSS 解析器迟早要引 crate，
//! 所以它必须住在这里。
//!
//! # 两种模式，一份 IR
//!
//! ```text
//! dev:     .zstyle 文本  ──cssparser──▶  StyleSheet(IR) ──apply──▶ Node
//! release: .zstyle 字节 ──反序列化────▶  StyleSheet(IR) ──apply──▶ Node
//!                                       ^^^^^^^^^^^^^^^^^^^
//!                                       两边产出同一个类型
//! ```
//!
//! ⚠️ `apply` 与 IR **只有一份实现**。这是本设计唯一的命门——如果 release 走一条
//! 独立的、更简化的路径（比如烘焙成 style block），那 `apply` 就要写两遍，
//! 而两套规则会漂移：症状是「dev 里对、release 里错」，极难定位。

pub mod anim;
pub mod apply;
/// ZST1 blob → `StyleSheet` (WP-F). Release entry point; no dev-parser dependency.
pub mod decode;
pub mod ir;
/// P1: 伪状态位标志、结构化伪类与 zstyle 原生 motion 词汇表。
pub mod state;

#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;

#[cfg(test)]
mod state_tests;

pub use apply::SheetStyler;
pub use ir::{Declaration, Selector, StyleRule, StyleSheet};
