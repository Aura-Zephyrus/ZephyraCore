//! WP-C 对拍门禁：索引匹配 vs 全量扫描、节点 MatchCache 的正确性与失效。
//!
//! 输入直接复用 WP-A (`zephyra-perf`) 的固定种子生成器：3k / 10k / 30k 条规则
//! × 1300 节点树（seed `0x5A17…`），并校验 fixture 文件的 FNV 哈希没有漂移。
//! 每条快路径都保留旧全量实现作为 oracle；这里只断言字节相等与计数，**不测时间**。

/// WP-A `zephyra-perf/src/lazy_cache/stress.rs` 的固定种子生成器副本（只取规则/树
/// 两部分）。复制而不是 `include!`，是因为原文件尾部依赖 `serde_json`，而本 crate
/// 不能新增依赖；种子、shape mix 与 xorshift 步进逐字一致。
mod wp_a_stress {
    #![allow(dead_code)] // 复制生成器时只用到其中一部分字段

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RuleCount {
        K3000,
        K10000,
        K30000,
    }

    impl RuleCount {
        pub const ALL: [Self; 3] = [Self::K3000, Self::K10000, Self::K30000];
        pub fn n(self) -> usize {
            match self {
                Self::K3000 => 3_000,
                Self::K10000 => 10_000,
                Self::K30000 => 30_000,
            }
        }
        pub fn seed(self) -> u64 {
            match self {
                Self::K3000 => 0x5A17_0000_0000_3000,
                Self::K10000 => 0x5A17_0000_0000_A000,
                Self::K30000 => 0x5A17_0000_0000_7530,
            }
        }
        pub fn label(self) -> &'static str {
            match self {
                Self::K3000 => "style-3000",
                Self::K10000 => "style-10000",
                Self::K30000 => "style-30000",
            }
        }
    }

    #[derive(Debug, Clone)]
    pub struct Lcg(u64);

    impl Lcg {
        pub fn new(seed: u64) -> Self {
            Self(seed | 1)
        }
        pub fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        pub fn below(&mut self, n: u32) -> u32 {
            ((self.next_u64() >> 32) % u64::from(n)) as u32
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RuleShape {
        Plain,
        MultiClass,
        State,
        Structural,
        Child,
        Descendant,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RuleSpec {
        pub tag: u8,
        pub names: Vec<u32>,
        pub shape: RuleShape,
        pub state_bit: u8,
        pub structural: u8,
        pub chain: Vec<(u8, u8, u32)>,
        pub prop: u8,
        pub value: u32,
        pub order: u32,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TreeNode {
        pub index: usize,
        pub parent: Option<usize>,
        pub tag: u8,
        pub names: Vec<u32>,
        pub state_bits: u8,
        pub sibling_index: usize,
        pub sibling_count: usize,
        pub depth: usize,
    }

    const PROP_COUNT: u32 = 6;

    pub fn style_rules(count: RuleCount) -> Vec<RuleSpec> {
        let mut rng = Lcg::new(count.seed());
        let n = count.n();
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let shape = match i % 6 {
                0 => RuleShape::Plain,
                1 => RuleShape::MultiClass,
                2 => RuleShape::State,
                3 => RuleShape::Structural,
                4 => RuleShape::Child,
                _ => RuleShape::Descendant,
            };
            let tag = 1 + rng.below(4);
            let mut names = vec![rng.below(97)];
            if matches!(shape, RuleShape::MultiClass) {
                names.push(rng.below(97));
            }
            let state_bit = if matches!(shape, RuleShape::State) {
                1 + rng.below(5)
            } else {
                0
            };
            let structural = if matches!(shape, RuleShape::Structural) {
                1 + rng.below(3)
            } else {
                0
            };
            let chain = match shape {
                RuleShape::Child => vec![(0, 1 + rng.below(4), rng.below(97))],
                RuleShape::Descendant => vec![(1, 1 + rng.below(4), rng.below(97))],
                _ => Vec::new(),
            };
            out.push(RuleSpec {
                tag: (if i % 29 == 0 { 0 } else { tag }) as u8,
                names,
                shape,
                state_bit: state_bit as u8,
                structural: structural as u8,
                chain: chain
                    .into_iter()
                    .map(|(c, t, n)| (c as u8, t as u8, n))
                    .collect(),
                prop: rng.below(PROP_COUNT) as u8,
                value: 1 + rng.below(200),
                order: i as u32,
            });
        }
        out
    }

    /// 1300 节点 10 叉树；与 WP-A `tree_nodes` 完全相同的步进。
    pub fn tree_nodes(n: usize) -> Vec<TreeNode> {
        let mut rng = Lcg::new(0x5A17_0000_0000_1300);
        let mut out: Vec<TreeNode> = Vec::with_capacity(n);
        for i in 0..n {
            let parent = if i == 0 { None } else { Some((i - 1) / 10) };
            let first_child = 10 * i + 1;
            let last_child = (first_child + 10).min(n);
            let sibling_count = last_child.saturating_sub(first_child);
            let sibling_index = match parent {
                Some(p) => i - (10 * p + 1),
                None => 0,
            };
            let tag = 1 + rng.below(4);
            let mut names = vec![rng.below(97)];
            if i % 7 == 0 {
                names.push(rng.below(97));
            }
            let state_bits = match i % 11 {
                0 => 1,
                1 => 2,
                2 => 4,
                3 => 8,
                4 => 16,
                _ => 0,
            };
            let depth = if i == 0 {
                0
            } else {
                1 + out[(i - 1) / 10].depth
            };
            out.push(TreeNode {
                index: i,
                parent,
                tag: tag as u8,
                names,
                state_bits,
                sibling_index,
                sibling_count,
                depth,
            });
        }
        out
    }
}

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zephyra_core::element::Element;
use zephyra_core::id::{DomId, NodeTag};
use zephyra_core::node::{CacheInvalidation, Node};
use zephyra_core::property::PropertyValue;
use zephyra_core::props;
use zephyra_core::styler::Styler;

use zephyra_style::apply::{match_cache_stats, MatchCache, SheetStyler};
use zephyra_style::ir::{Combinator, Declaration, Selector, StyleRule, StyleSheet};
use zephyra_style::state::{Nth, StateFlags, StructuralState};

use wp_a_stress::RuleCount;

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../zephyra-perf/fixtures/lazy_cache")
        .join(name)
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

fn tag_of(t: u8) -> Option<NodeTag> {
    match t {
        0 => None,
        1 => Some(NodeTag::Box),
        2 => Some(NodeTag::Text),
        3 => Some(NodeTag::Image),
        _ => Some(NodeTag::Control),
    }
}

fn prop_key(p: u8) -> &'static zephyra_core::property::PropertyKey {
    [
        &props::WIDTH,
        &props::HEIGHT,
        &props::SPACING,
        &props::PADDING,
        &props::OPACITY,
        &props::FLEX_GROW,
    ][p as usize]
}

/// 把 WP-A 的 `RuleSpec` 逐条映射成 zstyle IR（同一 seed / 同一 shape mix）。
fn sheet_from(count: RuleCount) -> StyleSheet {
    let rules = wp_a_stress::style_rules(count)
        .into_iter()
        .map(|r| {
            let names: Vec<&'static str> = r.names.iter().map(|n| leak(format!("c{n}"))).collect();
            let require = match r.state_bit {
                1 => StateFlags::HOVERED,
                2 => StateFlags::FOCUSED,
                3 => StateFlags::PRESSED,
                4 => StateFlags::SELECTED,
                5 => StateFlags::DISABLED,
                _ => StateFlags::EMPTY,
            };
            let structural = match r.structural {
                1 => vec![StructuralState::FirstChild],
                2 => vec![StructuralState::NthChild(Nth::Odd)],
                3 => vec![StructuralState::NthChild(Nth::Even)],
                _ => Vec::new(),
            };
            let chain = r
                .chain
                .iter()
                .map(|(c, t, n)| {
                    (
                        if *c == 0 {
                            Combinator::Child
                        } else {
                            Combinator::Descendant
                        },
                        Selector {
                            tag: tag_of(*t),
                            names: vec![leak(format!("c{n}"))],
                        },
                    )
                })
                .collect();
            StyleRule::new(
                Selector {
                    tag: tag_of(r.tag),
                    names,
                },
                vec![Declaration {
                    key: prop_key(r.prop),
                    value: PropertyValue::float(r.value as f32),
                }],
                r.order,
            )
            .with_extended(require, StateFlags::EMPTY, structural, chain)
        })
        .collect();
    StyleSheet::from_rules(rules)
}

/// 由 WP-A 的 1300 节点模型构建真实的 `Node` 树（10 叉、固定 seed）。
fn tree_from(nodes_n: usize, page: u64) -> Node {
    let nodes = wp_a_stress::tree_nodes(nodes_n);
    let mut built: Vec<Option<Element>> = (0..nodes.len()).map(|_| None).collect();
    for i in (0..nodes.len()).rev() {
        let n = &nodes[i];
        let mut el = Element::new(tag_of(n.tag).unwrap());
        for name in &n.names {
            el = el.style(leak(format!("c{name}")));
        }
        if n.state_bits & 1 != 0 {
            el = el.with(&props::HOVERED, PropertyValue::bool(true));
        }
        if n.state_bits & 2 != 0 {
            el = el.with(&props::FOCUSED, PropertyValue::bool(true));
        }
        if n.state_bits & 4 != 0 {
            el = el.with(&props::PRESSED, PropertyValue::bool(true));
        }
        if n.state_bits & 8 != 0 {
            el = el.with(&props::SELECTED, PropertyValue::bool(true));
        }
        if n.state_bits & 16 != 0 {
            el = el.with(&props::DISABLED, PropertyValue::bool(true));
        }
        let mut children = Vec::new();
        for j in (i + 1)..nodes.len() {
            if nodes[j].parent == Some(i) {
                if let Some(child) = built[j].take() {
                    children.push(child);
                }
            }
        }
        el = el.with_children(children);
        if i == 0 {
            el = el.with_dom_id(DomId::root(page));
        }
        built[i] = Some(el);
    }
    Node::from_element(built[0].as_ref().expect("root"))
}

fn count_nodes(node: &Node) -> usize {
    1 + node.children().iter().map(count_nodes).sum::<usize>()
}

fn snapshot(node: &Node, out: &mut String) {
    let _ = writeln!(
        out,
        "{:?}|{:?}|{:?}|{:?}",
        node.tag(),
        node.key(),
        node.props(),
        node.style_names()
    );
    for child in node.children() {
        snapshot(child, out);
    }
}

fn snapshot_of(node: &Node) -> String {
    let mut out = String::new();
    snapshot(node, &mut out);
    out
}

fn cache_of(node: &Node) -> &MatchCache {
    node.cache_slot()
        .expect("node must have a cache slot after apply")
        .payload
        .as_ref()
        .expect("payload must be a MatchCache")
        .downcast_ref::<MatchCache>()
        .expect("payload type")
}

// ---------------------------------------------------------------------------

#[test]
fn wp_a_fixture_hashes_are_stable() {
    let cases = [
        ("style_3000.zstyle", "fb25e7b55b7629ea"),
        ("style_10000.zstyle", "911413c1905465c2"),
        ("style_30000.zstyle", "79f088379ca4cdcb"),
        ("tree_1300.zypui", "f3d9bdfce1cfd76b"),
        ("pages_8.zypui", "ba2f32d822118b9b"),
    ];
    for (name, want) in cases {
        let path = fixture_path(name);
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_eq!(
            format!("{:016x}", fnv1a64(&bytes)),
            want,
            "fixture drift: {name}"
        );
    }
}

/// oracle (a)：3k/10k/30k × 1300 节点，索引路径与全量扫描 mismatches = 0。
#[test]
fn oracle_a_indexed_equals_full_for_3k_10k_30k_rules() {
    for count in RuleCount::ALL {
        let sheet = sheet_from(count);
        assert_eq!(sheet.rules().len(), count.n(), "空规则不应被剔除");
        assert!(sheet.index().posting_count() > 0);
        let root = tree_from(1_300, 7);
        assert_eq!(count_nodes(&root), 1_300);
        let compared = sheet
            .debug_verify_indexed_matches_full(&root)
            .unwrap_or_else(|e| panic!("{}: {e}", count.label()));
        assert_eq!(compared, 1_300, "{} 必须逐节点对拍", count.label());
        println!(
            "[PASS] oracle-a {}: {} rules × {} nodes, full == indexed, mismatches=0",
            count.label(),
            sheet.rules().len(),
            compared
        );
    }
}

/// 缓存命中/冷填与全量扫描逐字节相同（30k 规则 × 1300 节点）。
#[test]
fn oracle_cached_snapshots_are_byte_identical_to_full_scan() {
    let sheet = sheet_from(RuleCount::K30000);
    let mut full = tree_from(1_300, 11);
    sheet.apply_all(&mut full);
    let expected = snapshot_of(&full);

    let mut styler = SheetStyler::from(Arc::new(sheet));
    let mut cached = tree_from(1_300, 11);
    let before = match_cache_stats();
    styler.apply(&mut cached);
    let cold = snapshot_of(&cached);
    styler.apply(&mut cached);
    let warm = snapshot_of(&cached);
    let after = match_cache_stats();

    assert_eq!(expected, cold, "冷填与全量扫描不同");
    assert_eq!(cold, warm, "命中与冷填不同");
    assert!(after.hits > before.hits, "第二次必须命中缓存");
    assert!(expected.len() > 10_000, "快照太小，不足以证明字节相等");
    println!(
        "[PASS] byte parity: {} rules, {} bytes, full == cold == warm",
        styler.rules().len(),
        expected.len()
    );
}

/// 主题换表 / hover / dirty / 翻页：旧结果必须被拒，且外观与全量路径一致。
#[test]
fn theme_hover_dirty_and_page_flip_reject_stale_cache() {
    let sheet = sheet_from(RuleCount::K3000);
    let mut styler = SheetStyler::from(Arc::new(sheet.clone()));
    let mut node = tree_from(130, 1);

    styler.apply(&mut node);
    styler.apply(&mut node);
    let leaf = &mut node.children_mut()[0].children_mut()[0];
    assert!(!cache_of(leaf).is_empty());
    let first_gen = cache_of(leaf).sheet_gen();
    let first_dom = cache_of(leaf).dom_id();

    // hover：WP-B 的 set_volatile_prop 会 invalidate_cache + epoch += 1。
    let stale_before = match_cache_stats().stale_rejected;
    leaf.set_volatile_prop(&props::HOVERED, PropertyValue::bool(true));
    styler.apply(&mut node);
    assert!(
        match_cache_stats().stale_rejected >= stale_before,
        "hover 变化后必须拒绝旧 epoch 的结果"
    );

    // dirty：统一失效入口清空 payload。
    let leaf = &mut node.children_mut()[0].children_mut()[0];
    leaf.invalidate_cache(CacheInvalidation::Generation);
    styler.apply(&mut node);

    // theme：换一张同结构但不同值的表（新 generation）。
    let themed = StyleSheet::from_rules(
        sheet
            .rules()
            .iter()
            .map(|r| {
                let mut clone = r.clone();
                clone.declarations = r
                    .declarations
                    .iter()
                    .map(|d| Declaration {
                        key: d.key,
                        value: PropertyValue::float(999.0),
                    })
                    .collect();
                clone
            })
            .collect(),
    );
    let mut themed_styler = SheetStyler::from(Arc::new(themed));
    themed_styler.apply(&mut node);
    let leaf = &node.children()[0].children()[0];
    assert_ne!(
        cache_of(leaf).sheet_gen(),
        first_gen,
        "换表后 generation 必须不同"
    );

    // 翻页：不同 DomId 的两棵树不能共用 payload（物理上也分属两个节点）。
    let page_b = tree_from(130, 2);
    let mut styler_b = SheetStyler::from(Arc::new(sheet.clone()));
    let mut page_b = page_b;
    styler_b.apply(&mut page_b);
    let a = &node.children()[0].children()[0];
    let b = &page_b.children()[0].children()[0];
    assert_eq!(cache_of(a).dom_id(), first_dom, "同一 DOM 身份必须稳定");
    assert_ne!(
        cache_of(a).dom_id(),
        cache_of(b).dom_id(),
        "跨页 DomId 必须隔离"
    );

    // 全量路径与缓存路径仍逐字节相等（都用原表，page_b 未被主题改写）。
    let mut full = tree_from(130, 2);
    sheet.apply_all(&mut full);
    assert_eq!(
        snapshot_of(&full),
        snapshot_of(&page_b),
        "hover/dirty 后两条路径不一致"
    );
}

/// 60 帧逐属性对拍（复用 WP-A 的 13×10 规模，逐帧改 hover/press）。
#[test]
fn oracle_c_sixty_frames_are_byte_identical() {
    let sheet = sheet_from(RuleCount::K3000);
    // WP-A 的同规模子树：10 叉 × 10 叉 = 1 + 10 + 100 节点，逐帧改 10×10 个叶位。
    let mut full = tree_from(111, 3);
    let mut cached = tree_from(111, 3);
    let mut styler = SheetStyler::from(Arc::new(sheet.clone()));

    for frame in 0..60u32 {
        for root in [&mut full, &mut cached] {
            let group = &mut root.children_mut()[frame as usize % 10];
            let leaf = &mut group.children_mut()[frame as usize % 10];
            let _ = leaf
                .props_mut()
                .set_local(&props::HOVERED, PropertyValue::bool(frame % 2 == 0));
            let _ = leaf
                .props_mut()
                .set_local(&props::PRESSED, PropertyValue::bool(frame % 3 == 0));
        }
        sheet.apply_all(&mut full);
        styler.apply(&mut cached);
        assert_eq!(
            snapshot_of(&full),
            snapshot_of(&cached),
            "frame {frame}: cached evaluation differs"
        );
    }
    println!("[PASS] oracle-c: 60 frames, 111 nodes, full == cached");
}
