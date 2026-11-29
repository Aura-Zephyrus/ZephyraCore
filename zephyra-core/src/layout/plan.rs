//! Compile-time baked style / layout constants (WP-F, D10).
//!
//! Baking is **not** a second semantics: a [`crate::layout::plan::BakedStyleProfile`]
//! holds the same `(PropertyKey, PropertyValue)` pairs that `match_decls` would
//! have produced, and a [`crate::layout::plan::LayoutPlan`] holds the same
//! `MeasureResult` / arranged rect that the
//! ordinary measure and arrange passes would have produced. `apply` and layout
//! keep exactly one implementation; the baked values are only a shortcut that
//! skips recomputation when the bake revision still matches.
//!
//! Both structs live in `zephyra-core` so `Element` / `Node` can carry them
//! without making core depend on `zephyra-style` or any compiler crate. The
//! types are std-only, so the three-line core dependency tree and
//! `#![forbid(unsafe_code)]` are unchanged.

use crate::core::Rect;
use crate::layout::{Constraints, MeasureResult};
use crate::property::{PropertyKey, PropertyValue};

/// A node's style result, computed once at build time.
#[derive(Debug, Clone)]
pub struct BakedStyleProfile {
    /// Hash of all style sheets + templates used at bake time.
    pub revision: u64,
    /// Upserted declarations, in the same order `match_decls` emits them.
    pub declarations: Vec<(&'static PropertyKey, PropertyValue)>,
}

impl BakedStyleProfile {
    pub fn new(revision: u64, declarations: Vec<(&'static PropertyKey, PropertyValue)>) -> Self {
        Self {
            revision,
            declarations,
        }
    }

    /// Whether this profile belongs to the same source revision.
    pub fn is_valid_for(&self, revision: u64) -> bool {
        self.revision == revision
    }

    pub fn declarations(&self) -> &[(&'static PropertyKey, PropertyValue)] {
        &self.declarations
    }
}

/// A node's static measure / arrange result, computed once at build time.
///
/// The plan is keyed by the exact `Constraints` it was folded under. A resize
/// produces different constraints and therefore falls through to the ordinary
/// measure path — never a stale baked size.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutPlan {
    /// Hash of all style sheets + templates used at bake time.
    pub revision: u64,
    /// Constraints under which `measure` was constant-folded.
    pub constraints: Constraints,
    /// The folded measure result (size + content size).
    pub measure: MeasureResult,
    /// The folded arranged rectangle.
    pub rect: Rect,
}

impl LayoutPlan {
    pub fn new(
        revision: u64,
        constraints: Constraints,
        measure: MeasureResult,
        rect: Rect,
    ) -> Self {
        Self {
            revision,
            constraints,
            measure,
            rect,
        }
    }

    pub fn is_valid_for(&self, revision: u64) -> bool {
        self.revision == revision
    }

    /// Whether this plan applies to `constraints` (and only those).
    pub fn matches(&self, constraints: Constraints) -> bool {
        self.constraints == constraints
    }
}

/// A whole baked table: one revision for all pages, keyed by page name.
#[derive(Debug, Clone, Default)]
pub struct BakedTable {
    pub revision: u64,
    pub pages: Vec<BakedPage>,
}

impl BakedTable {
    pub fn new(revision: u64, pages: Vec<BakedPage>) -> Self {
        Self { revision, pages }
    }

    pub fn page(&self, name: &str) -> Option<&BakedPage> {
        self.pages.iter().find(|p| p.name == name)
    }
}

/// Baked nodes of one page. `path` is the child-index path from the page root.
#[derive(Debug, Clone)]
pub struct BakedPage {
    pub name: &'static str,
    pub nodes: Vec<BakedNode>,
}

#[derive(Debug, Clone)]
pub struct BakedNode {
    pub path: Vec<u32>,
    pub profile: Option<BakedStyleProfile>,
    pub plan: Option<LayoutPlan>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Color, Size};
    use crate::props;

    #[test]
    fn baked_profile_keeps_value_and_order() {
        let profile = BakedStyleProfile::new(
            7,
            vec![
                (
                    &props::BACKGROUND,
                    PropertyValue::color(Color::rgb(1.0, 0.0, 0.0)),
                ),
                (&props::WIDTH, PropertyValue::float(10.0)),
            ],
        );
        assert!(profile.is_valid_for(7));
        assert!(!profile.is_valid_for(8));
        assert_eq!(profile.declarations().len(), 2);
        assert!(std::ptr::eq(
            profile.declarations()[0].0,
            &props::BACKGROUND
        ));
    }

    #[test]
    fn layout_plan_only_matches_its_constraints() {
        let c = Constraints::fixed(Size::new(100.0, 40.0));
        let plan = LayoutPlan::new(
            5,
            c,
            MeasureResult {
                size: Size::new(100.0, 40.0),
                content: Size::new(100.0, 40.0),
            },
            Rect::new(0.0, 0.0, 100.0, 40.0),
        );
        assert!(plan.is_valid_for(5));
        assert!(plan.matches(c));
        assert!(!plan.matches(Constraints::unbounded()));
    }

    #[test]
    fn baked_layout_plan_is_bit_equal_to_runtime_measure() {
        use crate::element::Element;
        use crate::id::NodeTag;
        use crate::node::Node;

        let c = Constraints::fixed(Size::new(37.0, 19.0));
        let measure = MeasureResult {
            size: Size::new(37.0, 19.0),
            content: Size::new(37.0, 19.0),
        };
        let rect = Rect::new(1.0, 2.0, 37.0, 19.0);
        let plan = LayoutPlan::new(9, c, measure.clone(), rect);
        let mut plain = Node::from_element(&Element::new(NodeTag::Box));
        let mut baked = Node::from_element(&Element::new(NodeTag::Box));
        baked.set_baked(9, None, Some(plan));
        let viewport = Size::new(1400.0, 800.0);
        // Runtime path has just measured under the baked constraints.
        plain.cache_measure(c, viewport, measure);
        for constraints in [
            c,
            Constraints::fixed(Size::new(10.0, 10.0)),
            Constraints::unbounded(),
        ] {
            let want = plain.cached_measure(constraints, viewport);
            let got = baked.cached_measure(constraints, viewport);
            if constraints == c {
                assert_eq!(format!("{got:?}"), format!("{want:?}"));
                assert!(got.is_some(), "baked plan must hit for its constraints");
            } else {
                assert_eq!(got, None, "baked plan must not apply to other constraints");
            }
        }
    }
}
