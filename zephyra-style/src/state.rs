//! Pseudo-state selectors and the zstyle-native motion vocabulary.
//!
//! # Why this lives in `zephyra-style`
//!
//! The parser (`zstyle-compile`) owns *spelling*; this module owns the *data*
//! that the spelling produces. Keeping the representation here means the
//! dev path (parse text) and the release path (deserialize IR) share one
//! implementation of "does this state rule match this node" — the same
//! single-IR rule the rest of the crate follows.
//!
//! # Design decision (ZSTYLE_CSS_COVERAGE §4.5)
//!
//! zstyle does **not** grow a full CSS selector engine. It keeps its flat
//! `Type.class` selectors and attaches pseudo-states as trailing `:`-tokens,
//! mirroring the state *properties* that already exist in `zephyra-core`
//! (`FOCUSED`, `SELECTED`, `DISABLED`, `FOCUSABLE`, `ACTIVATABLE`). A rule with
//! states matches only when every required bit is active and no excluded bit
//! is active.
//!
//! # Motion (G53/G54)
//!
//! CSS `@keyframes` / `transition` are deliberately **not** copied. zstyle's
//! animation model is *class-quantized*: `anim::step` turns eased progress
//! into `.enter-1` … `.enter-8` class names. The types below let a stylesheet
//! name a preset (`motion: enter-3`), tune duration/easing/delay/iterations
//! with `motion-*` declarations, and hand the driver a concrete step class.

use crate::anim::{Easing, ENTER_MS, MS_167, STEPS};
use crate::ir::Selector;
use zephyra_core::id::NodeTag;

// ---------------------------------------------------------------------------
// State flags
// ---------------------------------------------------------------------------

/// A compact set of pseudo-states attached to a selector.
///
/// Stored as `u16` so it can be dropped straight into `ir::Selector` as a
/// field (the integration manifest asks for `Selector.states: u16`) without
/// an allocation or a heap indirection in the per-frame `apply` hot path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct StateFlags(u16);

impl StateFlags {
    /// No states — the rule is an ordinary `Type.class` rule.
    pub const EMPTY: Self = Self(0);

    /// `:focused` (also accepts CSS-style `:focus`).
    pub const FOCUSED: Self = Self(1 << 0);
    /// `:focusable` — Tab can stop here.
    pub const FOCUSABLE: Self = Self(1 << 1);
    /// `:activatable` — Space/Enter activates this control.
    pub const ACTIVATABLE: Self = Self(1 << 2);
    /// `:disabled`.
    pub const DISABLED: Self = Self(1 << 3);
    /// `:selected`.
    pub const SELECTED: Self = Self(1 << 4);
    /// `:checked`.
    pub const CHECKED: Self = Self(1 << 5);
    /// `:hover` (alias `:hovered`).
    pub const HOVERED: Self = Self(1 << 6);
    /// `:active` (alias `:pressed`) — the *pressed* state, not a CSS "active" class.
    pub const PRESSED: Self = Self(1 << 7);

    /// Build from raw bits, ignoring unknown ones.
    pub const fn from_bits_truncate(bits: u16) -> Self {
        Self(bits & Self::ALL.bits())
    }

    /// Mask of every bit this version understands.
    pub const ALL: Self = Self(
        Self::FOCUSED.bits()
            | Self::FOCUSABLE.bits()
            | Self::ACTIVATABLE.bits()
            | Self::DISABLED.bits()
            | Self::SELECTED.bits()
            | Self::CHECKED.bits()
            | Self::HOVERED.bits()
            | Self::PRESSED.bits(),
    );

    /// Raw bits (for `ir::Selector.states: u16`).
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// True when no bit is set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// True when `self` contains **all** bits of `other`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// True when the two sets share at least one bit.
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Number of set bits — used for specificity and diagnostics.
    pub const fn count(self) -> u32 {
        self.0.count_ones()
    }

    /// Set union.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Add `other` in place.
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Remove `other` in place.
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

impl std::ops::BitOr for StateFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

impl std::iter::FromIterator<Self> for StateFlags {
    fn from_iter<I: IntoIterator<Item = Self>>(iter: I) -> Self {
        let mut out = Self::EMPTY;
        for f in iter {
            out.insert(f);
        }
        out
    }
}

/// Map a pseudo-class *name* (without the leading `:`) to its flag.
///
/// Both zstyle-native (`focused`, `hovered`, `pressed`) and CSS-familiar
/// (`focus`, `hover`, `active`) spellings are accepted; they are aliases of
/// the **same** bit, never two flags.
pub fn state_from_name(name: &str) -> Option<StateFlags> {
    Some(match name {
        "focused" | "focus" => StateFlags::FOCUSED,
        "focusable" => StateFlags::FOCUSABLE,
        "activatable" => StateFlags::ACTIVATABLE,
        "disabled" => StateFlags::DISABLED,
        "selected" => StateFlags::SELECTED,
        "checked" => StateFlags::CHECKED,
        "hover" | "hovered" => StateFlags::HOVERED,
        "active" | "pressed" => StateFlags::PRESSED,
        _ => return None,
    })
}

/// Every accepted pseudo-state spelling (for "nearest candidate" hints).
pub fn all_state_names() -> &'static [&'static str] {
    &[
        "focused",
        "focus",
        "focusable",
        "activatable",
        "disabled",
        "selected",
        "checked",
        "hover",
        "hovered",
        "active",
        "pressed",
    ]
}

/// Map a flag back to its canonical (zstyle-native) spelling.
pub const fn canonical_state_name(flag: StateFlags) -> Option<&'static str> {
    match flag.bits() {
        b if b == StateFlags::FOCUSED.bits() => Some("focused"),
        b if b == StateFlags::FOCUSABLE.bits() => Some("focusable"),
        b if b == StateFlags::ACTIVATABLE.bits() => Some("activatable"),
        b if b == StateFlags::DISABLED.bits() => Some("disabled"),
        b if b == StateFlags::SELECTED.bits() => Some("selected"),
        b if b == StateFlags::CHECKED.bits() => Some("checked"),
        b if b == StateFlags::HOVERED.bits() => Some("hover"),
        b if b == StateFlags::PRESSED.bits() => Some("active"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Structural pseudo-classes (need tree context at match time)
// ---------------------------------------------------------------------------

/// An `An+B` expression as used by `:nth-child(2n+1)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nth {
    /// `odd`.
    Odd,
    /// `even`.
    Even,
    /// A literal position such as `:nth-child(3)`.
    Index(u32),
    /// `an+b` (the `b` may be negative).
    AnPlusB(i32, i32),
}

impl Nth {
    /// 1-based position `pos` matches this expression.
    pub fn matches(self, pos: usize) -> bool {
        let pos = pos as i64;
        match self {
            Self::Odd => pos % 2 == 1,
            Self::Even => pos % 2 == 0,
            Self::Index(n) => pos == n as i64,
            Self::AnPlusB(a, b) => {
                if a == 0 {
                    return pos == b as i64;
                }
                // Solve pos = a*k + b for k >= 0, using checked arithmetic so
                // pathological inputs cannot wrap in the per-frame matcher.
                let (a, b) = (a as i64, b as i64);
                let diff = pos - b;
                if a > 0 {
                    diff >= 0 && diff % a == 0
                } else {
                    diff <= 0 && diff % a == 0 && diff / a >= 0
                }
            }
        }
    }
}

/// A pseudo-class whose truth depends on the node's position among siblings,
/// not on a property bit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructuralState {
    /// `:first-child`.
    FirstChild,
    /// `:last-child`.
    LastChild,
    /// `:only-child`.
    OnlyChild,
    /// `:nth-child(...)`.
    NthChild(Nth),
    /// `:nth-last-child(...)`.
    NthLastChild(Nth),
}

/// The tree context `apply` passes to `StateSelector::matches`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TreeContext {
    /// 0-based index among siblings.
    pub index: usize,
    /// Total number of siblings (including this node).
    pub count: usize,
}

impl TreeContext {
    /// A dummy context for matchers that do not use structural states.
    pub const NONE: Self = Self { index: 0, count: 0 };

    /// 1-based position.
    pub fn position(self) -> usize {
        self.index + 1
    }

    /// Whether this context satisfies a structural pseudo-class.
    pub fn matches_structural(self, s: &StructuralState) -> bool {
        let pos = self.position();
        match s {
            StructuralState::FirstChild => pos == 1,
            StructuralState::LastChild => self.count > 0 && pos == self.count,
            StructuralState::OnlyChild => self.count == 1,
            StructuralState::NthChild(n) => n.matches(pos),
            StructuralState::NthLastChild(n) => {
                if self.count == 0 {
                    false
                } else {
                    n.matches(self.count - self.index)
                }
            }
        }
    }
}

/// Map a structural pseudo-class name to its representation.
pub fn structural_from_name(name: &str) -> Option<StructuralState> {
    Some(match name {
        "first-child" => StructuralState::FirstChild,
        "last-child" => StructuralState::LastChild,
        "only-child" => StructuralState::OnlyChild,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// State selector
// ---------------------------------------------------------------------------

/// A flat `Type.class` selector with pseudo-state qualifiers attached.
///
/// This is the representation the integrator folds into `ir::Selector`
/// (add `states: u16` plus optional structural fields there) and that
/// `apply` uses at match time. It deliberately *reuses* [`Selector`] as the
/// base so no second "what is a class name" concept is introduced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateSelector {
    /// The ordinary type/class selector.
    pub base: Selector,
    /// Bits that must **all** be active.
    pub require: StateFlags,
    /// Bits that must **all** be inactive (from `:not(:state)`).
    pub exclude: StateFlags,
    /// Structural pseudo-classes, all of which must hold.
    pub structural: Vec<StructuralState>,
}

impl StateSelector {
    /// Attach no states to a base selector.
    pub fn new(base: Selector) -> Self {
        Self {
            base,
            require: StateFlags::EMPTY,
            exclude: StateFlags::EMPTY,
            structural: Vec::new(),
        }
    }

    /// Full match: base selector + required/excluded bits + tree position.
    pub fn matches(
        &self,
        tag: NodeTag,
        names: &[&str],
        active: StateFlags,
        ctx: TreeContext,
    ) -> bool {
        self.base.matches(tag, names)
            && active.contains(self.require)
            && !active.intersects(self.exclude)
            && self.structural.iter().all(|s| ctx.matches_structural(s))
    }

    /// Convenience overload for matchers that have no tree context.
    pub fn matches_simple(&self, tag: NodeTag, names: &[&str], active: StateFlags) -> bool {
        self.matches(tag, names, active, TreeContext::NONE)
    }

    /// Specificity: class names + required/excluded state bits + structural
    /// pseudo-classes. (CSS gives pseudo-classes class-level weight; zstyle
    /// keeps the type selector unweighted.)
    pub fn specificity(&self) -> u32 {
        self.base.specificity()
            + self.require.count()
            + self.exclude.count()
            + self.structural.len() as u32
    }
}

// ---------------------------------------------------------------------------
// Native motion vocabulary (G53 / G54)
// ---------------------------------------------------------------------------

/// A named zstyle preset — the keyframes replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionPreset {
    /// `motion: enter` / `motion: enter-3` — page/element entrance.
    Enter,
    /// `motion: exit` / `motion: exit-2` — symmetric exit.
    Exit,
}

impl MotionPreset {
    /// Parse a preset word (without a step suffix).
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "enter" => Self::Enter,
            "exit" => Self::Exit,
            _ => return None,
        })
    }

    /// Official easing for this preset (from `anim`'s tables).
    pub const fn default_easing(self) -> Easing {
        match self {
            // 「直接入口」= cubic-bezier(0,0,0,1).
            Self::Enter => Easing::Direct,
            // 「平缓退出」= cubic-bezier(1,0,1,1).
            Self::Exit => Easing::SoftExit,
        }
    }

    /// Official duration for this preset, in milliseconds.
    pub const fn default_duration_ms(self) -> f32 {
        match self {
            Self::Enter => ENTER_MS,
            Self::Exit => MS_167,
        }
    }
}

/// A CSS-familiar easing keyword, mapped onto the official `anim::Easing`
/// tiers. These are *approximations*: zstyle's curves come from the official
/// motion table, not from CSS's `cubic-bezier()` function syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EasingName {
    /// `linear`.
    Linear,
    /// `ease` — nearest official tier.
    Ease,
    /// `ease-in`.
    EaseIn,
    /// `ease-out`.
    EaseOut,
    /// `ease-in-out`.
    EaseInOut,
}

impl EasingName {
    /// Parse a lowercase easing keyword.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "linear" => Self::Linear,
            "ease" => Self::Ease,
            "ease-in" => Self::EaseIn,
            "ease-out" => Self::EaseOut,
            "ease-in-out" => Self::EaseInOut,
            _ => return None,
        })
    }

    /// All keywords, for diagnostics.
    pub const ALL: &'static [&'static str] =
        &["linear", "ease", "ease-in", "ease-out", "ease-in-out"];

    /// Map to the official easing tier.
    pub const fn to_anim(self) -> Easing {
        match self {
            Self::Linear => Easing::Linear,
            Self::Ease => Easing::PointToPoint,
            Self::EaseIn => Easing::SoftExit,
            Self::EaseOut => Easing::Direct,
            Self::EaseInOut => Easing::PointToPoint,
        }
    }
}

/// `motion-iterations: infinite` or a positive count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionIterations {
    /// A finite repeat count (>= 1).
    Count(u32),
    /// `infinite`.
    Infinite,
}

impl Default for MotionIterations {
    fn default() -> Self {
        Self::Count(1)
    }
}

/// The bundle produced by `motion:` plus any `motion-*` declarations.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MotionSpec {
    /// Named preset, if `motion:` was present.
    pub preset: Option<MotionPreset>,
    /// Explicit step from `enter-3` / `exit-2` (1..=`STEPS`).
    pub step: Option<u32>,
    /// `motion-duration:` override in milliseconds.
    pub duration_ms: Option<f32>,
    /// `motion-easing:` override.
    pub easing: Option<EasingName>,
    /// `motion-delay:` in milliseconds.
    pub delay_ms: Option<f32>,
    /// `motion-iterations:` override.
    pub iterations: MotionIterations,
}

impl MotionSpec {
    /// Effective duration: explicit override, else the preset's official
    /// duration, else the entrance default.
    pub fn effective_duration_ms(&self) -> f32 {
        if let Some(d) = self.duration_ms {
            if d.is_finite() && d >= 0.0 {
                return d;
            }
        }
        self.preset
            .map(MotionPreset::default_duration_ms)
            .unwrap_or(ENTER_MS)
    }

    /// Effective easing: explicit override, else the preset default, else
    /// `Easing::Direct`.
    pub fn effective_easing(&self) -> Easing {
        self.easing
            .map(EasingName::to_anim)
            .or_else(|| self.preset.map(MotionPreset::default_easing))
            .unwrap_or(Easing::Direct)
    }

    /// The quantized class name this rule resolves to, e.g. `"enter-3"`.
    ///
    /// Returns `None` when there is no preset or no explicit step — in that
    /// case the driver keeps supplying `.enter-N` classes from `anim::step`,
    /// exactly as specced in G53.
    pub fn step_class(&self) -> Option<String> {
        let preset = self.preset?;
        let step = self.step?;
        if step == 0 || step > STEPS {
            return None;
        }
        let kind = match preset {
            MotionPreset::Enter => "enter",
            MotionPreset::Exit => "exit",
        };
        Some(format!("{kind}-{step}"))
    }
}
