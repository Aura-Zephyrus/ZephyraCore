//! ZST1 lazy-range regression tests (ZST1-B4).
//!
//! The decoder used to hand `LazyRuleBlob` one declaration range per rule in
//! **blob order**, while `StyleSheet::from_rules` drops empty rules and sorts
//! by `(specificity, order)`. `apply` then called `lazy_decls(i)` with the
//! **sorted** index, so after a reorder a rule received another rule's bytes.
//!
//! `zstyle_compile::encode` always serializes an already-sorted sheet, so it
//! cannot produce the bad order. These tests build small valid ZST1 blobs by
//! hand (only public, already-present APIs) to force blob order != sheet order.

use std::collections::HashMap;

use zephyra_core::core::Color;
use zephyra_core::id::NodeTag;
use zephyra_core::property::codec::{StringTable, ValueWriter};
use zephyra_core::property::{PropertyKey, PropertyValue};
use zephyra_core::props;
use zephyra_style::decode::{decode, FLAG_HAS_INDEX, MAGIC, VERSION};
use zephyra_style::ir::{Declaration, StyleSheet};

struct BlobRule {
    order: u32,
    tag: Option<NodeTag>,
    names: &'static [&'static str],
    decls: Vec<(&'static PropertyKey, PropertyValue)>,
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

fn str_index(s: &str, strings: &StringTable) -> u32 {
    strings
        .strings()
        .iter()
        .position(|x| *x == s)
        .expect("string must be interned") as u32
}

fn write_posts(out: &mut Vec<u8>, posts: &[u32]) {
    out.extend_from_slice(&(posts.len() as u32).to_le_bytes());
    for i in posts {
        out.extend_from_slice(&i.to_le_bytes());
    }
}

/// Mirror of `zstyle_compile::encode`, but writes rules **as given** instead of
/// pre-sorting. The index/caps sections are derived from those same blob-order
/// rules (including empty ones), which is exactly what `decode` validates.
fn build_blob(rules: &[BlobRule]) -> Vec<u8> {
    let mut strings = StringTable::new();
    let mut scratch = ValueWriter::new();
    for r in rules {
        for &name in r.names {
            strings.intern(name);
        }
        for (key, value) in &r.decls {
            strings.intern(key.name());
            scratch.value(value, &mut strings).expect("intern value");
        }
    }

    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&FLAG_HAS_INDEX.to_le_bytes());
    out.extend_from_slice(&(strings.strings().len() as u32).to_le_bytes());
    for s in strings.strings() {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    out.extend_from_slice(&(rules.len() as u32).to_le_bytes());

    let mut pool = Vec::new();
    let mut range_fields: Vec<(usize, usize)> = Vec::new(); // (offset-field pos, len)
    for r in rules {
        out.extend_from_slice(&r.order.to_le_bytes());
        out.push(tag_code(r.tag));
        out.extend_from_slice(&(r.names.len() as u32).to_le_bytes());
        for &name in r.names {
            out.extend_from_slice(&str_index(name, &strings).to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes()); // require
        out.extend_from_slice(&0u16.to_le_bytes()); // exclude
        out.extend_from_slice(&0u32.to_le_bytes()); // no structural states
        out.extend_from_slice(&0u32.to_le_bytes()); // no combinator chain

        let mut dw = ValueWriter::new();
        dw.u32(r.decls.len() as u32);
        for (key, value) in &r.decls {
            dw.u32(str_index(key.name(), &strings));
            dw.value(value, &mut strings).expect("write value");
        }
        let len = dw.out.len();
        let field_pos = out.len();
        out.extend_from_slice(&0u32.to_le_bytes()); // patched to absolute offset
        out.extend_from_slice(&(len as u32).to_le_bytes());
        range_fields.push((field_pos, len));
        pool.extend_from_slice(&dw.out);
    }
    let pool_base = out.len() + 4; // +4 for the pool length prefix below
    let mut cursor = pool_base;
    for &(field_pos, len) in &range_fields {
        out[field_pos..field_pos + 4].copy_from_slice(&(cursor as u32).to_le_bytes());
        cursor += len;
    }
    out.extend_from_slice(&(pool.len() as u32).to_le_bytes());
    out.extend_from_slice(&pool);

    // Precomputed index, in blob order (decode validates it before from_rules).
    let mut tag_name: HashMap<(u8, &'static str), Vec<u32>> = HashMap::new();
    let mut by_name: HashMap<&'static str, Vec<u32>> = HashMap::new();
    let mut by_tag: HashMap<u8, Vec<u32>> = HashMap::new();
    let mut any: Vec<u32> = Vec::new();
    for (i, r) in rules.iter().enumerate() {
        let i = i as u32;
        match r.tag {
            Some(tag) if r.names.is_empty() => {
                by_tag.entry(tag_code(Some(tag))).or_default().push(i);
            }
            Some(tag) => {
                for &name in r.names {
                    tag_name
                        .entry((tag_code(Some(tag)), name))
                        .or_default()
                        .push(i);
                }
            }
            None if r.names.is_empty() => any.push(i),
            None => {
                for &name in r.names {
                    by_name.entry(name).or_default().push(i);
                }
            }
        }
    }
    let mut tag_name: Vec<_> = tag_name.into_iter().collect();
    tag_name.sort_by_key(|((t, n), _)| (*t, *n));
    out.extend_from_slice(&(tag_name.len() as u32).to_le_bytes());
    for ((t, n), posts) in tag_name {
        out.push(t);
        out.extend_from_slice(&str_index(n, &strings).to_le_bytes());
        write_posts(&mut out, &posts);
    }
    let mut by_name: Vec<_> = by_name.into_iter().collect();
    by_name.sort_by_key(|(n, _)| *n);
    out.extend_from_slice(&(by_name.len() as u32).to_le_bytes());
    for (n, posts) in by_name {
        out.extend_from_slice(&str_index(n, &strings).to_le_bytes());
        write_posts(&mut out, &posts);
    }
    let mut by_tag: Vec<_> = by_tag.into_iter().collect();
    by_tag.sort_by_key(|(t, _)| *t);
    out.extend_from_slice(&(by_tag.len() as u32).to_le_bytes());
    for (t, posts) in by_tag {
        out.push(t);
        write_posts(&mut out, &posts);
    }
    write_posts(&mut out, &any);

    // Capabilities derived from the same blob-order rules.
    let mut tags = 0u8;
    let mut has_names = false;
    let mut props_seen: Vec<&'static PropertyKey> = Vec::new();
    for r in rules {
        if let Some(tag) = r.tag {
            tags |= 1u8 << (tag as u8);
        }
        has_names |= !r.names.is_empty();
        for (key, _) in &r.decls {
            props_seen.push(*key);
        }
    }
    props_seen.sort_by_key(|k| *k as *const PropertyKey as usize);
    props_seen.dedup_by_key(|k| *k as *const PropertyKey as usize);
    out.push(tags);
    out.extend_from_slice(&0u16.to_le_bytes()); // states
    out.push(0); // structural
    out.push(0); // chains
    out.push(u8::from(has_names));
    out.extend_from_slice(&(props_seen.len() as u32).to_le_bytes());
    for key in props_seen {
        out.extend_from_slice(&str_index(key.name(), &strings).to_le_bytes());
    }
    out
}

fn assert_lazy_matches_ir(sheet: &StyleSheet, label: &str) {
    for (i, rule) in sheet.rules().iter().enumerate() {
        let lazy: &[Declaration] = sheet
            .lazy_decls(i)
            .unwrap_or_else(|| panic!("{label}: rule {i} has no lazy declarations"));
        assert_eq!(
            lazy.len(),
            rule.declarations.len(),
            "{label}: rule {i} declaration count"
        );
        for (j, (got, want)) in lazy.iter().zip(&rule.declarations).enumerate() {
            assert!(
                std::ptr::eq(got.key, want.key),
                "{label}: rule {i} decl {j} key mismatch"
            );
            assert_eq!(got.value, want.value, "{label}: rule {i} decl {j} value");
        }
    }
}

#[test]
fn lazy_ranges_follow_sorted_rules_and_drop_empty_rule() {
    let red = Color::rgb(1.0, 0.0, 0.0);
    let blue = Color::rgb(0.0, 0.0, 1.0);
    let rules = vec![
        BlobRule {
            order: 0,
            tag: None,
            names: &["a"],
            decls: vec![(&props::BACKGROUND, PropertyValue::color(red))],
        },
        BlobRule {
            order: 1,
            tag: None,
            names: &["b"],
            decls: Vec::new(), // dropped by from_rules
        },
        BlobRule {
            order: 2,
            tag: Some(NodeTag::Control), // specificity 0 -> sorted first
            names: &[],
            decls: vec![
                (&props::BACKGROUND, PropertyValue::color(blue)),
                (&props::WIDTH, PropertyValue::float(12.5)),
            ],
        },
    ];

    let bytes = build_blob(&rules);
    let sheet = decode(&bytes).expect("hand-built ZST1 blob must decode");
    assert_eq!(sheet.rules().len(), 2, "the empty rule must be dropped");
    let orders: Vec<u32> = sheet.rules().iter().map(|r| r.order()).collect();
    assert_eq!(
        orders,
        vec![2, 0],
        "rules are sorted by (specificity, order), not blob order"
    );
    assert_lazy_matches_ir(&sheet, "mixed-order blob with empty rule");

    // Non-vacuous: sorted rule 0 is the blob's *last* rule and owns two decls.
    let first = sheet.lazy_decls(0).expect("lazy declarations for rule 0");
    assert_eq!(first.len(), 2, "rule 2's range must land on sorted index 0");
    assert!(std::ptr::eq(first[0].key, &props::BACKGROUND));
    assert_eq!(first[0].value, PropertyValue::color(blue));
    assert!(std::ptr::eq(first[1].key, &props::WIDTH));
    assert_eq!(first[1].value, PropertyValue::float(12.5));
}

#[test]
fn lazy_ranges_match_full_declarations_at_3k_10k_30k_scale() {
    // WP-A fixture sizes. The real .zstyle fixtures live in zephyra-perf and
    // are parsed/encoded by zstyle-compile (read-only here); this test builds
    // equivalent-sized blobs directly so the range mapping is covered in the
    // style crate without adding a parser/encoder dependency.
    for n in [3_000usize, 10_000, 30_000] {
        let mut rules = Vec::with_capacity(n + 1);
        for i in 0..n {
            let names: &'static [&'static str] = if i % 3 == 0 { &["a", "b"] } else { &["a"] };
            let order = ((i * 7919) % n) as u32; // permutation: blob order != sorted order
            let c = (i % 251) as f32 / 250.0;
            rules.push(BlobRule {
                order,
                tag: None,
                names,
                decls: vec![(
                    &props::BACKGROUND,
                    PropertyValue::color(Color::rgb(c, 1.0 - c, 0.5)),
                )],
            });
        }
        rules.insert(
            n / 2,
            BlobRule {
                order: n as u32,
                tag: None,
                names: &["zz_empty"],
                decls: Vec::new(),
            },
        );

        let bytes = build_blob(&rules);
        let sheet = decode(&bytes).unwrap_or_else(|e| panic!("n={n}: decode failed: {e}"));
        assert_eq!(sheet.rules().len(), n, "n={n}: empty rule must be dropped");
        assert_lazy_matches_ir(&sheet, &format!("n={n}"));
    }
}
