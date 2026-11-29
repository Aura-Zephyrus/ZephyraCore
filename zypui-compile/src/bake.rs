//! Compile-time style/layout baking (WP-F, D10) and ZYP2 baked-table writer.
//!
//! Baking is deliberately conservative: it only applies when **no** sheet can
//! match on state / structural / combinator features and the template node has
//! a literal tag, literal class names and no attributes or dynamic control
//! nodes. Everything else stays on the ordinary runtime path, so there is no
//! second semantics — a baked profile holds the exact same
//! `(PropertyKey, PropertyValue)` pairs `match_decls` would have produced.
//!
//! The baked table is appended **after** the ZYP2 page blocks. `decode()` and
//! `decode_page()` ignore trailing bytes, so per-page decode stays byte-equal
//! to ZYP1 while release builds get the precomputed constants.

use zephyra_core::core::{Rect, Size};
use zephyra_core::layout::plan::{BakedNode, BakedPage, BakedStyleProfile, BakedTable, LayoutPlan};
use zephyra_core::layout::{Constraints, MeasureResult};
use zephyra_core::property::codec::{StringTable, ValueWriter};
use zephyra_core::property::{PropertyKey, PropertyValue};
use zephyra_core::props;
use zephyra_style::state::{StateFlags, TreeContext};
use zephyra_style::StyleSheet;
use zypui::decode::FLAG_HAS_BAKED;
use zypui::ir::{ClassTok, Node, RawUi};

/// FNV-1a over the concatenated canonical sheet IRs and template names.
pub fn bake_revision(sheets: &[&StyleSheet], raw: &RawUi) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
    };
    for sheet in sheets {
        mix(format!("{sheet:?}").as_bytes());
    }
    for component in &raw.components {
        mix(component.name.as_bytes());
    }
    for page in &raw.pages {
        mix(page.name.as_bytes());
    }
    h
}

/// True when a sheet cannot bring any dynamic matching dimension into play.
fn sheet_is_bakeable(sheet: &StyleSheet) -> bool {
    let caps = sheet.capabilities();
    caps.states.is_empty() && !caps.structural && !caps.chains
}

/// Build the conservative baked table.
pub fn build_baked_table(raw: &RawUi, sheets: &[&StyleSheet]) -> BakedTable {
    let revision = bake_revision(sheets, raw);
    if sheets.is_empty() || !sheets.iter().all(|s| sheet_is_bakeable(s)) {
        return BakedTable::new(revision, Vec::new());
    }

    let mut pages = Vec::with_capacity(raw.pages.len());
    for page in &raw.pages {
        let mut nodes = Vec::new();
        let mut path = Vec::new();
        walk(&page.root, &mut path, sheets, revision, &mut nodes);
        pages.push(BakedPage {
            name: page.name,
            nodes,
        });
    }
    BakedTable::new(revision, pages)
}

fn walk(
    nodes: &[Node],
    path: &mut Vec<u32>,
    sheets: &[&StyleSheet],
    revision: u64,
    out: &mut Vec<BakedNode>,
) {
    for (i, node) in nodes.iter().enumerate() {
        path.push(i as u32);
        // Only plain `<element>` nodes qualify. `If` / `For` / `Use` / `Slot`
        // describe dynamic structure, so neither they nor their descendants
        // are baked.
        if let Node::El(el) = node {
            let literal = el.key.is_none()
                && el.attrs.is_empty()
                && el.classes.iter().all(|tok| matches!(tok, ClassTok::Lit(_)));
            if literal {
                let names: Vec<&'static str> = el
                    .classes
                    .iter()
                    .filter_map(|tok| match tok {
                        ClassTok::Lit(s) => Some(*s),
                        _ => None,
                    })
                    .collect();
                let declarations = merged_declarations(sheets, el.tag, &names);
                if !declarations.is_empty() {
                    let plan = compiled_plan(revision, &declarations, el.children.len());
                    out.push(BakedNode {
                        path: path.clone(),
                        profile: Some(BakedStyleProfile::new(revision, declarations)),
                        plan,
                    });
                }
            }
            walk(&el.children, path, sheets, revision, out);
        }
        path.pop();
    }
}

/// Finite, non-negative literal from the merged declarations (`NaN` is the
/// "unset" sentinel in `PropertyKey`, so it must never become baked geometry).
fn finite_float(
    declarations: &[(&'static PropertyKey, PropertyValue)],
    key: &'static PropertyKey,
) -> Option<f32> {
    declarations
        .iter()
        .find(|(k, _)| std::ptr::eq(*k, key))
        .and_then(|(_, v)| match v {
            PropertyValue::Float(x) if x.is_finite() && *x >= 0.0 => Some(*x),
            _ => None,
        })
}

/// Fold a `LayoutPlan` from the compiled sheet declarations. We only bake leaves
/// whose `Width` / `Height` are literal finite values: for such a node the
/// runtime measure is independent of the viewport and of the parent's available
/// space, so the folded `MeasureResult` / rect are byte-identical to the
/// unplanned path. Everything else stays on the ordinary layout path.
fn compiled_plan(
    revision: u64,
    declarations: &[(&'static PropertyKey, PropertyValue)],
    child_count: usize,
) -> Option<LayoutPlan> {
    if child_count != 0 {
        return None;
    }
    let width = finite_float(declarations, &props::WIDTH)?;
    let height = finite_float(declarations, &props::HEIGHT)?;
    let size = Size::new(width, height);
    // A leaf measures zero child content regardless of padding (see
    // `layout::measure_stack`'s empty-stack fast path); keep that exact value so
    // `Node::content_size()` agrees with the unplanned path.
    let measure = MeasureResult {
        size,
        content: Size::new(0.0, 0.0),
    };
    Some(LayoutPlan::new(
        revision,
        Constraints::fixed(size),
        measure,
        Rect::new(0.0, 0.0, width, height),
    ))
}

/// Reproduces the exact upsert order of `apply::upsert_declarations`.
fn merged_declarations(
    sheets: &[&StyleSheet],
    tag: zephyra_core::id::NodeTag,
    names: &[&'static str],
) -> Vec<(&'static PropertyKey, PropertyValue)> {
    let mut out: Vec<(&'static PropertyKey, PropertyValue)> = Vec::new();
    for sheet in sheets {
        for (key, value) in
            sheet.match_decls_full(tag, names, StateFlags::EMPTY, TreeContext::default(), &[])
        {
            match out.iter_mut().find(|(k, _)| std::ptr::eq(*k, key)) {
                Some(slot) => slot.1 = value,
                None => out.push((key, value)),
            }
        }
    }
    out
}

/// ZYP2 + appended baked table. TOC offsets stay valid because the table is
/// appended after all page blocks.
pub fn encode_zyp2_with_baked(raw: &RawUi, baked: &BakedTable) -> Vec<u8> {
    let mut bytes = crate::encode::encode_zyp2(raw);
    if bytes.len() < 8 {
        return bytes;
    }
    // flags = FLAG_HAS_TOC | FLAG_HAS_BAKED
    let flags = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let flags = flags | FLAG_HAS_BAKED;
    bytes[4..8].copy_from_slice(&flags.to_le_bytes());

    let section = encode_baked_table(baked);
    bytes.extend_from_slice(&(section.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&section);
    bytes
}

fn encode_baked_table(baked: &BakedTable) -> Vec<u8> {
    let mut strings = StringTable::new();
    let mut value_bytes: Vec<(&'static PropertyKey, PropertyValue, Vec<u8>)> = Vec::new();
    for page in &baked.pages {
        for node in &page.nodes {
            if let Some(profile) = &node.profile {
                for (key, value) in &profile.declarations {
                    strings.intern(key.name());
                    let mut w = ValueWriter::new();
                    w.value(value, &mut strings)
                        .expect("bakeable value serializes");
                    value_bytes.push((key, value.clone(), w.out));
                }
            }
        }
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"BKST");
    out.extend_from_slice(&baked.revision.to_le_bytes());
    out.extend_from_slice(&(strings.strings().len() as u32).to_le_bytes());
    for s in strings.strings() {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    out.extend_from_slice(&(baked.pages.len() as u32).to_le_bytes());
    for page in &baked.pages {
        put_str(&mut out, page.name);
        out.extend_from_slice(&(page.nodes.len() as u32).to_le_bytes());
        for node in &page.nodes {
            out.extend_from_slice(&(node.path.len() as u32).to_le_bytes());
            for i in &node.path {
                out.extend_from_slice(&i.to_le_bytes());
            }
            match &node.profile {
                None => out.push(0),
                Some(profile) => {
                    out.push(1);
                    out.extend_from_slice(&(profile.declarations.len() as u32).to_le_bytes());
                    for (key, value) in &profile.declarations {
                        let idx = strings
                            .strings()
                            .iter()
                            .position(|s| *s == key.name())
                            .expect("interned");
                        out.extend_from_slice(&(idx as u32).to_le_bytes());
                        // Values were encoded above with the same table; find
                        // the matching payload by value identity.
                        let payload = value_bytes
                            .iter()
                            .find(|(k, v, _)| std::ptr::eq(*k, *key) && *v == *value)
                            .map(|(_, _, b)| b.clone())
                            .expect("payload");
                        out.extend_from_slice(&payload);
                    }
                }
            }
            match &node.plan {
                None => out.push(0),
                Some(plan) => {
                    out.push(1);
                    put_f32(&mut out, plan.constraints.min.width);
                    put_f32(&mut out, plan.constraints.min.height);
                    put_f32(&mut out, plan.constraints.max.width);
                    put_f32(&mut out, plan.constraints.max.height);
                    put_f32(&mut out, plan.measure.size.width);
                    put_f32(&mut out, plan.measure.size.height);
                    put_f32(&mut out, plan.measure.content.width);
                    put_f32(&mut out, plan.measure.content.height);
                    put_f32(&mut out, plan.rect.x);
                    put_f32(&mut out, plan.rect.y);
                    put_f32(&mut out, plan.rect.width);
                    put_f32(&mut out, plan.rect.height);
                }
            }
        }
    }
    out
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn put_f32(out: &mut Vec<u8>, v: f32) {
    out.extend_from_slice(&v.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use zephyra_core::layout::{Constraints, MeasureResult};
    use zephyra_core::property::PropertyValue;
    use zephyra_core::props;
    use zypui::ir::ElementNode;

    #[test]
    fn baked_table_roundtrips_through_zyp2() {
        let src =
            "<page name=\"p\"><box class=\"a\"/></page><page name=\"q\"><box class=\"b\"/></page>";
        let raw = crate::parse("bake.zypui", src).unwrap();
        let sheet = zephyra_style::StyleSheet::from_rules(vec![zephyra_style::StyleRule::new(
            zephyra_style::Selector::named("a"),
            vec![zephyra_style::ir::Declaration {
                key: &props::BACKGROUND,
                value: PropertyValue::color(zephyra_core::core::Color::rgb(1.0, 0.0, 0.0)),
            }],
            0,
        )]);
        let baked = build_baked_table(&raw, &[&sheet]);
        assert_eq!(baked.pages.len(), 2);
        assert!(baked.pages[0].nodes[0].profile.is_some());
        assert!(
            baked.pages[1].nodes.is_empty(),
            "unmatched class is not baked"
        );
        let bytes = encode_zyp2_with_baked(&raw, &baked);
        let decoded = zypui::decode::baked_table(&bytes).expect("baked table");
        assert_eq!(decoded.revision, baked.revision);
        assert_eq!(format!("{decoded:?}"), format!("{baked:?}"));
        // Full and lazy decode still equal ZYP1.
        let full = zypui::decode::decode(&bytes).expect("full");
        let lazy = zypui::decode::decode_page(&bytes, "p").expect("lazy");
        assert_eq!(
            format!("{:?}", full.pages[0]),
            format!("{:?}", lazy.pages[0])
        );
    }

    #[test]
    fn production_bake_emits_real_layout_plan() {
        use zephyra_style::ir::Declaration;
        use zephyra_style::Selector;

        let src = "<page name=\"p\"><box class=\"geom\"/><box class=\"geom\"><box/></box></page>";
        let raw = crate::parse("bake-plan.zypui", src).unwrap();
        let sheet = zephyra_style::StyleSheet::from_rules(vec![zephyra_style::StyleRule::new(
            Selector::named("geom"),
            vec![
                Declaration {
                    key: &props::WIDTH,
                    value: PropertyValue::float(40.0),
                },
                Declaration {
                    key: &props::HEIGHT,
                    value: PropertyValue::float(24.0),
                },
            ],
            0,
        )]);
        let baked = build_baked_table(&raw, &[&sheet]);

        // Production path (not a #[test] constructor) now emits a real plan.
        let leaf = &baked.pages[0].nodes[0];
        let plan = leaf
            .plan
            .as_ref()
            .expect("literal leaf must carry a compiled LayoutPlan");
        assert_eq!(plan.constraints, Constraints::fixed(Size::new(40.0, 24.0)));
        assert_eq!(plan.measure.size, Size::new(40.0, 24.0));
        assert_eq!(plan.measure.content, Size::new(0.0, 0.0));
        assert_eq!(plan.rect, Rect::new(0.0, 0.0, 40.0, 24.0));
        assert!(
            baked.pages[0].nodes[1].plan.is_none(),
            "a node with children is deliberately left on the runtime layout path"
        );

        // The plan survives the ZYP2 baked-table round trip.
        let bytes = encode_zyp2_with_baked(&raw, &baked);
        let decoded = zypui::decode::baked_table(&bytes).expect("baked table");
        assert_eq!(decoded.pages[0].nodes[0].plan, leaf.plan);
    }

    #[test]
    fn base_zyp2_has_no_baked_table() {
        let raw = crate::parse("bake.zypui", "<page name=\"p\"><box/></page>").unwrap();
        let bytes = crate::encode::encode_zyp2(&raw);
        assert!(zypui::decode::baked_table(&bytes).is_none());
    }

    #[test]
    fn layout_plan_roundtrip_is_bit_exact() {
        use zephyra_core::layout::plan::{BakedNode, BakedPage, BakedTable};
        let c = Constraints::fixed(zephyra_core::core::Size::new(10.0, 20.0));
        let node = BakedNode {
            path: vec![0],
            profile: None,
            plan: Some(LayoutPlan::new(
                3,
                c,
                MeasureResult {
                    size: zephyra_core::core::Size::new(10.0, 20.0),
                    content: zephyra_core::core::Size::new(10.0, 20.0),
                },
                zephyra_core::core::Rect::new(0.0, 0.0, 10.0, 20.0),
            )),
        };
        let table = BakedTable::new(
            3,
            vec![BakedPage {
                name: "p",
                nodes: vec![node],
            }],
        );
        let bytes = encode_baked_table(&table);
        // decode via the runtime half (test hook mirrored in zypui::decode)
        let decoded = zypui::decode::decode_baked_section(&bytes, 0).expect("section");
        assert_eq!(format!("{decoded:?}"), format!("{table:?}"));
    }

    #[test]
    fn baked_profile_equals_runtime_match_decls() {
        use zephyra_core::property::PropertyValue;
        use zephyra_core::props;
        use zephyra_style::ir::Declaration;
        use zephyra_style::Selector;

        let src = "<page name=\"p\"><box class=\"a\"/><box class=\"b\"/></page>";
        let raw = crate::parse("parity.zypui", src).unwrap();
        let sheet = zephyra_style::StyleSheet::from_rules(vec![zephyra_style::StyleRule::new(
            Selector::named("a"),
            vec![
                Declaration {
                    key: &props::BACKGROUND,
                    value: PropertyValue::color(zephyra_core::core::Color::rgb(1.0, 0.0, 0.0)),
                },
                Declaration {
                    key: &props::WIDTH,
                    value: PropertyValue::float(42.0),
                },
            ],
            0,
        )]);
        let baked = build_baked_table(&raw, &[&sheet]);
        let profile = baked.pages[0].nodes[0]
            .profile
            .as_ref()
            .expect("class a must be baked");
        let want = sheet.match_decls_full(
            zephyra_core::id::NodeTag::Box,
            &["a"],
            StateFlags::EMPTY,
            TreeContext::default(),
            &[],
        );
        assert_eq!(format!("{:?}", profile.declarations), format!("{want:?}"));
        assert_eq!(
            baked.pages[0].nodes.len(),
            1,
            "only the matching literal node is baked"
        );
    }

    #[test]
    fn element_node_is_still_constructible() {
        let _ = ElementNode {
            tag: zephyra_core::id::NodeTag::Box,
            key: None,
            classes: Vec::new(),
            attrs: Vec::new(),
            children: Vec::new(),
        };
    }
}
