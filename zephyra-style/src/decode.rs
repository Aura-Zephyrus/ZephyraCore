//! ZST1 binary → [`StyleSheet`] (WP-F, R1/R2).
//!
//! # Format (the mirror of `zstyle_compile::encode`)
//!
//! ```text
//! magic     "ZST1"
//! u32       version = 1
//! u32       flags (bit0 = precomputed index / R2 lazy declarations)
//! u32       n_strings × (u32 byte-len + UTF-8)      -- deterministic string table
//! u32       n_rules
//!   per rule: u32 order; u8 tag code (0 none, 1 Text, 2 Image, 3 Box, 4 Control)
//!             u32 n_names × u32 string index
//!             u16 require bits; u16 exclude bits
//!             u32 n_structural × (u8 kind [+ nth payload])
//!             u32 n_chain × (u8 combinator + selector)
//!             u32 decl_offset; u32 decl_length        -- into the declaration pool
//! u32       decl_pool_len; decl_pool bytes
//!             each decl blob: u32 n × (u32 key-name index + PropertyValue codec)
//! u32       n_(tag,name) × (u8 tag + u32 name + u32 n × u32 rule index)
//! u32       n_name       × (u32 name + u32 n × u32 rule index)
//! u32       n_tag        × (u8 tag + u32 n × u32 rule index)
//! u32       n_any        × u32 rule index
//! u8        caps.tags; u16 caps.states; u8 structural; u8 chains; u8 names
//! u32       n_props × u32 key-name index
//! ```
//!
//! The decoded sheet is the **same IR** as the text path: `StyleSheet::from_rules`
//! re-applies the single sort/drop-empty implementation and recomputes
//! specificity, so `Debug` (which prints only rules) is byte-identical to the
//! dev oracle. The precomputed index in the blob is validated against the one
//! `from_rules` derives; on any mismatch decoding returns `Err`.

use zephyra_core::id::NodeTag;
use zephyra_core::property::codec::{CodecError, StringTable, ValueReader};
use zephyra_core::property::PropertyValue;

use crate::ir::{Combinator, Declaration, LazyRuleBlob, Selector, StyleRule, StyleSheet};
use crate::state::{Nth, StateFlags, StructuralState};

/// ZST1 magic.
pub const MAGIC: &[u8; 4] = b"ZST1";
/// Only supported format version.
pub const VERSION: u32 = 1;
/// flags bit0: precomputed rule index + lazy declaration pool.
pub const FLAG_HAS_INDEX: u32 = 1;

/// All reader failures are `Err`; no input can panic this decoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    BadMagic,
    UnsupportedVersion(u32),
    MissingIndex,
    Codec(CodecError),
    /// Unknown tag/combinator/selector payload code.
    BadCode(&'static str, u8),
    /// String or property name not in the registry.
    UnknownName(String),
    /// Rule offset/length outside the declaration pool.
    BadDeclRange,
    /// Encoded index disagrees with the IR-derived index.
    IndexMismatch(&'static str),
    /// Capability summary disagrees with the IR-derived summary.
    CapMismatch,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadMagic => write!(f, "不是 ZST1 工件"),
            Self::UnsupportedVersion(v) => write!(f, "不支持的 ZST1 版本 {v}"),
            Self::MissingIndex => write!(f, "ZST1 工件缺少预计算索引标志"),
            Self::Codec(e) => write!(f, "ZST1 值解码失败: {e}"),
            Self::BadCode(what, c) => write!(f, "非法 {what} 代码 {c}"),
            Self::UnknownName(n) => write!(f, "未知属性名 {n}"),
            Self::BadDeclRange => write!(f, "声明块偏移越界"),
            Self::IndexMismatch(g) => write!(f, "预计算索引({g})与 IR 派生索引不一致"),
            Self::CapMismatch => write!(f, "能力摘要与 IR 派生摘要不一致"),
        }
    }
}

impl std::error::Error for DecodeError {}

impl From<CodecError> for DecodeError {
    fn from(e: CodecError) -> Self {
        Self::Codec(e)
    }
}

/// True when `bytes` starts with the ZST1 magic.
pub fn is_zst1(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

/// Decode a ZST1 blob into the single `StyleSheet` IR.
pub fn decode(bytes: &[u8]) -> Result<StyleSheet, DecodeError> {
    // Phase 1: header + string table. No values are read here, so a temporary
    // empty interner is enough (it is a local, not a `static`, because building
    // a HashMap is not a const operation).
    let empty = StringTable::new();
    let mut header = ValueReader::new(bytes, &empty);
    if header.take(4)? != MAGIC {
        return Err(DecodeError::BadMagic);
    }
    let version = header.u32()?;
    if version != VERSION {
        return Err(DecodeError::UnsupportedVersion(version));
    }
    let flags = header.u32()?;
    if flags & FLAG_HAS_INDEX == 0 {
        return Err(DecodeError::MissingIndex);
    }
    let n_strings = header.u32()?;
    let mut leaked = Vec::with_capacity((n_strings as usize).min(1 << 16));
    for _ in 0..n_strings {
        let len = header.u32()? as usize;
        let raw = header.take(len)?;
        let s = std::str::from_utf8(raw).map_err(|_| CodecError::Unsupported("invalid UTF-8"))?;
        let leaked_str: &'static str = Box::leak(s.to_string().into_boxed_str());
        leaked.push(leaked_str);
    }
    let strings = StringTable::from_strings(leaked);

    // Phase 2: continue at the exact byte reached above, now with the real
    // interner. `r.pos` is preserved verbatim — no re-parsing of the header.
    let mut r = ValueReader::new(bytes, &strings);
    r.pos = header.pos;
    let n_rules = r.u32()?;
    let mut rules = Vec::with_capacity((n_rules as usize).min(1 << 16));
    let mut ranges = Vec::with_capacity(rules.capacity());
    for _ in 0..n_rules {
        let order = r.u32()?;
        let selector = read_selector(&mut r)?;
        let require = StateFlags::from_bits_truncate(r.u16()?);
        let exclude = StateFlags::from_bits_truncate(r.u16()?);
        let n_struct = r.u32()?;
        let mut structural = Vec::with_capacity((n_struct as usize).min(1024));
        for _ in 0..n_struct {
            structural.push(read_structural(&mut r)?);
        }
        let n_chain = r.u32()?;
        let mut chain = Vec::with_capacity((n_chain as usize).min(1024));
        for _ in 0..n_chain {
            let combinator = match r.u8()? {
                0 => Combinator::Descendant,
                1 => Combinator::Child,
                t => return Err(DecodeError::BadCode("Combinator", t)),
            };
            chain.push((combinator, read_selector(&mut r)?));
        }
        let off = r.u32()? as usize;
        let len = r.u32()? as usize;
        ranges.push((off, len));

        // Fully decode now so any corrupt byte is an `Err` at load time; the
        // lazy store decodes the same ranges again on first match.
        let decls = read_decls(bytes, &strings, off, len)?;
        rules.push(
            StyleRule::new(selector, decls, order)
                .with_extended(require, exclude, structural, chain),
        );
    }

    let pool_len = r.u32()? as usize;
    let pool = r.take(pool_len)?;
    if pool.len() != pool_len {
        return Err(DecodeError::BadDeclRange);
    }
    // Pool bytes follow the rule table; declaration ranges are absolute blob
    // offsets, so rebuild them against the pool base for the lazy store.
    let pool_base = bytes.len() - r.remaining() - pool_len;
    let ranges: Vec<(usize, usize)> = ranges
        .into_iter()
        .map(|(off, len)| {
            let rel = off
                .checked_sub(pool_base)
                .ok_or(DecodeError::BadDeclRange)?;
            if rel.checked_add(len).is_none_or(|end| end > pool_len) {
                return Err(DecodeError::BadDeclRange);
            }
            Ok((rel, len))
        })
        .collect::<Result<_, _>>()?;

    read_and_verify_index(&mut r, &strings, &rules)?;
    read_and_verify_caps(&mut r, &strings, &rules)?;

    // `from_rules` drops empty rules and reorders by (specificity, order), so
    // the blob-order ranges must be permuted into final rule order before they
    // reach the lazy store. `apply` calls `lazy_decls(i)` with the **sorted**
    // index; feeding it unpermuted ranges silently attaches one rule's
    // declarations to another. Dropped rules never appear in `rule_map`, so
    // their ranges are removed at the same time.
    let (sheet, rule_map) = StyleSheet::from_rules_with_map(rules);
    let ranges: Vec<(usize, usize)> = rule_map.into_iter().map(|src| ranges[src]).collect();
    let lazy = LazyRuleBlob::new(pool.to_vec(), strings, ranges);
    Ok(sheet.with_lazy(lazy))
}

fn read_selector(r: &mut ValueReader<'_>) -> Result<Selector, DecodeError> {
    let tag = match r.u8()? {
        0 => None,
        1 => Some(NodeTag::Text),
        2 => Some(NodeTag::Image),
        3 => Some(NodeTag::Box),
        4 => Some(NodeTag::Control),
        t => return Err(DecodeError::BadCode("NodeTag", t)),
    };
    let n = r.u32()?;
    let mut names = Vec::with_capacity((n as usize).min(4096));
    for _ in 0..n {
        names.push(r.string()?);
    }
    Ok(Selector { tag, names })
}

fn read_structural(r: &mut ValueReader<'_>) -> Result<StructuralState, DecodeError> {
    Ok(match r.u8()? {
        0 => StructuralState::FirstChild,
        1 => StructuralState::LastChild,
        2 => StructuralState::OnlyChild,
        3 => StructuralState::NthChild(read_nth(r)?),
        4 => StructuralState::NthLastChild(read_nth(r)?),
        t => return Err(DecodeError::BadCode("StructuralState", t)),
    })
}

fn read_nth(r: &mut ValueReader<'_>) -> Result<Nth, DecodeError> {
    Ok(match r.u8()? {
        0 => Nth::Odd,
        1 => Nth::Even,
        2 => Nth::Index(r.u32()?),
        3 => Nth::AnPlusB(r.i32()?, r.i32()?),
        t => return Err(DecodeError::BadCode("Nth", t)),
    })
}

fn read_decls(
    blob: &[u8],
    strings: &StringTable,
    off: usize,
    len: usize,
) -> Result<Vec<Declaration>, DecodeError> {
    let end = off.checked_add(len).ok_or(DecodeError::BadDeclRange)?;
    let slice = blob.get(off..end).ok_or(DecodeError::BadDeclRange)?;
    let mut r = ValueReader::new(slice, strings);
    let n = r.u32()?;
    let mut out = Vec::with_capacity((n as usize).min(4096));
    for _ in 0..n {
        let name = r.string()?;
        let key = zephyra_core::props::by_name(name)
            .ok_or_else(|| DecodeError::UnknownName(name.to_string()))?;
        let value: PropertyValue = r.value()?;
        out.push(Declaration { key, value });
    }
    if r.remaining() != 0 {
        return Err(DecodeError::BadDeclRange);
    }
    Ok(out)
}

fn read_postings(r: &mut ValueReader<'_>) -> Result<Vec<u32>, DecodeError> {
    let n = r.u32()?;
    let mut out = Vec::with_capacity((n as usize).min(1 << 16));
    for _ in 0..n {
        out.push(r.u32()?);
    }
    Ok(out)
}

fn read_and_verify_index(
    r: &mut ValueReader<'_>,
    strings: &StringTable,
    rules: &[StyleRule],
) -> Result<(), DecodeError> {
    let n = r.u32()?;
    for _ in 0..n {
        let tag = tag_from(r.u8()?)?;
        let name = r.string()?;
        let got = read_postings(r)?;
        let want = rules
            .iter()
            .enumerate()
            // RuleIndex pushes one posting per required name occurrence;
            // duplicates are harmless (candidates() dedups) but must be
            // reproduced exactly for byte-level index parity.
            .flat_map(|(i, rule)| {
                let n_occ = rule.selector.names.iter().filter(|n| **n == name).count();
                std::iter::repeat_n(
                    i as u32,
                    if rule.selector.tag == Some(tag) {
                        n_occ
                    } else {
                        0
                    },
                )
            })
            .collect::<Vec<_>>();
        if got != want {
            return Err(DecodeError::IndexMismatch("tag_name"));
        }
        let _ = strings;
    }
    let n = r.u32()?;
    for _ in 0..n {
        let name = r.string()?;
        let got = read_postings(r)?;
        let want = rules
            .iter()
            .enumerate()
            .flat_map(|(i, rule)| {
                let n_occ = rule.selector.names.iter().filter(|n| **n == name).count();
                std::iter::repeat_n(
                    i as u32,
                    if rule.selector.tag.is_none() {
                        n_occ
                    } else {
                        0
                    },
                )
            })
            .collect::<Vec<_>>();
        if got != want {
            return Err(DecodeError::IndexMismatch("name"));
        }
    }
    let n = r.u32()?;
    for _ in 0..n {
        let tag = tag_from(r.u8()?)?;
        let got = read_postings(r)?;
        let want = rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| rule.selector.tag == Some(tag) && rule.selector.names.is_empty())
            .map(|(i, _)| i as u32)
            .collect::<Vec<_>>();
        if got != want {
            return Err(DecodeError::IndexMismatch("tag"));
        }
    }
    let got_any = read_postings(r)?;
    let want_any = rules
        .iter()
        .enumerate()
        .filter(|(_, rule)| rule.selector.tag.is_none() && rule.selector.names.is_empty())
        .map(|(i, _)| i as u32)
        .collect::<Vec<_>>();
    if got_any != want_any {
        return Err(DecodeError::IndexMismatch("any"));
    }
    Ok(())
}

fn tag_from(code: u8) -> Result<NodeTag, DecodeError> {
    // Postings use the same 1..=4 tag codes as rule selectors (0 = wildcard).
    Ok(match code {
        1 => NodeTag::Text,
        2 => NodeTag::Image,
        3 => NodeTag::Box,
        4 => NodeTag::Control,
        t => return Err(DecodeError::BadCode("NodeTag", t)),
    })
}

fn read_and_verify_caps(
    r: &mut ValueReader<'_>,
    strings: &StringTable,
    rules: &[StyleRule],
) -> Result<(), DecodeError> {
    let tags = r.u8()?;
    let states = StateFlags::from_bits_truncate(r.u16()?);
    let structural = r.u8()? != 0;
    let chains = r.u8()? != 0;
    let names = r.u8()? != 0;
    let mut want_tags = 0u8;
    let mut want_states = StateFlags::EMPTY;
    let mut want_structural = false;
    let mut want_chains = false;
    let mut want_names = false;
    for rule in rules {
        if let Some(tag) = rule.selector.tag {
            want_tags |= 1u8 << (tag as u8);
        }
        want_names |= !rule.selector.names.is_empty();
        want_states = want_states.union(rule.require).union(rule.exclude);
        want_structural |= !rule.structural.is_empty();
        want_chains |= !rule.chain.is_empty();
    }
    if tags != want_tags
        || states != want_states
        || structural != want_structural
        || chains != want_chains
        || names != want_names
    {
        return Err(DecodeError::CapMismatch);
    }
    let n = r.u32()?;
    let mut props = Vec::with_capacity((n as usize).min(4096));
    for _ in 0..n {
        let name = r.string()?;
        let key = zephyra_core::props::by_name(name)
            .ok_or_else(|| DecodeError::UnknownName(name.to_string()))?;
        props.push(key as *const _ as usize);
    }
    let _ = strings;
    let mut want_props: Vec<usize> = rules
        .iter()
        .flat_map(|rule| rule.declarations.iter().map(|d| d.key as *const _ as usize))
        .collect();
    want_props.sort_unstable();
    want_props.dedup();
    if props != want_props {
        return Err(DecodeError::CapMismatch);
    }
    Ok(())
}
