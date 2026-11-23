//! WP6 layout value types (gaps G55-G66).
//!
//! Pure data, no parser and no core dependency: this module is the value layer
//! shared by `value_ext_layout::parse_layout_ext` and (after integration) the
//! core style/layout/paint getters. Values are stored in `PropertyValue` via
//! `PropertyValue::custom`, following the established convention for structured
//! values (`TextShadow`, `StrutStyle`, ...): the matching key uses a
//! `Float(NAN)` default sentinel, and `get::<T>()` failing means "not set".
//!
//! Flags from `docs/ZSTYLE_CSS_COVERAGE.md` §3.6 / §4.6 are repeated on each
//! type. `RENDERER_PENDING` means: syntax and data land now, pixels do not —
//! the integrator must not advertise visual support for those properties.

use std::sync::Arc;

use zephyra_core::core::Color;

// ------------------------------------------------------------------ G58 z-index

/// Stacking order for `z-index` (G58, 🟡 CORE / renderer-ready: `SortKey.z` is
/// already `i32`).
///
/// `Auto` is kept distinct from `Value(0)` so a core getter can implement the
/// CSS rule "auto does not create a stacking context" instead of silently
/// flattening both to zero. `z()` is the lossy mapping for consumers that only
/// have an `i32` sort key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ZIndex {
    #[default]
    Auto,
    Value(i32),
}

impl ZIndex {
    pub const fn auto() -> Self {
        ZIndex::Auto
    }

    pub const fn value(z: i32) -> Self {
        ZIndex::Value(z)
    }

    /// Value written into `SortKey.z`. `Auto` maps to the neutral 0.
    pub const fn z(self) -> i32 {
        match self {
            ZIndex::Auto => 0,
            ZIndex::Value(z) => z,
        }
    }
}

// ------------------------------------------------------------------ G63 outline

/// `outline-style` keyword (G63, 🔴 RENDERER_PENDING for non-solid styles).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutlineStyle {
    #[default]
    None,
    Solid,
    Dashed,
    Dotted,
    Double,
}

impl OutlineStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            OutlineStyle::None => "none",
            OutlineStyle::Solid => "solid",
            OutlineStyle::Dashed => "dashed",
            OutlineStyle::Dotted => "dotted",
            OutlineStyle::Double => "double",
        }
    }
}

/// Outline paint color: a literal color or a theme token key.
///
/// Tokens are stored as resource keys, exactly like `PropertyValue::Resource`,
/// so a theme switch only re-resolves the key instead of rewriting the value.
#[derive(Debug, Clone, PartialEq)]
pub enum OutlineColor {
    Color(Color),
    Token(Arc<str>),
}

impl OutlineColor {
    pub fn color(c: Color) -> Self {
        OutlineColor::Color(c)
    }

    pub fn token(name: &str) -> Self {
        OutlineColor::Token(Arc::from(name))
    }
}

/// Composite `outline` value: `outline: 2px solid @accent_fill`.
///
/// G63 is 🟡 in the spec because zstyle already paints borders; the *outset*
/// geometry (and `outline-offset`) still needs a paint path, so pixels are
/// flagged `RENDERER_PENDING` in the manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct Outline {
    pub width: f32,
    pub style: OutlineStyle,
    pub color: OutlineColor,
    /// Outset from the border box (DIP). See the separate `outline-offset` key.
    pub offset: f32,
}

impl Outline {
    pub fn new(width: f32, style: OutlineStyle, color: OutlineColor) -> Self {
        Outline {
            width,
            style,
            color,
            offset: 0.0,
        }
    }

    pub fn with_offset(mut self, offset: f32) -> Self {
        self.offset = offset;
        self
    }
}

// ------------------------------------------------------------------ G56 margin

/// Per-side margin (DIP). G56, 🔴 RENDERER_PENDING (layout must consume it).
///
/// The shorthand is stored as one composite value under `MARGIN`; the four
/// longhands are separate float keys that override individual sides. The
/// integrator's layout getter resolves `MARGIN` first, then applies whichever
/// longhands are set. This mirrors how `translate:` sugar keeps
/// `TRANSLATE_X`/`TRANSLATE_Y` authoritative — one key cannot write four keys
/// from inside a value parser.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Margin {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Margin {
    pub const fn new(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Margin {
            top,
            right,
            bottom,
            left,
        }
    }

    /// CSS 1/2/3/4-value expansion: `1` → all sides; `2` → vertical/horizontal;
    /// `3` → top / horizontal / bottom; `4` → top / right / bottom / left.
    pub fn from_values(v: &[f32]) -> Option<Self> {
        match v {
            [a] => Some(Margin::new(*a, *a, *a, *a)),
            [a, b] => Some(Margin::new(*a, *b, *a, *b)),
            [a, b, c] => Some(Margin::new(*a, *b, *c, *b)),
            [a, b, c, d] => Some(Margin::new(*a, *b, *c, *d)),
            _ => None,
        }
    }
}

// ------------------------------------------------------------------ G55 grid

/// One grid track size (G55, 🔴 RENDERER_PENDING: no grid layout engine yet).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridTrackSize {
    /// `1fr`
    Fr(f32),
    /// `100px` (DIP after the unit is discarded, per zstyle convention)
    Px(f32),
    /// `25%`
    Percent(f32),
    /// `auto`
    Auto,
}

/// `grid-auto-flow` (G55).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GridAutoFlow {
    #[default]
    Row,
    Column,
    RowDense,
    ColumnDense,
}

/// One side of a `grid-area` placement (G55).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GridLine {
    Auto,
    /// Explicit numeric line, e.g. `2`.
    Line(i32),
    /// `span 2`
    Span(i32),
    /// Named grid line, e.g. `main-start`.
    Named(Arc<str>),
}

impl GridLine {
    pub fn line(n: i32) -> Self {
        GridLine::Line(n)
    }

    pub fn span(n: i32) -> Self {
        GridLine::Span(n)
    }

    pub fn named(name: &str) -> Self {
        GridLine::Named(Arc::from(name))
    }
}

/// `grid-area: row-start / col-start / row-end / col-end` (G55).
///
/// CSS expansion for 1-3 values is implemented by `from_values`:
/// 1 → all four; 2 → (row-start, col-start, auto, auto);
/// 3 → (row-start, col-start, row-end, auto).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridArea {
    pub row_start: GridLine,
    pub col_start: GridLine,
    pub row_end: GridLine,
    pub col_end: GridLine,
}

impl GridArea {
    pub fn new(
        row_start: GridLine,
        col_start: GridLine,
        row_end: GridLine,
        col_end: GridLine,
    ) -> Self {
        GridArea {
            row_start,
            col_start,
            row_end,
            col_end,
        }
    }

    pub fn from_values(v: Vec<GridLine>) -> Option<Self> {
        let auto = GridLine::Auto;
        match v.len() {
            1 => {
                let a = v.into_iter().next()?;
                Some(GridArea::new(a.clone(), a.clone(), a.clone(), a))
            }
            2 => {
                let mut it = v.into_iter();
                let a = it.next()?;
                let b = it.next()?;
                Some(GridArea::new(a, b, auto.clone(), auto))
            }
            3 => {
                let mut it = v.into_iter();
                let a = it.next()?;
                let b = it.next()?;
                let c = it.next()?;
                Some(GridArea::new(a, b, c, auto))
            }
            4 => {
                let mut it = v.into_iter();
                let a = it.next()?;
                let b = it.next()?;
                let c = it.next()?;
                let d = it.next()?;
                Some(GridArea::new(a, b, c, d))
            }
            _ => None,
        }
    }
}

// ------------------------------------------------------------------ G65 mask

/// Mask source (G65, 🔴 RENDERER_PENDING: no mask paint command exists).
#[derive(Debug, Clone, PartialEq)]
pub enum MaskImage {
    None,
    /// `mask-image: @fade_mask`
    Token(Arc<str>),
    /// `mask-image: url("fade.png")`
    Url(Arc<str>),
    Gradient(MaskGradient),
}

/// Gradient family accepted inside `mask-image`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskGradientKind {
    Linear,
    Radial,
    Conic,
}

/// A gradient color stop. Positions are `0..=1` for percentages; bare DIP
/// values are kept as-is (the renderer resolves them against mask geometry).
#[derive(Debug, Clone, PartialEq)]
pub struct MaskStop {
    pub color: MaskColor,
    pub position: Option<f32>,
}

impl MaskStop {
    pub fn new(color: MaskColor, position: Option<f32>) -> Self {
        MaskStop { color, position }
    }
}

/// Gradient color: literal or theme token (`@token` resolutions are deferred
/// to the theme pass, exactly like other color properties).
#[derive(Debug, Clone, PartialEq)]
pub enum MaskColor {
    Color(Color),
    Token(Arc<str>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct MaskGradient {
    pub kind: MaskGradientKind,
    /// `linear-gradient(90deg, ...)` → `PI / 2`. `None` for radial/conic or
    /// when no angle was written.
    pub angle_rad: Option<f32>,
    pub repeating: bool,
    pub stops: Vec<MaskStop>,
}

impl MaskGradient {
    pub fn new(
        kind: MaskGradientKind,
        angle_rad: Option<f32>,
        repeating: bool,
        stops: Vec<MaskStop>,
    ) -> Self {
        MaskGradient {
            kind,
            angle_rad,
            repeating,
            stops,
        }
    }
}

/// `mask-mode` (G65).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaskMode {
    #[default]
    MatchSource,
    Alpha,
    Luminance,
}

/// `mask-composite` (G65).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaskComposite {
    #[default]
    Add,
    Subtract,
    Intersect,
    Exclude,
}

// ------------------------------------------------------------------ other WP6 gaps

/// `aspect-ratio: 16/9` (G60, 🔴). `width / height`, both positive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AspectRatio {
    pub width: f32,
    pub height: f32,
}

impl AspectRatio {
    pub fn new(width: f32, height: f32) -> Self {
        AspectRatio { width, height }
    }
}

/// `box-sizing` (G60, 🔴: layout measurement assumes content-box).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxSizing {
    ContentBox,
    BorderBox,
}

/// `scroll-behavior` (G62, 🔴: driver/input work).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollBehavior {
    Auto,
    Smooth,
}

/// `scroll-snap-type` axis (G62, 🔴).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollSnapAxis {
    None,
    X,
    Y,
    Block,
    Inline,
}

/// `scroll-snap-type` strictness (G62, 🔴).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollSnapStrictness {
    Proximity,
    Mandatory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollSnapType {
    pub axis: ScrollSnapAxis,
    pub strictness: Option<ScrollSnapStrictness>,
}

impl ScrollSnapType {
    pub fn new(axis: ScrollSnapAxis, strictness: Option<ScrollSnapStrictness>) -> Self {
        ScrollSnapType { axis, strictness }
    }
}

/// `scrollbar-width` (G62, 🔴).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollbarWidth {
    Auto,
    Thin,
    None,
}

/// `object-fit` (G64, 🔴: sampler change).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectFit {
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

/// `object-position: center | 10px 20px` (G64, 🔴).
///
/// Numeric coordinates are stored as written (DIP); anchor keywords map to
/// 0.0 / 0.5 / 1.0 on each axis. The renderer decides the reference box.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ObjectPosition {
    pub x: f32,
    pub y: f32,
}

impl ObjectPosition {
    pub const fn new(x: f32, y: f32) -> Self {
        ObjectPosition { x, y }
    }
}

/// `image-rendering` (G64, 🔴).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageRendering {
    Auto,
    Pixelated,
    CrispEdges,
}

/// SVG `fill-rule` (G66, 🔴: path paint model).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillRule {
    Nonzero,
    Evenodd,
}
