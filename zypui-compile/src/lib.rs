#![forbid(unsafe_code)]
#![deny(rustdoc::broken_intra_doc_links)]
//! `zypuic` 的库入口：解析、校验、编译 `.zypui` 文本。
//!
//! # 为什么既是 bin 又是 lib
//!
//! bin 是命令行工具（`zypuic check` 进 CI）。lib 给 **build.rs** 用：
//! 应用在构建期调 [`compile`] 把 `.zypui` 编进 `OUT_DIR`，`include_bytes!`
//! 吃进运行时；也给 **dev 模式**用 —— 宿主运行期 [`parse_all`] 文本、热迭代，
//! 与 zstylec 的 dev 模式同一先例。
//!
//! ```text
//! dev:     .zypui 文本 ──parse_all──▶ RawUi ──Ui::new──▶ 每帧 build
//! release: build.rs ──compile──▶ OUT_DIR/*.bin ──include_bytes!──▶ decode ─▶ 同上
//! ```
//!
//! 两条路共享同一份 IR（见 `zypui::ir` 的命门说明）。
//!
//! # `fmt`：只动位置
//!
//! IR 不是源码形状 —— 属性顺序、一行几个元素、缩进在编译产物里一概不留痕迹。
//! 所以排版器直接吃原文、只重排位置（跨行标签合一、一行一个元素、`key` 在前
//! `class` 收尾），引号内一个字节不改。规则与判据见 `fmt` 模块文档。

mod build;
// dev 编译路径的共享原语（内容寻址缓存 / 变更去抖 / 原子快照 / 后台 worker）。
/// WP-F: conservative compile-time style / layout baking and the ZYP2 baked table.
pub mod bake;
mod dev_cache;
#[path = "../../zephyra-fx/src/dev_compile_cache.rs"]
pub mod dev_compile_cache;
pub mod encode;
mod expr_parse;
mod fmt;
pub mod xml;

pub use dev_cache::{
    compile_all_cached, parse_all_cached, parse_all_parallel_cached, parse_file_cached,
};

#[cfg(test)]
mod tests;

// 排版门禁：扫仓内全部 `.zypui`（不是内联样例），所以单独一个文件。
#[cfg(test)]
#[path = "tests/style_gate_tests.rs"]
mod style_gate_tests;

// 与 `zstylec::fmt` 同一个理由：根作用域上的 `format` 会跟 std 的 `format!` 宏
// 撞名，`cargo doc` 直接让整个 crate 文档不出来（`zstylec` 实测踩过）。
pub use fmt::{format as format_ui, is_formatted};
pub use xml::{Diag, Level, XEl, XNode};
/// 重新导出 IR，供 build.rs 生成 per-page blob 时构造单页工件。
pub use zypui::RawUi;

/// 解析 + 构建多份 `.zypui` 文件（组件跨文件共享命名空间）。
///
/// 出错时返回**全部**诊断 —— 一次看到所有错，而不是改一个跑一趟。
///
/// dev（debug）构建按每份文件的 `(name, bytes)` 内容寻址：热重载时未改动的
/// 文件不再重跑词法/语法分析，构建阶段照旧（跨文件命名空间是语义的一部分）。
/// 结果与逐文件冷解析逐字节一致。release 走原始一次性路径。
pub fn parse_all(files: &[(&'static str, &str)]) -> Result<RawUi, Vec<Diag>> {
    #[cfg(debug_assertions)]
    {
        dev_cache::parse_all_cached(files)
    }
    #[cfg(not(debug_assertions))]
    {
        parse_all_uncached(files)
    }
}

/// 不缓存的原始解析路径（release 构建与冷/热等价测试使用）。
///
/// `dev_cache` 的 parity 测试在 debug 下也调用它，确保「冷」真的绕开缓存，
/// 而不是拿缓存函数自己跟自己比。`parse_all` 的 debug 默认行为不变。
#[cfg_attr(debug_assertions, allow(dead_code))]
pub(crate) fn parse_all_uncached(files: &[(&'static str, &str)]) -> Result<RawUi, Vec<Diag>> {
    let mut parsed: Vec<(&'static str, Vec<XEl>)> = Vec::with_capacity(files.len());
    for (name, src) in files {
        let (els, diags) = xml::parse_xml(src, name);
        // 非法 XML 直接短路：build 阶段的诊断建立在语法成立之上。
        if has_errors(&diags) {
            return Err(diags);
        }
        parsed.push((name, els));
    }
    build::build(&parsed)
}

/// 单文件版（CLI check 用）。
pub fn parse(file: &'static str, src: &str) -> Result<RawUi, Vec<Diag>> {
    parse_all(&[(file, src)])
}

/// 编译成二进制（旧 ZYP1 格式，仍作为 oracle 保留）。
pub fn compile(files: &[(&'static str, &str)]) -> Result<Vec<u8>, Vec<Diag>> {
    Ok(encode::encode(&parse_all(files)?))
}

/// 编译成 ZYP2（单 blob + TOC + 每页独立块），build.rs 的正式入口。
pub fn compile_zyp2(files: &[(&'static str, &str)]) -> Result<Vec<u8>, Vec<Diag>> {
    Ok(encode::encode_zyp2(&parse_all(files)?))
}

/// 诊断是否包含错误。
pub fn has_errors(diags: &[Diag]) -> bool {
    diags.iter().any(|d| d.level == Level::Error)
}

#[cfg(test)]
#[path = "tests/fmt_tests.rs"]
mod fmt_tests;
