//! Gradient / background **value types** for ZSTYLE WP3 (G23–G32).
//!
//! 🔴 RENDERER-PENDING: these types describe *syntax and data only*. The current
//! `Command` set has no gradient shader and no per-layer paint stack, so no pixels
//! are produced by this module. The renderer track must add gradient rasterization
//! and a multi-layer `Quad` before any of this becomes visible. Compiler support is
//! deliberately not advertised as visual support.
//!
//! # Design notes
//!
//! - A color inside a stop is either a literal (parsed with
//!   [`value_core::parse_hex_color`](crate::value_core::parse_hex_color)) or a
//!   `@snake_case` theme token. The integrator resolves tokens in `style.rs`;
//!   this module never guesses a concrete color for a token.
//! - Angles are stored as **radians**, normalized to `[0, 2π)`. `deg` / `turn`
//!   (and `rad`) are explicit units consumed by the parser — a bare number is
//!   never silently reinterpreted as an angle.
//! - [`Gradient`], [`BackgroundLayer`] and the longhand enums implement
//!   [`std::fmt::Display`] as canonical zstyle syntax. `fmt.rs` itself is
//!   whitespace-only (it copies values verbatim), so no formatter change is
//!   needed; `Display` exists for debug/IR round-trips and diagnostics.
//! - The types are dependency-light on purpose: the integrator may move this
//!   file into `zephyra-core/src/gradient.rs` (change `zephyra_core::core::Color`
//!   to `crate::core::Color`) and add `PropertyValue::Gradient(Gradient)` /
//!   `PropertyValue::BackgroundLayers(BackgroundLayers)` variants. Until then
//!   the parser carries them through `PropertyValue::custom`, which round-trips
//!   via `get::<T>()` without touching shared core files.

use std::fmt;
use std::sync::Arc;

use zephyra_core::core::Color;

/// One full turn in radians (used for angle normalization and `turn` units).
pub const TAU: f32 = std::f32::consts::TAU;

// ---------------------------------------------------------------------------
//  Angles
// ---------------------------------------------------------------------------

/// An angle, stored in radians and normalized to `[0, 2π)`.
///
/// CSS convention: `0deg` points "to the top", angles grow clockwise.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Angle {
    pub radians: f32,
}

impl Angle {
    /// Zero angle ("to top" / "from 0deg").
    pub const ZERO: Self = Self { radians: 0.0 };

    /// A full turn (normalizes back to zero).
    ///
    /// Renderer-pending (syntax-only 🔴): value is carried in
    /// `PropertyValue::custom` and checked by `background_tests.rs`; the
    /// gradient renderer will consume it once implemented.
    #[allow(dead_code)]
    pub const FULL_TURN: Self = Self {
        radians: std::f32::consts::TAU,
    };

    /// Build from degrees (`90deg`).
    pub fn from_degrees(degrees: f32) -> Self {
        Self::from_radians(degrees.to_radians())
    }

    /// Build from turns (`0.5turn` = 180 degrees).
    pub fn from_turns(turns: f32) -> Self {
        Self::from_radians(turns * TAU)
    }

    /// Build from radians, normalizing into `[0, 2π)`.
    pub fn from_radians(radians: f32) -> Self {
        Self {
            radians: radians.rem_euclid(TAU),
        }
    }

    /// Degrees representation (used by the canonical `Display`).
    pub fn to_degrees(self) -> f32 {
        self.radians.to_degrees()
    }

    /// Turns representation.
    ///
    /// Renderer-pending (syntax-only 🔴): value is carried in
    /// `PropertyValue::custom` and checked by `background_tests.rs`; the
    /// gradient renderer will consume it once implemented.
    #[allow(dead_code)]
    pub fn to_turns(self) -> f32 {
        self.radians / TAU
    }
}

impl fmt::Display for Angle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}deg", self.to_degrees())
    }
}

// ---------------------------------------------------------------------------
//  Colors and stops
// ---------------------------------------------------------------------------

/// A color at a gradient stop: a literal `#hex` color or a `@theme-token` ref.
///
/// Tokens stay symbolic. Theme resolution (token → concrete `Color`) is a
/// separate pass owned by the integrator, exactly like every other `@token`
/// color in zstyle.
#[derive(Debug, Clone, PartialEq)]
pub enum GradientColor {
    /// Literal color: `#rgb`, `#rrggbb`, `#rrggbbaa`, or `transparent`.
    Literal(Color),
    /// `@snake_case` theme token reference (without the leading `@`).
    Token(Arc<str>),
}

impl GradientColor {
    /// Literal color constructor.
    pub fn literal(color: Color) -> Self {
        Self::Literal(color)
    }

    /// Token constructor.
    pub fn token(name: impl Into<Arc<str>>) -> Self {
        Self::Token(name.into())
    }

    /// CSS `transparent` = fully transparent black.
    pub fn transparent() -> Self {
        Self::Literal(Color::rgba(0.0, 0.0, 0.0, 0.0))
    }

    /// Literal value, if this stop color is resolved already.
    ///
    /// Renderer-pending (syntax-only 🔴): token colors stay symbolic in
    /// `PropertyValue::custom` until the integrator's theme pass runs; checked
    /// by `background_tests.rs`.
    #[allow(dead_code)]
    pub fn as_literal(&self) -> Option<Color> {
        match self {
            Self::Literal(c) => Some(*c),
            Self::Token(_) => None,
        }
    }

    /// Token key, if this stop color still needs theme resolution.
    ///
    /// Renderer-pending (syntax-only 🔴): token colors stay symbolic in
    /// `PropertyValue::custom` until the integrator's theme pass runs; checked
    /// by `background_tests.rs`.
    #[allow(dead_code)]
    pub fn token_key(&self) -> Option<&str> {
        match self {
            Self::Literal(_) => None,
            Self::Token(name) => Some(name),
        }
    }
}

impl fmt::Display for GradientColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Literal(c) => {
                let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                write!(
                    f,
                    "#{:02x}{:02x}{:02x}{:02x}",
                    byte(c.r),
                    byte(c.g),
                    byte(c.b),
                    byte(c.a)
                )
            }
            Self::Token(name) => write!(f, "@{name}"),
        }
    }
}

/// Position of a single color stop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StopPosition {
    /// `0%` → `0.0`, `100%` → `1.0` (as reported by cssparser `unit_value`).
    Percentage(f32),
    /// `10px` (or a bare number) → 10 DIP.
    Length(f32),
    /// Conic stops use angles: `0turn` / `90deg` (spec G25 example).
    Angle(Angle),
}

impl StopPosition {
    /// Raw numeric value: fraction (percentage), DIP (length), or radians
    /// (angle, for conic stops).
    ///
    /// Renderer-pending (syntax-only 🔴): carried in `PropertyValue::custom`
    /// and checked by `background_tests.rs`; the gradient renderer will
    /// consume it once implemented.
    #[allow(dead_code)]
    pub fn value(self) -> f32 {
        match self {
            Self::Percentage(v) | Self::Length(v) => v,
            Self::Angle(a) => a.radians,
        }
    }
}

impl fmt::Display for StopPosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Percentage(v) => write!(f, "{}%", v * 100.0),
            Self::Length(v) => write!(f, "{v}px"),
            Self::Angle(a) => write!(f, "{a}"),
        }
    }
}

/// One stop of a gradient: a color plus optional position(s).
///
/// CSS Color 4 allows two positions on one stop (`#fff 10% 20%`); `end_position`
/// carries the second one. Both are optional.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorStop {
    pub color: GradientColor,
    pub position: Option<StopPosition>,
    pub end_position: Option<StopPosition>,
}

impl ColorStop {
    /// Stop without an explicit position (evenly spaced by the renderer).
    pub fn new(color: GradientColor) -> Self {
        Self {
            color,
            position: None,
            end_position: None,
        }
    }

    /// Stop with one explicit position.
    ///
    /// Renderer-pending (syntax-only 🔴): the parser attaches positions via
    /// `attach_position`, so this builder is reserved for the gradient
    /// renderer; the shape is checked by `background_tests.rs`.
    #[allow(dead_code)]
    pub fn at(color: GradientColor, position: StopPosition) -> Self {
        Self {
            color,
            position: Some(position),
            end_position: None,
        }
    }
}

impl fmt::Display for ColorStop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.color)?;
        if let Some(p) = self.position {
            write!(f, " {p}")?;
        }
        if let Some(p) = self.end_position {
            write!(f, " {p}")?;
        }
        Ok(())
    }
}

fn format_stops(stops: &[ColorStop]) -> String {
    stops
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

// ---------------------------------------------------------------------------
//  Positions (radial / conic / background-position)
// ---------------------------------------------------------------------------

/// The nine anchor points, matching `zephyra_core::layout::Anchor` vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorPoint {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl AnchorPoint {
    /// Parse a single CSS-ish anchor keyword (`center`, `top left`, `top-left`, …).
    pub fn from_keywords(first: &str, second: Option<&str>) -> Option<Self> {
        let eq = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        let one = |word: &str| -> Option<Self> {
            if eq(word, "center") {
                Some(Self::Center)
            } else if eq(word, "left") {
                Some(Self::CenterLeft)
            } else if eq(word, "right") {
                Some(Self::CenterRight)
            } else if eq(word, "top") {
                Some(Self::TopCenter)
            } else if eq(word, "bottom") {
                Some(Self::BottomCenter)
            } else if eq(word, "top-left") || eq(word, "left-top") {
                Some(Self::TopLeft)
            } else if eq(word, "top-right") || eq(word, "right-top") {
                Some(Self::TopRight)
            } else if eq(word, "bottom-left") || eq(word, "left-bottom") {
                Some(Self::BottomLeft)
            } else if eq(word, "bottom-right") || eq(word, "right-bottom") {
                Some(Self::BottomRight)
            } else {
                None
            }
        };
        if first.contains('-') || second.is_none() {
            return one(first);
        }
        let second = second.unwrap();
        // Two bare keywords: `top left` / `left top` / `top center` / …
        // `one()` maps a bare side to a *center-side* anchor, so corners must
        // be assembled from the raw words instead of from those anchors.
        let vertical = |w: &str| eq(w, "top") || eq(w, "bottom");
        let horizontal = |w: &str| eq(w, "left") || eq(w, "right");
        let corner = |v: &str, h: &str| -> Option<Self> {
            match (
                v.to_ascii_lowercase().as_str(),
                h.to_ascii_lowercase().as_str(),
            ) {
                ("top", "left") => Some(Self::TopLeft),
                ("top", "right") => Some(Self::TopRight),
                ("bottom", "left") => Some(Self::BottomLeft),
                ("bottom", "right") => Some(Self::BottomRight),
                _ => None,
            }
        };
        if vertical(first) && horizontal(second) {
            return corner(first, second);
        }
        if horizontal(first) && vertical(second) {
            return corner(second, first);
        }
        if eq(first, "center") {
            return one(second);
        }
        if eq(second, "center") {
            return one(first);
        }
        // Nonsense like `top bottom` / `left right` must be an error.
        None
    }

    /// Anchor as a `(x, y)` percentage pair, used by `background-position`.
    pub fn components(self) -> (PositionComponent, PositionComponent) {
        use AnchorPoint::*;
        let p = |v: f32| PositionComponent::Percentage(v);
        match self {
            TopLeft => (p(0.0), p(0.0)),
            TopCenter => (p(0.5), p(0.0)),
            TopRight => (p(1.0), p(0.0)),
            CenterLeft => (p(0.0), p(0.5)),
            Center => (p(0.5), p(0.5)),
            CenterRight => (p(1.0), p(0.5)),
            BottomLeft => (p(0.0), p(1.0)),
            BottomCenter => (p(0.5), p(1.0)),
            BottomRight => (p(1.0), p(1.0)),
        }
    }

    /// Canonical kebab-case spelling.
    pub fn as_str(self) -> &'static str {
        use AnchorPoint::*;
        match self {
            TopLeft => "top-left",
            TopCenter => "top-center",
            TopRight => "top-right",
            CenterLeft => "center-left",
            Center => "center",
            CenterRight => "center-right",
            BottomLeft => "bottom-left",
            BottomCenter => "bottom-center",
            BottomRight => "bottom-right",
        }
    }
}

impl fmt::Display for AnchorPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One coordinate of a position: percentage fraction (0..1) or DIP length.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PositionComponent {
    Percentage(f32),
    Length(f32),
}

impl PositionComponent {
    /// The center coordinate (`50%`).
    pub const CENTER: Self = Self::Percentage(0.5);

    /// Numeric value (fraction for percentages, DIP for lengths).
    ///
    /// Renderer-pending (syntax-only 🔴): carried in `PropertyValue::custom`
    /// and checked by `background_tests.rs`; the gradient renderer will
    /// consume it once implemented.
    #[allow(dead_code)]
    pub fn value(self) -> f32 {
        match self {
            Self::Percentage(v) | Self::Length(v) => v,
        }
    }
}

impl fmt::Display for PositionComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Percentage(v) => write!(f, "{}%", v * 100.0),
            Self::Length(v) => write!(f, "{v}px"),
        }
    }
}

/// Center of a radial or conic gradient (`at <position>`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GradientPosition {
    /// `at center` / `at top-left` / `at left top`.
    Anchor(AnchorPoint),
    /// `at 10px 20px` / `at 10% 50%`.
    Offset {
        x: PositionComponent,
        y: PositionComponent,
    },
}

impl Default for GradientPosition {
    fn default() -> Self {
        Self::Anchor(AnchorPoint::Center)
    }
}

impl fmt::Display for GradientPosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Anchor(a) => write!(f, "at {a}"),
            Self::Offset { x, y } => write!(f, "at {x} {y}"),
        }
    }
}

/// `background-position` longhand. Anchors are stored as percentage pairs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackgroundPosition {
    pub x: PositionComponent,
    pub y: PositionComponent,
}

impl BackgroundPosition {
    /// Center (the CSS initial value).
    pub const CENTER: Self = Self {
        x: PositionComponent::CENTER,
        y: PositionComponent::CENTER,
    };

    /// From an anchor keyword.
    pub fn from_anchor(anchor: AnchorPoint) -> Self {
        let (x, y) = anchor.components();
        Self { x, y }
    }

    /// Explicit offsets.
    pub fn new(x: PositionComponent, y: PositionComponent) -> Self {
        Self { x, y }
    }
}

impl Default for BackgroundPosition {
    fn default() -> Self {
        Self::CENTER
    }
}

impl fmt::Display for BackgroundPosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.x, self.y)
    }
}

// ---------------------------------------------------------------------------
//  Gradient kinds
// ---------------------------------------------------------------------------

/// Circle vs ellipse for `radial-gradient` (CSS default: ellipse).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadialShape {
    Circle,
    Ellipse,
}

impl fmt::Display for RadialShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Circle => "circle",
            Self::Ellipse => "ellipse",
        })
    }
}

/// Extent / explicit radius of a radial gradient.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum RadialSize {
    /// CSS default: farthest-corner.
    #[default]
    FarthestCorner,
    FarthestSide,
    ClosestCorner,
    ClosestSide,
    /// Explicit size in DIP: `circle 120px` or `ellipse 120px 80px`.
    /// `y: None` means a circle radius.
    Explicit {
        x: f32,
        y: Option<f32>,
    },
}

impl fmt::Display for RadialSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FarthestCorner => f.write_str("farthest-corner"),
            Self::FarthestSide => f.write_str("farthest-side"),
            Self::ClosestCorner => f.write_str("closest-corner"),
            Self::ClosestSide => f.write_str("closest-side"),
            Self::Explicit { x, y: None } => write!(f, "{x}px"),
            Self::Explicit { x, y: Some(height) } => write!(f, "{x}px {height}px"),
        }
    }
}

/// The three gradient families (G23 / G24 / G25).
#[derive(Debug, Clone, PartialEq)]
pub enum GradientKind {
    /// `linear-gradient(<angle>, <stops>)`.
    Linear { angle: Angle, stops: Vec<ColorStop> },
    /// `radial-gradient([<shape> <size>] [at <position>], <stops>)`.
    Radial {
        shape: RadialShape,
        size: RadialSize,
        position: GradientPosition,
        stops: Vec<ColorStop>,
    },
    /// `conic-gradient([from <angle>] [at <position>], <stops>)`.
    Conic {
        start_angle: Angle,
        position: GradientPosition,
        stops: Vec<ColorStop>,
    },
}

/// A parsed gradient value. `repeating` covers `repeating-linear-gradient(...)`
/// and friends (G25).
#[derive(Debug, Clone, PartialEq)]
pub struct Gradient {
    pub repeating: bool,
    pub kind: GradientKind,
}

impl Gradient {
    /// Linear gradient constructor.
    pub fn linear(angle: Angle, stops: Vec<ColorStop>) -> Self {
        Self {
            repeating: false,
            kind: GradientKind::Linear { angle, stops },
        }
    }

    /// Radial gradient constructor.
    pub fn radial(
        shape: RadialShape,
        size: RadialSize,
        position: GradientPosition,
        stops: Vec<ColorStop>,
    ) -> Self {
        Self {
            repeating: false,
            kind: GradientKind::Radial {
                shape,
                size,
                position,
                stops,
            },
        }
    }

    /// Conic gradient constructor.
    pub fn conic(start_angle: Angle, position: GradientPosition, stops: Vec<ColorStop>) -> Self {
        Self {
            repeating: false,
            kind: GradientKind::Conic {
                start_angle,
                position,
                stops,
            },
        }
    }

    /// Flip the repeating flag (builder style).
    pub fn repeating(mut self) -> Self {
        self.repeating = true;
        self
    }

    /// Stops of any gradient kind, in declaration order.
    ///
    /// Renderer-pending (syntax-only 🔴): carried in `PropertyValue::custom`
    /// and checked by `background_tests.rs`; the gradient renderer will
    /// consume it once implemented.
    #[allow(dead_code)]
    pub fn stops(&self) -> &[ColorStop] {
        match &self.kind {
            GradientKind::Linear { stops, .. }
            | GradientKind::Radial { stops, .. }
            | GradientKind::Conic { stops, .. } => stops,
        }
    }

    /// Canonical zstyle spelling of this gradient.
    ///
    /// Renderer-pending (syntax-only 🔴): `fmt` writes the original source, so
    /// this canonicalizer waits for the gradient renderer; the shape is
    /// checked by `background_tests.rs`.
    #[allow(dead_code)]
    pub fn to_css(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for Gradient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match (&self.kind, self.repeating) {
            (GradientKind::Linear { .. }, false) => "linear-gradient",
            (GradientKind::Linear { .. }, true) => "repeating-linear-gradient",
            (GradientKind::Radial { .. }, false) => "radial-gradient",
            (GradientKind::Radial { .. }, true) => "repeating-radial-gradient",
            (GradientKind::Conic { .. }, false) => "conic-gradient",
            (GradientKind::Conic { .. }, true) => "repeating-conic-gradient",
        };
        write!(f, "{name}(")?;
        match &self.kind {
            GradientKind::Linear { angle, stops } => {
                write!(f, "{angle}, {}", format_stops(stops))?;
            }
            GradientKind::Radial {
                shape,
                size,
                position,
                stops,
            } => {
                write!(f, "{shape} {size} {position}, {}", format_stops(stops))?;
            }
            GradientKind::Conic {
                start_angle,
                position,
                stops,
            } => {
                write!(f, "from {start_angle} {position}, {}", format_stops(stops))?;
            }
        }
        write!(f, ")")
    }
}

// ---------------------------------------------------------------------------
//  Background layers and longhands
// ---------------------------------------------------------------------------

/// One background image source (G23–G26).
#[derive(Debug, Clone, PartialEq)]
pub enum BackgroundImage {
    /// A linear / radial / conic gradient (repeating flag included).
    Gradient(Gradient),
    /// `url("hero.png")` — host must resolve the path (renderer-pending).
    Url(Arc<str>),
    /// `@hero_texture` — host must resolve the texture token (G26).
    TextureToken(Arc<str>),
    /// `none` (no image on this layer).
    None,
}

impl fmt::Display for BackgroundImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gradient(g) => write!(f, "{g}"),
            Self::Url(u) => write!(f, "url(\"{u}\")"),
            Self::TextureToken(t) => write!(f, "@{t}"),
            Self::None => f.write_str("none"),
        }
    }
}

/// A single background layer. `None` fields fall back to CSS initial values
/// (or to the renderer's default) — the compiler does not invent a value.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BackgroundLayer {
    /// The layer color (last layer's color fills the background canvas).
    pub color: Option<GradientColor>,
    /// Gradient / URL / texture-token / `none`.
    pub image: Option<BackgroundImage>,
    /// `background-position` within this layer.
    pub position: Option<BackgroundPosition>,
    /// `background-size` for this layer.
    pub size: Option<BackgroundSize>,
    /// `background-repeat` for this layer.
    pub repeat: Option<BackgroundRepeat>,
    /// `background-clip` (second box keyword in the shorthand).
    pub clip: Option<BackgroundBox>,
    /// `background-origin` (first box keyword in the shorthand).
    pub origin: Option<BackgroundBox>,
    /// `background-attachment` for this layer.
    pub attachment: Option<BackgroundAttachment>,
    /// Per-layer blend keywords; the integrator maps them to core `BlendMode`.
    pub blend_mode: Vec<Arc<str>>,
}

impl fmt::Display for BackgroundLayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<String> = Vec::new();
        if let Some(c) = &self.color {
            parts.push(c.to_string());
        }
        if let Some(i) = &self.image {
            parts.push(i.to_string());
        }
        if let Some(p) = self.position {
            parts.push(p.to_string());
        }
        if let Some(s) = self.size {
            parts.push(format!("/ {s}"));
        }
        if let Some(r) = self.repeat {
            parts.push(r.to_string());
        }
        if let Some(a) = self.attachment {
            parts.push(a.to_string());
        }
        if let Some(o) = self.origin {
            parts.push(o.to_string());
        }
        if let Some(c) = self.clip {
            parts.push(c.to_string());
        }
        f.write_str(&parts.join(" "))
    }
}

/// A comma-separated background layer stack (G32).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BackgroundLayers(pub Vec<BackgroundLayer>);

impl BackgroundLayers {
    /// Wrap a list of layers.
    pub fn new(layers: Vec<BackgroundLayer>) -> Self {
        Self(layers)
    }

    /// Wrap a single layer.
    ///
    /// Renderer-pending (syntax-only 🔴): carried in `PropertyValue::custom`
    /// and checked by `background_tests.rs`; the background renderer will
    /// consume it once implemented.
    #[allow(dead_code)]
    pub fn single(layer: BackgroundLayer) -> Self {
        Self(vec![layer])
    }

    /// Borrow the layers in paint order (first = topmost).
    pub fn layers(&self) -> &[BackgroundLayer] {
        &self.0
    }

    /// No layers declared.
    ///
    /// Renderer-pending (syntax-only 🔴): carried in `PropertyValue::custom`
    /// and checked by `background_tests.rs`; the background renderer will
    /// consume it once implemented.
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Display for BackgroundLayers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rendered: Vec<String> = self.layers().iter().map(ToString::to_string).collect();
        f.write_str(&rendered.join(", "))
    }
}

/// One component of `background-size`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SizeComponent {
    Auto,
    Length(f32),
    Percentage(f32),
}

impl fmt::Display for SizeComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => f.write_str("auto"),
            Self::Length(v) => write!(f, "{v}px"),
            Self::Percentage(v) => write!(f, "{}%", v * 100.0),
        }
    }
}

/// Raster fit mode for `background-size: cover` / `contain` (G28).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundFit {
    Cover,
    Contain,
}

impl fmt::Display for BackgroundFit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Cover => "cover",
            Self::Contain => "contain",
        })
    }
}

/// `background-size` (G28): keywords or a width/height pair.
///
/// `fit` is separate from the explicit components so `cover` and `contain`
/// never collapse into the same value (the renderer still has to implement
/// the raster scaling — this type only carries the intent).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackgroundSize {
    pub fit: Option<BackgroundFit>,
    pub width: SizeComponent,
    pub height: SizeComponent,
}

impl BackgroundSize {
    /// CSS initial value (`auto auto`, no fit keyword).
    pub const AUTO: Self = Self {
        fit: None,
        width: SizeComponent::Auto,
        height: SizeComponent::Auto,
    };
    /// `cover`.
    pub const COVER: Self = Self {
        fit: Some(BackgroundFit::Cover),
        width: SizeComponent::Auto,
        height: SizeComponent::Auto,
    };
    /// `contain`.
    pub const CONTAIN: Self = Self {
        fit: Some(BackgroundFit::Contain),
        width: SizeComponent::Auto,
        height: SizeComponent::Auto,
    };
    /// Explicit width/height.
    pub fn new(width: SizeComponent, height: SizeComponent) -> Self {
        Self {
            fit: None,
            width,
            height,
        }
    }
}

impl Default for BackgroundSize {
    fn default() -> Self {
        Self::AUTO
    }
}

impl fmt::Display for BackgroundSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.fit {
            Some(fit) => write!(f, "{fit}"),
            None => write!(f, "{} {}", self.width, self.height),
        }
    }
}

/// A single-axis tiling mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatMode {
    Repeat,
    Space,
    Round,
    NoRepeat,
}

impl fmt::Display for RepeatMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Repeat => "repeat",
            Self::Space => "space",
            Self::Round => "round",
            Self::NoRepeat => "no-repeat",
        })
    }
}

/// `background-repeat` (G29), split into x and y axes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackgroundRepeat {
    pub x: RepeatMode,
    pub y: RepeatMode,
}

impl BackgroundRepeat {
    /// CSS initial value.
    pub const REPEAT: Self = Self {
        x: RepeatMode::Repeat,
        y: RepeatMode::Repeat,
    };
    /// Two-axis constructor.
    pub fn new(x: RepeatMode, y: RepeatMode) -> Self {
        Self { x, y }
    }
}

impl Default for BackgroundRepeat {
    fn default() -> Self {
        Self::REPEAT
    }
}

impl fmt::Display for BackgroundRepeat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.x == self.y {
            write!(f, "{}", self.x)
        } else {
            write!(f, "{} {}", self.x, self.y)
        }
    }
}

/// `background-clip` / `background-origin` (G30).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundBox {
    Border,
    Padding,
    Content,
}

impl fmt::Display for BackgroundBox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Border => "border-box",
            Self::Padding => "padding-box",
            Self::Content => "content-box",
        })
    }
}

/// `background-attachment` (G30).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundAttachment {
    Scroll,
    Fixed,
    Local,
}

impl fmt::Display for BackgroundAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Scroll => "scroll",
            Self::Fixed => "fixed",
            Self::Local => "local",
        })
    }
}

/// `background-blend-mode` value; keywords are kept verbatim (lowercased) and
/// the integrator maps them onto core `BlendMode` (G31).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BackgroundBlendModes(pub Vec<Arc<str>>);

impl fmt::Display for BackgroundBlendModes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts: Vec<&str> = self.0.iter().map(|s| s.as_ref()).collect();
        f.write_str(&parts.join(", "))
    }
}

/// CSS blend keywords accepted by the parser (29 core modes + `normal` alias).
/// Kept here so an unknown keyword is a hard error, never a silent no-op.
pub const BLEND_KEYWORDS: &[&str] = &[
    "normal",
    "clear",
    "src",
    "dst",
    "src-over",
    "dst-over",
    "src-in",
    "dst-in",
    "src-out",
    "dst-out",
    "src-atop",
    "dst-atop",
    "xor",
    "plus",
    "plus-lighter",
    "add",
    "modulate",
    "multiply",
    "screen",
    "overlay",
    "darken",
    "lighten",
    "color-dodge",
    "color-burn",
    "hard-light",
    "soft-light",
    "difference",
    "exclusion",
    "hue",
    "saturation",
    "color",
    "luminosity",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angles_normalize_and_convert_units() {
        assert_eq!(
            Angle::from_degrees(90.0).radians,
            std::f32::consts::FRAC_PI_2
        );
        assert_eq!(Angle::from_turns(0.5), Angle::from_degrees(180.0));
        assert_eq!(Angle::from_degrees(360.0), Angle::ZERO);
        assert_eq!(Angle::from_degrees(-90.0), Angle::from_degrees(270.0));
        assert_eq!(Angle::from_degrees(90.0).to_string(), "90deg");
    }

    #[test]
    fn gradient_display_uses_canonical_syntax() {
        let g = Gradient::linear(
            Angle::from_degrees(90.0),
            vec![
                ColorStop::at(
                    GradientColor::token("accent_fill"),
                    StopPosition::Percentage(0.0),
                ),
                ColorStop::at(GradientColor::transparent(), StopPosition::Percentage(1.0)),
            ],
        );
        assert_eq!(
            g.to_string(),
            "linear-gradient(90deg, @accent_fill 0%, #00000000 100%)"
        );
        assert!(g.clone().repeating().to_string().contains("repeating-"));
    }

    #[test]
    fn anchor_keywords_map_to_nine_points_and_percentage_pairs() {
        assert_eq!(
            AnchorPoint::from_keywords("top", Some("left")),
            Some(AnchorPoint::TopLeft)
        );
        assert_eq!(
            AnchorPoint::from_keywords("center", None),
            Some(AnchorPoint::Center)
        );
        assert_eq!(AnchorPoint::from_keywords("top", Some("bottom")), None);
        assert_eq!(
            BackgroundPosition::from_anchor(AnchorPoint::TopLeft),
            BackgroundPosition::new(
                PositionComponent::Percentage(0.0),
                PositionComponent::Percentage(0.0)
            )
        );
    }
}
