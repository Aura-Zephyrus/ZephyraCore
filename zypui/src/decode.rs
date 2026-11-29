//! 二进制 → [`RawUi`]。零解析：只有长度前缀的反序列化。
//!
//! # 格式（与 `zypuic::encode` 一一对应，改一处必改另一处 + round-trip 测试）
//!
//! ```text
//! ZYP1（旧格式，`decode()` 仍兼容）：
//! magic   "ZYP1"
//! u32     组件数 × (str 名; u32 参数数 × str; u32 模板节点数 × node)
//! u32     页数   × (str 名; u32 根节点数 × node)
//!
//! ZYP2（新格式，单 blob + TOC + 按需解码）：
//! magic   "ZYP2"
//! u32     flags（bit0 = has_toc）
//! u32     组件数 × (str 名; u32 参数数 × str; u32 模板节点数 × node)
//! u32     页数
//! TOC     页数 × (str 名; u32 offset; u32 length; u32 deps 数 × str)
//! 页块    pages[i].offset 起始、长度 pages[i].length：
//!         u32 根节点数 × node
//!
//! `decode_page(bytes, name)` 只读 TOC 与目标页块，其余页块一个字节都不解码；
//! 组件表始终读取（`<Use>` 引用需要它）。TOC 里的 `deps` 是该页 <Use> 闭包。
//!
//! node    u8 kind: 0=El 1=If 2=For 3=Use 4=Slot
//!   El    u8 tag(0=Text 1=Image 2=Box 3=Control); opt(expr) key;
//!         u32 × classtok; u32 × (str 属性名, expr); u32 × node
//!   If    expr; u32 × node(then); u32 × node(else)
//!   For   str var; opt(str) index; expr list; u32 × node
//!   Use   str 组件名; opt(expr) key; u32 × classtok; u32 × (str 实参名, expr);
//!         u32 × node(调用方子树)
//!
//! classtok u8 kind: 0=Lit(str) 1=If(expr, str) 2=Dyn(expr)
//! expr    u8 kind: 0=LitS(str) 1=LitF(f32 LE) 2=LitB(u8) 3=Ref(str) 4=Binding(str)
//!                  5=Call(str, u32 × expr) 6=Bin(u8 op, expr, expr)
//!                  7=Not(expr) 8=Neg(expr) 9=Cond(expr, expr, expr)
//! str     u32 字节长 + UTF-8（内容 Box::leak —— 每次加载泄一次，不是每帧）
//! opt(x)  u8 有无(0/1) + x
//! ```
//!
//! # 损坏输入与安全保证
//!
//! `decode()` / `decode_page()` / `page_toc()` 对**任意字节串**都是全函数：
//! 只返回 `Ok` 或 `Err(ZypuiError)`，不 panic、不中止进程。具体保证：
//!
//! - 所有读入都经 `Reader` 检查边界；越界/非法标签/UTF-8 错误一律 `Err`。
//! - 每个 `u32` 数量字段都先经 `Reader::items` 同时受「剩余字节数」与硬上限
//!   `MAX_ITEMS` 约束，再用 `try_reserve_exact` 预留容量 —— 不会出现
//!   `with_capacity(40 亿)` 触发 `handle_alloc_error` 进程中止。
//! - 节点树与表达式递归分别受 `MAX_DEPTH` / `MAX_EXPR_DEPTH` 约束，超限
//!   返回 `Err`，不会栈溢出。文本侧 `.zypui` 的 XML 元素有独立深度上限
//!   （见 `zypui-compile/src/xml.rs` 的 `MAX_XML_DEPTH`）。
//!
//! `Box::leak` 的字符串是刻意的「每加载一次泄漏」，不属于 panic。

use crate::expr::{BinOp, Expr};
use crate::ir::{ClassTok, Component, ElementNode, ForNode, IfNode, Node, Page, RawUi, UseNode};
use crate::ZypuiError;
use zephyra_core::core::{Rect, Size};
use zephyra_core::id::NodeTag;
use zephyra_core::layout::MeasureResult;
use zephyra_core::layout::{
    plan::{BakedNode, BakedPage, BakedStyleProfile, BakedTable, LayoutPlan},
    Constraints,
};
use zephyra_core::property::codec::{StringTable, ValueReader};

/// 旧格式魔数（`b"ZYP1"`），`decode()` 仍向后兼容。
pub const MAGIC: &[u8; 4] = b"ZYP1";
/// 新格式魔数（`b"ZYP2"`）。
pub const MAGIC_V2: &[u8; 4] = b"ZYP2";
/// `flags` 的 bit0：TOC 存在。ZYP2 恒置 1。
pub const FLAG_HAS_TOC: u32 = 1;
/// `flags` 的 bit1：末尾附带编译期烘焙表（WP-F）。
pub const FLAG_HAS_BAKED: u32 = 2;

/// 单个 `u32` 数量字段允许的最大元素数。即使剩余字节撑得起，也不允许
/// 一次性预留超过这个数量 —— 防止 `with_capacity` 直接分配数十 GB 后
/// `handle_alloc_error` 中止进程（攻击者可控的长度字段不能变成 DoS）。
pub const MAX_ITEMS: usize = 1 << 20; // 1,048,576

/// 节点树最大层级数：根节点为第 0 层，`depth >= MAX_DEPTH` 一律 `Err`。
/// 64 层远超正常 `.zypui` 的嵌套，又远低于默认线程栈的溢出阈值。
pub const MAX_DEPTH: u32 = 64;

/// 表达式最大嵌套层数：`depth >= MAX_EXPR_DEPTH` 一律 `Err`。
/// 表达式与节点共用同一个递归下降过程，同样需要深度闸门。
pub const MAX_EXPR_DEPTH: u32 = 64;

/// TOC 中的一条页记录。
#[derive(Debug, Clone)]
pub struct PageTocEntry {
    /// 页名。
    pub name: &'static str,
    /// 页块相对 blob 起点的字节偏移。
    pub offset: usize,
    /// 页块字节长度。
    pub length: usize,
    /// 该页 `<Use>` 闭包里的组件名（供反向依赖图预热）。
    pub deps: Vec<&'static str>,
}

/// 反序列化。同时接受 ZYP1（旧产物）与 ZYP2（TOC 新产物）。
///
/// 对任意字节串均返回 `Ok` 或 `Err`，不 panic、不中止进程：所有数量字段
/// 受 `MAX_ITEMS` + 剩余字节双重夹紧并用 `try_reserve_exact` 预留，
/// 所有递归受 `MAX_DEPTH` / `MAX_EXPR_DEPTH` 限制（详见模块文档）。
pub fn decode(bytes: &[u8]) -> Result<RawUi, ZypuiError> {
    if bytes.starts_with(MAGIC_V2) {
        decode_v2(bytes, None)
    } else {
        decode_v1(bytes)
    }
}

/// 按需解码**一页**：返回包含完整组件表 + 目标页的 [`RawUi`]。
///
/// 与 `decode()` 中同页的 `Debug` 表示逐字段一致（oracle-b 的硬约束）。
pub fn decode_page(bytes: &[u8], name: &str) -> Result<RawUi, ZypuiError> {
    if !bytes.starts_with(MAGIC_V2) {
        return crate::err("decode_page 需要 ZYP2（含 TOC）工件");
    }
    decode_v2(bytes, Some(name))
}

/// 只读 TOC（不解码任何页块）—— 页表用它建名字索引。
pub fn page_toc(bytes: &[u8]) -> Result<Vec<PageTocEntry>, ZypuiError> {
    if !bytes.starts_with(MAGIC_V2) {
        return crate::err("page_toc 需要 ZYP2（含 TOC）工件");
    }
    let mut r = Reader { b: bytes, p: 0 };
    r.expect(MAGIC_V2)?;
    if r.u32()? & FLAG_HAS_TOC == 0 {
        return crate::err("ZYP2 工件缺少 TOC 标志");
    }
    let _ = components(&mut r)?;
    let n_pages = r.u32()?;
    read_toc(&mut r, n_pages)
}

fn decode_v1(bytes: &[u8]) -> Result<RawUi, ZypuiError> {
    let mut r = Reader { b: bytes, p: 0 };
    r.expect(MAGIC)?;
    let n_comp = r.u32()?;
    let mut components = r.vec(n_comp)?;
    for _ in 0..n_comp {
        let name = r.str()?;
        let n_params = r.u32()?;
        let mut params = r.vec(n_params)?;
        for _ in 0..n_params {
            params.push(r.str()?);
        }
        let n_body = r.u32()?;
        let body = nodes(&mut r, n_body, 0)?;
        components.push(Component { name, params, body });
    }
    let n_pages = r.u32()?;
    let mut pages = r.vec(n_pages)?;
    for _ in 0..n_pages {
        let name = r.str()?;
        let n_root = r.u32()?;
        let root = nodes(&mut r, n_root, 0)?;
        pages.push(Page { name, root });
    }
    Ok(RawUi { components, pages })
}

/// 读组件表（ZYP1 / ZYP2 共用）。
fn components(r: &mut Reader) -> Result<Vec<Component>, ZypuiError> {
    let n_comp = r.u32()?;
    let mut components = r.vec(n_comp)?;
    for _ in 0..n_comp {
        let name = r.str()?;
        let n_params = r.u32()?;
        let mut params = r.vec(n_params)?;
        for _ in 0..n_params {
            params.push(r.str()?);
        }
        let n_body = r.u32()?;
        let body = nodes(r, n_body, 0)?;
        components.push(Component { name, params, body });
    }
    Ok(components)
}

/// 读 TOC。offset / length 必须落在 blob 内，否则损坏输入直接 `Err`。
fn read_toc(r: &mut Reader, n_pages: u32) -> Result<Vec<PageTocEntry>, ZypuiError> {
    let total = r.b.len();
    let mut toc = r.vec(n_pages)?;
    for _ in 0..n_pages {
        let name = r.str()?;
        let offset = r.u32()? as usize;
        let length = r.u32()? as usize;
        let end = offset.checked_add(length).ok_or_else(|| ZypuiError {
            msg: "TOC 页块偏移溢出".into(),
        })?;
        if end > total {
            return crate::err(format!("TOC 页块 `{name}` 超出 blob 边界"));
        }
        let n_deps = r.u32()?;
        let mut deps = r.vec(n_deps)?;
        for _ in 0..n_deps {
            deps.push(r.str()?);
        }
        toc.push(PageTocEntry {
            name,
            offset,
            length,
            deps,
        });
    }
    Ok(toc)
}

/// ZYP2 解码。`filter` 为 `Some(name)` 时只解码该页。
fn decode_v2(bytes: &[u8], filter: Option<&str>) -> Result<RawUi, ZypuiError> {
    let mut r = Reader { b: bytes, p: 0 };
    r.expect(MAGIC_V2)?;
    if r.u32()? & FLAG_HAS_TOC == 0 {
        return crate::err("ZYP2 工件缺少 TOC 标志");
    }
    let components = components(&mut r)?;
    let n_pages = r.u32()?;
    let toc = read_toc(&mut r, n_pages)?;
    let mut pages = Vec::with_capacity(if filter.is_some() { 1 } else { toc.len() });
    for entry in &toc {
        if let Some(want) = filter {
            if entry.name != want {
                continue;
            }
        }
        let mut pr = Reader {
            b: &bytes[entry.offset..entry.offset + entry.length],
            p: 0,
        };
        let n_root = pr.u32()?;
        let root = nodes(&mut pr, n_root, 0)?;
        pages.push(Page {
            name: entry.name,
            root,
        });
    }
    if let Some(want) = filter {
        if pages.is_empty() {
            return crate::err(format!("工件中没有页 `{want}`"));
        }
    }
    Ok(RawUi { components, pages })
}

/// 读 `n` 个兄弟节点。`depth` 为这些节点所在的层级（根列表为 0）。
/// 每层子节点由 `node` 以 `depth + 1` 递归调用，深度闸门在 `node` 入口。
fn nodes(r: &mut Reader, n: u32, depth: u32) -> Result<Vec<Node>, ZypuiError> {
    let mut out = r.vec(n)?;
    for _ in 0..n {
        out.push(node(r, depth)?);
    }
    Ok(out)
}

/// 读一个节点。`depth >= MAX_DEPTH` 立即 `Err`，杜绝深嵌套 blob 栈溢出。
fn node(r: &mut Reader, depth: u32) -> Result<Node, ZypuiError> {
    if depth >= MAX_DEPTH {
        return crate::err(format!("节点嵌套深度超过上限 {MAX_DEPTH}"));
    }
    match r.u8()? {
        0 => {
            let tag = match r.u8()? {
                0 => NodeTag::Text,
                1 => NodeTag::Image,
                2 => NodeTag::Box,
                3 => NodeTag::Control,
                k => return crate::err(format!("非法元素标签 {k}")),
            };
            let key = opt_expr(r, 0)?;
            let n_class = r.u32()?;
            let mut classes = r.vec(n_class)?;
            for _ in 0..n_class {
                classes.push(classtok(r, 0)?);
            }
            let n_attr = r.u32()?;
            let mut attrs = r.vec(n_attr)?;
            for _ in 0..n_attr {
                let name = r.str()?;
                attrs.push((name, expr(r, 0)?));
            }
            let n_child = r.u32()?;
            let children = nodes(r, n_child, depth + 1)?;
            Ok(Node::El(ElementNode {
                tag,
                key,
                classes,
                attrs,
                children,
            }))
        }
        1 => {
            let cond = expr(r, 0)?;
            let n_then = r.u32()?;
            let then = nodes(r, n_then, depth + 1)?;
            let n_els = r.u32()?;
            let els = nodes(r, n_els, depth + 1)?;
            Ok(Node::If(IfNode { cond, then, els }))
        }
        2 => {
            let var = r.str()?;
            let index = opt_str(r)?;
            let track_key = opt_expr(r, 0)?;
            let list = expr(r, 0)?;
            let n_body = r.u32()?;
            let body = nodes(r, n_body, depth + 1)?;
            Ok(Node::For(ForNode {
                var,
                index,
                track_key,
                list,
                body,
            }))
        }
        3 => {
            let comp = r.str()?;
            let key = opt_expr(r, 0)?;
            let n_class = r.u32()?;
            let mut class_extra = r.vec(n_class)?;
            for _ in 0..n_class {
                class_extra.push(classtok(r, 0)?);
            }
            let n_arg = r.u32()?;
            let mut args = r.vec(n_arg)?;
            for _ in 0..n_arg {
                let name = r.str()?;
                args.push((name, expr(r, 0)?));
            }
            let n_child = r.u32()?;
            let children = nodes(r, n_child, depth + 1)?;
            Ok(Node::Use(UseNode {
                comp,
                key,
                class_extra,
                args,
                children,
            }))
        }
        4 => Ok(Node::Slot),
        k => crate::err(format!("非法节点类型 {k}")),
    }
}

fn classtok(r: &mut Reader, depth: u32) -> Result<ClassTok, ZypuiError> {
    match r.u8()? {
        0 => Ok(ClassTok::Lit(r.str()?)),
        1 => {
            let cond = expr(r, depth + 1)?;
            let tok = r.str()?;
            Ok(ClassTok::If { cond, tok })
        }
        2 => Ok(ClassTok::Dyn(expr(r, depth + 1)?)),
        k => crate::err(format!("非法分类名词类型 {k}")),
    }
}

/// 读一个表达式。`depth >= MAX_EXPR_DEPTH` 立即 `Err`，杜绝深嵌套
/// 表达式（Bin/Not/Neg/Cond/Field/Call）把栈打爆。
fn expr(r: &mut Reader, depth: u32) -> Result<Expr, ZypuiError> {
    if depth >= MAX_EXPR_DEPTH {
        return crate::err(format!("表达式嵌套深度超过上限 {MAX_EXPR_DEPTH}"));
    }
    match r.u8()? {
        0 => Ok(Expr::LitS(r.str()?)),
        1 => Ok(Expr::LitF(f32::from_le_bytes(
            r.bytes(4)?.try_into().unwrap(),
        ))),
        2 => match r.u8()? {
            0 => Ok(Expr::LitB(false)),
            1 => Ok(Expr::LitB(true)),
            k => crate::err(format!("非法布尔 {k}")),
        },
        3 => Ok(Expr::Ref(r.str()?)),
        4 => Ok(Expr::Binding(r.str()?)),
        5 => {
            let name = r.str()?;
            let n = r.u32()?;
            let mut args = r.vec(n)?;
            for _ in 0..n {
                args.push(expr(r, depth + 1)?);
            }
            Ok(Expr::Call(name, args))
        }
        6 => {
            let op = match r.u8()? {
                0 => BinOp::Add,
                1 => BinOp::Sub,
                2 => BinOp::Mul,
                3 => BinOp::Div,
                4 => BinOp::Eq,
                5 => BinOp::Ne,
                6 => BinOp::Lt,
                7 => BinOp::Le,
                8 => BinOp::Gt,
                9 => BinOp::Ge,
                10 => BinOp::And,
                11 => BinOp::Or,
                12 => BinOp::Mod,
                k => return crate::err(format!("非法运算符 {k}")),
            };
            let l = expr(r, depth + 1)?;
            let rr = expr(r, depth + 1)?;
            Ok(Expr::Bin(op, Box::new(l), Box::new(rr)))
        }
        7 => Ok(Expr::Not(Box::new(expr(r, depth + 1)?))),
        8 => Ok(Expr::Neg(Box::new(expr(r, depth + 1)?))),
        9 => {
            let c = expr(r, depth + 1)?;
            let a = expr(r, depth + 1)?;
            let b = expr(r, depth + 1)?;
            Ok(Expr::Cond(Box::new(c), Box::new(a), Box::new(b)))
        }
        10 => {
            let base = expr(r, depth + 1)?;
            let name = r.str()?;
            Ok(Expr::Field(Box::new(base), name))
        }
        k => crate::err(format!("非法表达式类型 {k}")),
    }
}

fn opt_expr(r: &mut Reader, depth: u32) -> Result<Option<Expr>, ZypuiError> {
    match r.u8()? {
        0 => Ok(None),
        1 => Ok(Some(expr(r, depth)?)),
        k => crate::err(format!("非法可选项标记 {k}（应为 0/1）")),
    }
}

fn opt_str(r: &mut Reader) -> Result<Option<&'static str>, ZypuiError> {
    match r.u8()? {
        0 => Ok(None),
        1 => Ok(Some(r.str()?)),
        k => crate::err(format!("非法可选项标记 {k}（应为 0/1）")),
    }
}

/// 边界检查的字节游标。所有读入经它，越界一律 `Err`。
struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    fn expect(&mut self, magic: &[u8; 4]) -> Result<(), ZypuiError> {
        if self.bytes(4)? != &magic[..] {
            return crate::err("不是 .zypui 二进制（魔数不符）");
        }
        Ok(())
    }

    fn u8(&mut self) -> Result<u8, ZypuiError> {
        Ok(self.bytes(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, ZypuiError> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }

    /// 数量字段的双重夹紧：硬上限 `MAX_ITEMS` + 剩余字节数。
    ///
    /// 两种夹紧缺一不可：只看剩余字节时，一个几 MB 的 blob 仍可声明上百万
    /// 个 `ClassTok`（每项几十字节），足以打爆内存；只看硬上限则会在短 blob
    /// 上把明显越界的长度也放过。两者都过才返回可用容量。
    fn items(&self, n: u32) -> Result<usize, ZypuiError> {
        let n = n as usize;
        if n > MAX_ITEMS {
            return crate::err(format!("数量字段 {n} 超过硬上限 {MAX_ITEMS}"));
        }
        if n > self.b.len() - self.p {
            return crate::err(format!("数量字段 {n} 超过剩余字节数"));
        }
        Ok(n)
    }

    /// 数量字段 → 受控容量的空 `Vec`。
    ///
    /// 先经 `items` 夹紧，再用 `try_reserve_exact` 预留：即使上限内的大数
    /// 也无法触发 `handle_alloc_error`（返回 `Err` 而不是中止进程）。
    fn vec<T>(&self, n: u32) -> Result<Vec<T>, ZypuiError> {
        let n = self.items(n)?;
        let mut v = Vec::new();
        v.try_reserve_exact(n).map_err(|_| ZypuiError {
            msg: format!("数量 {n} 的容量预留失败"),
        })?;
        Ok(v)
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], ZypuiError> {
        let end = self.p.checked_add(n).ok_or(ZypuiError {
            msg: "长度溢出".into(),
        })?;
        if end > self.b.len() {
            return crate::err(format!(
                "二进制提前结束（要 {} 字节，剩 {}）",
                n,
                self.b.len() - self.p
            ));
        }
        let s = &self.b[self.p..end];
        self.p = end;
        Ok(s)
    }

    /// 读一个字符串并 `Box::leak` 成 `&'static`。每次加载泄一次（见 lib.rs）。
    fn str(&mut self) -> Result<&'static str, ZypuiError> {
        let n = self.u32()? as usize;
        let raw = self.bytes(n)?;
        let s = std::str::from_utf8(raw).map_err(|_| ZypuiError {
            msg: "字符串不是 UTF-8".into(),
        })?;
        Ok(Box::leak(s.to_string().into_boxed_str()))
    }
}

// ===================== WP-F: ZYP2 baked table =====================

/// Read the baked table appended after the ZYP2 page blocks.
///
/// Returns `None` for ZYP1, ZYP2 without the baked flag, or a truncated table.
/// `decode()` / `decode_page()` never look at these bytes, so their `RawUi`
/// output remains ZYP1-identical.
pub fn baked_table(bytes: &[u8]) -> Option<BakedTable> {
    if !bytes.starts_with(MAGIC_V2) {
        return None;
    }
    let mut r = Reader { b: bytes, p: 0 };
    r.expect(MAGIC_V2).ok()?;
    if r.u32().ok()? & FLAG_HAS_BAKED == 0 {
        return None;
    }
    let _ = components(&mut r).ok()?;
    let n_pages = r.u32().ok()?;
    let toc = read_toc(&mut r, n_pages).ok()?;
    let end = toc.iter().map(|e| e.offset + e.length).max().unwrap_or(r.p);
    let len_bytes = bytes.get(end..end + 4)?;
    let len = u32::from_le_bytes(len_bytes.try_into().ok()?) as usize;
    let section = bytes.get(end + 4..end + 4 + len)?;
    decode_baked_section(section, 0).ok()
}

/// Decode a baked-table section (starting at `offset`) with full bounds checks.
pub fn decode_baked_section(bytes: &[u8], offset: usize) -> Result<BakedTable, ZypuiError> {
    fn fail(msg: &str) -> ZypuiError {
        ZypuiError { msg: msg.into() }
    }
    let empty = StringTable::new();
    let mut h = ValueReader::new(bytes, &empty);
    h.pos = offset;
    if h.take(4).map_err(|e| fail(&e.to_string()))? != b"BKST" {
        return Err(fail("烘焙表缺少 BKST 标记"));
    }
    let rev_bytes = h.take(8).map_err(|e| fail(&e.to_string()))?;
    let revision = u64::from_le_bytes(rev_bytes.try_into().map_err(|_| fail("修订号长度错误"))?);
    let n_strings = h.u32().map_err(|e| fail(&e.to_string()))?;
    let mut leaked = Vec::with_capacity((n_strings as usize).min(1 << 16));
    for _ in 0..n_strings {
        let n = h.u32().map_err(|e| fail(&e.to_string()))? as usize;
        let raw = h.take(n).map_err(|e| fail(&e.to_string()))?;
        let s = std::str::from_utf8(raw).map_err(|_| fail("烘焙表字符串不是 UTF-8"))?;
        let leaked_str: &'static str = Box::leak(s.to_string().into_boxed_str());
        leaked.push(leaked_str);
    }
    let strings = StringTable::from_strings(leaked);
    let mut r = ValueReader::new(bytes, &strings);
    r.pos = h.pos;

    let n_pages = r.u32().map_err(|e| fail(&e.to_string()))?;
    let mut pages = Vec::with_capacity((n_pages as usize).min(4096));
    for _ in 0..n_pages {
        // Page names are raw length-prefixed strings (not string-table indices).
        let n_name = r.u32().map_err(|e| fail(&e.to_string()))? as usize;
        let raw = r.take(n_name).map_err(|e| fail(&e.to_string()))?;
        let name_str = std::str::from_utf8(raw).map_err(|_| fail("页名不是 UTF-8"))?;
        let name: &'static str = Box::leak(name_str.to_string().into_boxed_str());
        let n_nodes = r.u32().map_err(|e| fail(&e.to_string()))?;
        let mut nodes = Vec::with_capacity((n_nodes as usize).min(1 << 16));
        for _ in 0..n_nodes {
            let n_path = r.u32().map_err(|e| fail(&e.to_string()))?;
            let mut path = Vec::with_capacity((n_path as usize).min(4096));
            for _ in 0..n_path {
                path.push(r.u32().map_err(|e| fail(&e.to_string()))?);
            }
            let profile = if r.u8().map_err(|e| fail(&e.to_string()))? == 0 {
                None
            } else {
                let n = r.u32().map_err(|e| fail(&e.to_string()))?;
                let mut decls = Vec::with_capacity((n as usize).min(4096));
                for _ in 0..n {
                    let name = r.string().map_err(|e| fail(&e.to_string()))?;
                    let key = zephyra_core::props::by_name(name)
                        .ok_or_else(|| fail(&format!("未知烘焙属性 {name}")))?;
                    let value = r.value().map_err(|e| fail(&e.to_string()))?;
                    decls.push((key, value));
                }
                Some(BakedStyleProfile::new(revision, decls))
            };
            let plan = if r.u8().map_err(|e| fail(&e.to_string()))? == 0 {
                None
            } else {
                let f = |r: &mut ValueReader<'_>| -> Result<f32, ZypuiError> {
                    r.f32().map_err(|e| fail(&e.to_string()))
                };
                let constraints = Constraints {
                    min: Size::new(f(&mut r)?, f(&mut r)?),
                    max: Size::new(f(&mut r)?, f(&mut r)?),
                };
                let measure = MeasureResult {
                    size: Size::new(f(&mut r)?, f(&mut r)?),
                    content: Size::new(f(&mut r)?, f(&mut r)?),
                };
                let rect = Rect::new(f(&mut r)?, f(&mut r)?, f(&mut r)?, f(&mut r)?);
                Some(LayoutPlan::new(revision, constraints, measure, rect))
            };
            nodes.push(BakedNode {
                path,
                profile,
                plan,
            });
        }
        pages.push(BakedPage { name, nodes });
    }
    Ok(BakedTable::new(revision, pages))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reader(bytes: &[u8]) -> Reader<'_> {
        Reader { b: bytes, p: 0 }
    }

    #[test]
    fn reader_expect_accepts_magic_and_rejects_mismatch() {
        let mut r = reader(&[b'Z', b'Y', b'P', b'1', 0x7F]);
        assert!(r.expect(MAGIC).is_ok());
        assert_eq!(r.u8().unwrap(), 0x7F, "expect 应恰好消费 4 字节");

        let err = reader(b"NOPE").expect(MAGIC).unwrap_err();
        assert!(err.msg.contains("魔数"), "{err:?}");

        let err = reader(b"ZY").expect(MAGIC).unwrap_err();
        assert!(err.msg.contains("提前结束"), "{err:?}");
    }

    #[test]
    fn reader_u8_reads_exact_bytes_and_advances() {
        let mut r = reader(&[0x01, 0xFF, 0x00]);
        assert_eq!(r.u8().unwrap(), 1);
        assert_eq!(r.u8().unwrap(), 255);
        assert_eq!(r.u8().unwrap(), 0);
        let err = r.u8().unwrap_err();
        assert!(err.msg.contains("提前结束"), "{err:?}");
        assert!(reader(&[]).u8().is_err());
    }

    #[test]
    fn reader_u32_is_little_endian() {
        assert_eq!(
            reader(&[0x78, 0x56, 0x34, 0x12]).u32().unwrap(),
            0x1234_5678
        );
        assert_eq!(reader(&[0, 0, 0, 0]).u32().unwrap(), 0);
        assert_eq!(reader(&[0xFF, 0xFF, 0xFF, 0xFF]).u32().unwrap(), u32::MAX);
        let err = reader(&[1, 2, 3]).u32().unwrap_err();
        assert!(err.msg.contains("提前结束"), "{err:?}");
    }

    #[test]
    fn reader_items_bounds_against_remaining_bytes() {
        let mut r = reader(&[0, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(r.u8().unwrap(), 0);
        assert_eq!(r.u8().unwrap(), 0);
        assert_eq!(r.items(8).unwrap(), 8, "正好等于剩余字节数");
        let err = r.items(9).unwrap_err();
        assert!(err.msg.contains("超过剩余字节数"), "{err:?}");
        assert_eq!(r.items(0).unwrap(), 0);

        let fresh = reader(&[1, 2]);
        assert_eq!(fresh.items(2).unwrap(), 2);
        assert!(fresh.items(3).is_err());
    }

    #[test]
    fn reader_bytes_reads_slice_and_rejects_overrun_and_overflow() {
        let mut r = reader(&[1, 2, 3, 4]);
        assert_eq!(r.bytes(3).unwrap(), &[1, 2, 3]);
        assert_eq!(r.bytes(0).unwrap(), &[]);
        let err = r.bytes(2).unwrap_err();
        assert!(err.msg.contains("提前结束"), "{err:?}");

        let empty: &'static [u8] = &[];
        let mut overflow = Reader {
            b: empty,
            p: usize::MAX,
        };
        let err = overflow.bytes(1).unwrap_err();
        assert!(err.msg.contains("长度溢出"), "{err:?}");
    }

    #[test]
    fn reader_str_decodes_utf8_and_rejects_bad_input() {
        let mut r = reader(&[3, 0, 0, 0, b'a', b'b', b'c', 0x7F]);
        assert_eq!(r.str().unwrap(), "abc");
        assert_eq!(r.u8().unwrap(), 0x7F, "str 应消费长度前缀 + 内容");

        assert_eq!(reader(&[0, 0, 0, 0]).str().unwrap(), "");
        assert_eq!(reader(&[2, 0, 0, 0, 0xC3, 0xA9]).str().unwrap(), "é");

        let err = reader(&[1, 0, 0, 0, 0xFF]).str().unwrap_err();
        assert!(err.msg.contains("UTF-8"), "{err:?}");
        let err = reader(&[5, 0, 0, 0, b'a']).str().unwrap_err();
        assert!(err.msg.contains("提前结束"), "{err:?}");
    }

    // ---------------- 对抗性 blob（真实字节序列，不用 mock） ----------------

    fn u32le(v: &mut Vec<u8>, n: u32) {
        v.extend_from_slice(&n.to_le_bytes());
    }

    fn str_le(v: &mut Vec<u8>, s: &str) {
        u32le(v, s.len() as u32);
        v.extend_from_slice(s.as_bytes());
    }

    /// El/Box 节点前缀：无 key、无 class、无 attr，随后由调用方写子节点数。
    fn el_box_prefix(v: &mut Vec<u8>) {
        v.push(0); // Node::El
        v.push(2); // NodeTag::Box
        v.push(0); // 无 key
        u32le(v, 0); // n_class
        u32le(v, 0); // n_attr
    }

    /// 包一层 ZYP1 外壳：1 个组件、body 只有给定的节点字节流。
    fn zyp1_wrap(body: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(MAGIC);
        u32le(&mut v, 1);
        str_le(&mut v, "c");
        u32le(&mut v, 0); // 组件参数数
        u32le(&mut v, 1); // 组件 body 节点数
        v.extend_from_slice(body);
        u32le(&mut v, 0); // 页数
        v
    }

    #[test]
    fn reader_items_enforces_hard_cap_even_when_remaining_bytes_suffice() {
        // 旧检查只看剩余字节：这里剩 MAX_ITEMS+1 字节，足以"撑得起"数量字段。
        let mut big = vec![0u8; MAX_ITEMS + 2];
        big[0] = 1;
        let mut r = reader(&big);
        assert_eq!(r.u8().unwrap(), 1);
        assert_eq!(
            r.items(MAX_ITEMS as u32).unwrap(),
            MAX_ITEMS,
            "上限本身合法"
        );
        let err = r.items((MAX_ITEMS + 1) as u32).unwrap_err();
        assert!(err.msg.contains("硬上限"), "{err:?}");
    }

    #[test]
    fn decode_rejects_u32_max_class_count_in_element() {
        let mut node = Vec::new();
        node.push(0); // El
        node.push(2); // Box
        node.push(0); // 无 key
        u32le(&mut node, u32::MAX); // n_class = 0xFFFFFFFF
        let err = decode(&zyp1_wrap(&node)).unwrap_err();
        assert!(err.msg.contains("超过硬上限"), "{err:?}");
    }

    #[test]
    fn decode_rejects_u32_max_attr_count_in_element() {
        let mut node = Vec::new();
        node.push(0); // El
        node.push(2); // Box
        node.push(0); // 无 key
        u32le(&mut node, 0); // n_class
        u32le(&mut node, u32::MAX); // n_attr = 0xFFFFFFFF
        let err = decode(&zyp1_wrap(&node)).unwrap_err();
        assert!(err.msg.contains("超过硬上限"), "{err:?}");
    }

    #[test]
    fn decode_rejects_u32_max_class_count_in_use() {
        let mut node = Vec::new();
        node.push(3); // Use
        str_le(&mut node, "c"); // 组件名
        node.push(0); // 无 key
        u32le(&mut node, u32::MAX); // n_class = 0xFFFFFFFF
        let err = decode(&zyp1_wrap(&node)).unwrap_err();
        assert!(err.msg.contains("超过硬上限"), "{err:?}");
    }

    #[test]
    fn decode_rejects_u32_max_arg_count_in_use() {
        let mut node = Vec::new();
        node.push(3); // Use
        str_le(&mut node, "c"); // 组件名
        node.push(0); // 无 key
        u32le(&mut node, 0); // n_class
        u32le(&mut node, u32::MAX); // n_arg = 0xFFFFFFFF
        let err = decode(&zyp1_wrap(&node)).unwrap_err();
        assert!(err.msg.contains("超过硬上限"), "{err:?}");
    }

    #[test]
    fn decode_rejects_node_nesting_deeper_than_max_depth() {
        let mut node = Vec::new();
        for _ in 0..(MAX_DEPTH + 16) {
            el_box_prefix(&mut node);
            u32le(&mut node, 1); // 恰好一个子节点，层层嵌套
        }
        node.push(4); // Slot 叶
        let err = decode(&zyp1_wrap(&node)).unwrap_err();
        assert!(err.msg.contains("节点嵌套深度超过上限"), "{err:?}");
    }

    #[test]
    fn decode_accepts_node_nesting_at_max_depth() {
        let mut node = Vec::new();
        for _ in 0..(MAX_DEPTH - 1) {
            el_box_prefix(&mut node);
            u32le(&mut node, 1);
        }
        node.push(4); // Slot 落在最后一个合法层（depth = MAX_DEPTH-1）
        let ui = decode(&zyp1_wrap(&node)).unwrap();

        let mut levels = 0u32;
        let mut cur = &ui.components[0].body;
        loop {
            levels += 1;
            match &cur[0] {
                Node::El(el) => cur = &el.children,
                Node::Slot => break,
                other => panic!("意外节点 {other:?}"),
            }
        }
        assert_eq!(levels, MAX_DEPTH, "恰好 MAX_DEPTH 层应成功解码");
    }

    #[test]
    fn decode_rejects_invalid_optional_expression_tag() {
        let mut node = Vec::new();
        node.push(0); // El
        node.push(2); // Box
        node.push(2); // 非法 opt_expr 标记：编码器只写 0/1
        u32le(&mut node, 0); // n_class
        u32le(&mut node, 0); // n_attr
        u32le(&mut node, 0); // n_child
        let err = decode(&zyp1_wrap(&node)).unwrap_err();
        assert!(err.msg.contains("非法可选项标记"), "{err:?}");
    }

    #[test]
    fn decode_rejects_invalid_optional_string_tag() {
        let mut node = Vec::new();
        node.push(2); // For
        str_le(&mut node, "i"); // var
        node.push(7); // 非法 opt_str 标记（index），读到这里即报错
        let err = decode(&zyp1_wrap(&node)).unwrap_err();
        assert!(err.msg.contains("非法可选项标记"), "{err:?}");
    }

    #[test]
    fn decode_accepts_optional_tags_zero_and_one() {
        let mut node = vec![
            0, // El
            2, // Box
            1, // opt_expr = Some
            0, // Expr::LitS
        ];
        str_le(&mut node, "k");
        u32le(&mut node, 0); // n_class
        u32le(&mut node, 0); // n_attr
        u32le(&mut node, 0); // n_child
        let ui = decode(&zyp1_wrap(&node)).unwrap();
        assert!(matches!(
            &ui.components[0].body[0],
            Node::El(el) if matches!(&el.key, Some(Expr::LitS("k")))
        ));
    }

    #[test]
    fn decode_rejects_expression_nesting_deeper_than_max_expr_depth() {
        let mut node = vec![
            0, // El
            2, // Box
            1, // 有 key 表达式
        ];
        node.extend(vec![7; (MAX_EXPR_DEPTH + 16) as usize]); // Expr::Not —— 层层嵌套
        node.push(2); // Expr::LitB
        node.push(0); // false
        u32le(&mut node, 0); // n_class
        u32le(&mut node, 0); // n_attr
        u32le(&mut node, 0); // n_child
        let err = decode(&zyp1_wrap(&node)).unwrap_err();
        assert!(err.msg.contains("表达式嵌套深度超过上限"), "{err:?}");
    }
}
