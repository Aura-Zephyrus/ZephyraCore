//! `StyleSheet` → ZST1 binary (WP-F, R1/R2). The mirror of
//! `zephyra_style::decode` — change one, change both, and keep the round-trip
//! tests in both crates green.
//!
//! Everything is little-endian and deterministic: the string table is filled
//! in first-use order while walking rules in sorted order, so the same IR
//! always produces the same bytes. `order` is carried verbatim; specificity is
//! recomputed by `StyleSheet::from_rules` on decode (single IR, single sort).
//!
//! A `Custom` value whose payload has no registered stable binary identity
//! (only the two closed enums `TextAlign`/`TextDirection` are registered, tags
//! 26/27) or an unregistered property name is a **hard error**: silently
//! dropping them would make release differ from dev. Renderer-pending ("🔴",
//! syntax-only) structured payloads are therefore intentionally left on the
//! runtime text path instead of being baked into ZST1.

use zephyra_core::id::NodeTag;
use zephyra_core::property::codec::{CodecError, StringTable, ValueWriter};
use zephyra_style::decode::{FLAG_HAS_INDEX, MAGIC, VERSION};
use zephyra_style::ir::{Combinator, Declaration, Selector, StyleRule, StyleSheet};
use zephyra_style::state::{Nth, StructuralState};

/// Encoder failure. The gallery build script turns this into a `panic!`, i.e.
/// a loud build failure, never a degraded runtime sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodeError {
    UnsupportedValue(String),
    UnknownProperty(String),
}

impl std::fmt::Display for EncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedValue(v) => write!(f, "ZST1 无法序列化 {v}"),
            Self::UnknownProperty(n) => write!(f, "ZST1 属性名 {n} 不在核心注册表"),
        }
    }
}

impl std::error::Error for EncodeError {}

impl From<CodecError> for EncodeError {
    fn from(e: CodecError) -> Self {
        Self::UnsupportedValue(e.to_string())
    }
}

#[derive(Default)]
struct Writer {
    out: Vec<u8>,
}

impl Writer {
    fn u8(&mut self, v: u8) {
        self.out.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.out.extend_from_slice(b);
    }
    fn str_index(&mut self, s: &str, strings: &StringTable) {
        let i = strings
            .strings()
            .iter()
            .position(|x| *x == s)
            .expect("string was interned in pass 1");
        self.u32(i as u32);
    }
}

/// Encode a sheet into a versioned ZST1 blob.
pub fn encode(sheet: &StyleSheet) -> Result<Vec<u8>, EncodeError> {
    let rules = sheet.rules();

    // Pass 1: fill the deterministic string table. Value interning happens via
    // a scratch `ValueWriter`, which is also where unsupported values are
    // rejected — before any output byte is produced.
    let mut strings = StringTable::new();
    let mut scratch = ValueWriter::new();
    for rule in rules {
        intern_selector(&mut strings, &rule.selector);
        for (_, sel) in &rule.chain {
            intern_selector(&mut strings, sel);
        }
        for decl in &rule.declarations {
            let key = zephyra_core::props::by_name(decl.key.name())
                .ok_or_else(|| EncodeError::UnknownProperty(decl.key.name().to_string()))?;
            if !std::ptr::eq(key, decl.key) {
                return Err(EncodeError::UnknownProperty(decl.key.name().to_string()));
            }
            strings.intern(decl.key.name());
            scratch.value(&decl.value, &mut strings)?;
        }
    }
    for key in &sheet.capabilities().properties {
        strings.intern(key.name());
    }

    let mut w = Writer::default();
    w.bytes(MAGIC);
    w.u32(VERSION);
    w.u32(FLAG_HAS_INDEX);
    w.u32(strings.strings().len() as u32);
    for s in strings.strings() {
        w.u32(s.len() as u32);
        w.bytes(s.as_bytes());
    }

    // Pass 2: rule metadata + one contiguous declaration pool. Offsets are
    // patched after the pool base is known (it depends on the total metadata
    // size, which is unknown until every rule has been emitted).
    w.u32(rules.len() as u32);
    let mut pool: Vec<u8> = Vec::new();
    let mut ranges: Vec<(usize, usize, usize)> = Vec::with_capacity(rules.len()); // (field_pos, off, len)
    for rule in rules {
        w.u32(rule.order());
        w.u8(tag_code(rule.selector.tag));
        w.u32(rule.selector.names.len() as u32);
        for name in &rule.selector.names {
            w.str_index(name, &strings);
        }
        w.u16(rule.require.bits());
        w.u16(rule.exclude.bits());
        w.u32(rule.structural.len() as u32);
        for st in &rule.structural {
            write_structural(&mut w, st);
        }
        w.u32(rule.chain.len() as u32);
        for (combinator, sel) in &rule.chain {
            w.u8(match combinator {
                Combinator::Descendant => 0,
                Combinator::Child => 1,
            });
            write_selector(&mut w, sel, &strings);
        }

        let mut dw = ValueWriter::new();
        dw.u32(rule.declarations.len() as u32);
        for decl in &rule.declarations {
            write_decl(&mut dw, decl, &mut strings)?;
        }
        let len = dw.out.len();
        let field_pos = w.out.len();
        w.u32(0); // patched below
        w.u32(len as u32);
        ranges.push((field_pos, 0, len));
        pool.extend_from_slice(&dw.out);
    }

    let pool_base = w.out.len() + 4; // +4 for the pool length prefix
    let mut cursor = pool_base;
    for &(field_pos, _, len) in &ranges {
        w.out[field_pos..field_pos + 4].copy_from_slice(&(cursor as u32).to_le_bytes());
        cursor += len;
    }
    w.u32(pool.len() as u32);
    w.bytes(&pool);

    write_index(&mut w, &strings, rules);
    write_caps(&mut w, &strings, sheet);
    Ok(w.out)
}

fn write_decl(
    w: &mut ValueWriter,
    decl: &Declaration,
    strings: &mut StringTable,
) -> Result<(), EncodeError> {
    let i = strings
        .strings()
        .iter()
        .position(|x| *x == decl.key.name())
        .expect("interned in pass 1");
    w.u32(i as u32);
    w.value(&decl.value, strings)?;
    Ok(())
}

fn intern_selector(strings: &mut StringTable, sel: &Selector) {
    for name in &sel.names {
        strings.intern(name);
    }
}

fn write_selector(w: &mut Writer, sel: &Selector, strings: &StringTable) {
    w.u8(tag_code(sel.tag));
    w.u32(sel.names.len() as u32);
    for name in &sel.names {
        w.str_index(name, strings);
    }
}

fn tag_code(tag: Option<NodeTag>) -> u8 {
    match tag {
        None => 0,
        Some(NodeTag::Text) => 1,
        Some(NodeTag::Image) => 2,
        Some(NodeTag::Box) => 3,
        Some(NodeTag::Control) => 4,
    }
}

fn write_structural(w: &mut Writer, st: &StructuralState) {
    match st {
        StructuralState::FirstChild => w.u8(0),
        StructuralState::LastChild => w.u8(1),
        StructuralState::OnlyChild => w.u8(2),
        StructuralState::NthChild(n) => {
            w.u8(3);
            write_nth(w, n);
        }
        StructuralState::NthLastChild(n) => {
            w.u8(4);
            write_nth(w, n);
        }
    }
}

fn write_nth(w: &mut Writer, n: &Nth) {
    match n {
        Nth::Odd => w.u8(0),
        Nth::Even => w.u8(1),
        Nth::Index(i) => {
            w.u8(2);
            w.u32(*i);
        }
        Nth::AnPlusB(a, b) => {
            w.u8(3);
            w.u32(*a as u32);
            w.u32(*b as u32);
        }
    }
}

fn write_index(w: &mut Writer, strings: &StringTable, rules: &[StyleRule]) {
    // (tag, name) postings, sorted by (tag code, name bytes).
    let mut tag_name: Vec<(u8, &'static str, Vec<u32>)> = Vec::new();
    for (i, rule) in rules.iter().enumerate() {
        if let Some(tag) = rule.selector.tag {
            for name in &rule.selector.names {
                let code = tag_code(Some(tag));
                if let Some(entry) = tag_name
                    .iter_mut()
                    .find(|(t, n, _)| *t == code && n == name)
                {
                    entry.2.push(i as u32);
                } else {
                    tag_name.push((code, name, vec![i as u32]));
                }
            }
        }
    }
    tag_name.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    w.u32(tag_name.len() as u32);
    for (t, n, posts) in tag_name {
        w.u8(t);
        w.str_index(n, strings);
        write_posts(w, &posts);
    }

    let mut by_name: Vec<(&'static str, Vec<u32>)> = Vec::new();
    for (i, rule) in rules.iter().enumerate() {
        if rule.selector.tag.is_none() {
            for name in &rule.selector.names {
                if let Some(entry) = by_name.iter_mut().find(|(n, _)| n == name) {
                    entry.1.push(i as u32);
                } else {
                    by_name.push((name, vec![i as u32]));
                }
            }
        }
    }
    by_name.sort_by_key(|(n, _)| *n);
    w.u32(by_name.len() as u32);
    for (name, posts) in by_name {
        w.str_index(name, strings);
        write_posts(w, &posts);
    }

    let mut by_tag: Vec<(u8, Vec<u32>)> = Vec::new();
    for (i, rule) in rules.iter().enumerate() {
        if let Some(tag) = rule.selector.tag {
            if rule.selector.names.is_empty() {
                let code = tag_code(Some(tag));
                if let Some(entry) = by_tag.iter_mut().find(|(t, _)| *t == code) {
                    entry.1.push(i as u32);
                } else {
                    by_tag.push((code, vec![i as u32]));
                }
            }
        }
    }
    by_tag.sort_by_key(|(t, _)| *t);
    w.u32(by_tag.len() as u32);
    for (t, posts) in by_tag {
        w.u8(t);
        write_posts(w, &posts);
    }

    let any: Vec<u32> = rules
        .iter()
        .enumerate()
        .filter(|(_, r)| r.selector.tag.is_none() && r.selector.names.is_empty())
        .map(|(i, _)| i as u32)
        .collect();
    write_posts(w, &any);
}

fn write_posts(w: &mut Writer, posts: &[u32]) {
    w.u32(posts.len() as u32);
    for i in posts {
        w.u32(*i);
    }
}

fn write_caps(w: &mut Writer, strings: &StringTable, sheet: &StyleSheet) {
    let caps = sheet.capabilities();
    w.u8(caps.tags);
    w.u16(caps.states.bits());
    w.u8(u8::from(caps.structural));
    w.u8(u8::from(caps.chains));
    w.u8(u8::from(caps.names));
    w.u32(caps.properties.len() as u32);
    for key in &caps.properties {
        w.str_index(key.name(), strings);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zephyra_core::core::Color;
    use zephyra_core::property::PropertyValue;
    use zephyra_core::props;

    fn rule(name: &'static str, value: PropertyValue, order: u32) -> StyleRule {
        StyleRule::new(
            Selector::named(name),
            vec![Declaration {
                key: &props::BACKGROUND,
                value,
            }],
            order,
        )
    }

    #[test]
    fn zst1_roundtrip_preserves_debug_and_order() {
        let sheet = StyleSheet::from_rules(vec![
            rule("a", PropertyValue::color(Color::rgb(1.0, 0.0, 0.0)), 0),
            rule("b", PropertyValue::float(12.0), 1),
        ]);
        let bytes = encode(&sheet).expect("encode");
        assert!(bytes.starts_with(MAGIC));
        let decoded = zephyra_style::decode::decode(&bytes).expect("decode");
        assert_eq!(format!("{sheet:?}"), format!("{decoded:?}"));
        assert!(decoded.has_lazy_rules());
        for (i, r) in decoded.rules().iter().enumerate() {
            assert_eq!(r.order(), sheet.rules()[i].order());
            assert_eq!(
                format!("{:?}", decoded.lazy_decls(i).unwrap()),
                format!("{:?}", r.declarations)
            );
        }
    }

    #[test]
    fn custom_value_is_rejected() {
        let sheet = StyleSheet::from_rules(vec![rule("a", PropertyValue::custom(1u32), 0)]);
        assert!(encode(&sheet).is_err());
    }

    #[test]
    fn corrupted_bytes_return_err() {
        let sheet = StyleSheet::from_rules(vec![rule("a", PropertyValue::float(1.0), 0)]);
        let bytes = encode(&sheet).unwrap();
        for cut in 0..bytes.len() {
            assert!(zephyra_style::decode::decode(&bytes[..cut]).is_err());
        }
    }

    #[test]
    fn zst1_roundtrip_on_3k_10k_30k_fixtures() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../zephyra-perf/fixtures/lazy_cache");
        for (name, count) in [
            ("style_3000.zstyle", 3000usize),
            ("style_10000.zstyle", 10_000),
            ("style_30000.zstyle", 30_000),
        ] {
            let text = std::fs::read_to_string(dir.join(name)).expect(name);
            let parsed = crate::parse(name, &text);
            assert!(
                parsed.errors.is_empty(),
                "{name}: {:?}",
                parsed.errors.first()
            );
            let sheet = parsed.sheet;
            assert_eq!(sheet.rules().len(), count, "{name} rule count");
            let bytes = encode(&sheet).unwrap_or_else(|e| panic!("{name} encode: {e}"));
            let decoded = zephyra_style::decode::decode(&bytes)
                .unwrap_or_else(|e| panic!("{name} decode: {e}"));
            assert_eq!(
                format!("{sheet:?}"),
                format!("{decoded:?}"),
                "{name} Debug parity"
            );
            assert_eq!(decoded.rules().len(), count);
            for i in 0..count {
                assert_eq!(
                    format!("{:?}", decoded.lazy_decls(i).unwrap()),
                    format!("{:?}", sheet.rules()[i].declarations),
                    "{name} rule {i} lazy declarations"
                );
            }
            println!(
                "[WP-F] {name}: {count} rules, ZST1 {} bytes, lazy==full",
                bytes.len()
            );
        }
    }

    #[test]
    fn zst1_roundtrip_across_all_serializable_gallery_sheets() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../");
        let controls = root.join("ZephyraUI/ZephyraUI/styles");
        let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(&controls)
            .expect("controls dir")
            .map(|e| e.expect("entry").path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("zstyle"))
            .collect();
        paths.sort();
        paths.push(root.join("zephyra-gallery/frontend/shell.zstyle"));
        paths.push(root.join("zephyra-gallery/frontend/pages.zstyle"));
        paths.push(root.join("zephyra-gallery/frontend/formats/style.zstyle"));
        assert!(paths.len() >= 192, "gallery must own at least 192 sheets");

        let mut encoded = 0usize;
        // (path, encoder error) for the intentionally non-serializable sheets.
        let mut skipped: Vec<(String, String)> = Vec::new();
        for path in &paths {
            let name = path.file_stem().unwrap().to_string_lossy();
            let text = std::fs::read_to_string(path).expect("sheet text");
            let parsed = crate::parse(&name, &text);
            assert!(
                parsed.errors.is_empty(),
                "{}: {:?}",
                path.display(),
                parsed.errors.first()
            );
            match encode(&parsed.sheet) {
                Ok(bytes) => {
                    let decoded = zephyra_style::decode::decode(&bytes)
                        .unwrap_or_else(|e| panic!("{} decode: {e}", path.display()));
                    assert_eq!(
                        format!("{:?}", parsed.sheet),
                        format!("{decoded:?}"),
                        "{} Debug parity",
                        path.display()
                    );
                    encoded += 1;
                }
                // Structured `Custom` payloads of renderer-pending ("🔴",
                // syntax-only) values live in the compiler crate and have no
                // stable ZST1 binary identity: the core codec only registers
                // TextAlign/TextDirection (tags 26/27). The gallery release
                // build deliberately skips the artifact for these sheets and
                // keeps the runtime text path, so release == dev. Report the
                // skip explicitly — never silently drop a rule.
                Err(e) => skipped.push((path.display().to_string(), e.to_string())),
            }
        }
        println!(
            "[WP-F] gallery sheets: {encoded} ZST1 roundtrips, {} intentional skip(s) (unregistered Custom payloads): {}",
            skipped.len(),
            skipped
                .iter()
                .map(|(p, e)| format!("{p} ({e})"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        // Exact contract of the current 195-sheet fixture set: 192 control
        // sheets + 3 gallery sheets = 195. Exactly one sheet is intentionally
        // non-serializable: zephyra-gallery/frontend/formats/style.zstyle uses
        // renderer-pending Custom values (FontStyle, TextTransform, TextStroke)
        // with no stable ZST1 identity and stays on the runtime text path.
        assert_eq!(
            encoded, 194,
            "expected 194/195 serializable gallery sheets, got {encoded}/195"
        );
        assert_eq!(
            skipped.len(),
            1,
            "expected exactly 1 intentional Custom-payload skip, got {:?}",
            skipped
        );
        assert!(
            std::path::Path::new(&skipped[0].0).ends_with("formats/style.zstyle"),
            "unexpected skipped sheet: {} ({})",
            skipped[0].0,
            skipped[0].1
        );
    }
}
