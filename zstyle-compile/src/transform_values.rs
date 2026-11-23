//! Reusable value types for the transform domain (design spec WP2, gaps G14–G22).
//!
//! # Why these types live here and not in `zephyra-core`
//!
//! This agent owns only new files under `zstyle-compile`, so the types are carried
//! through the existing [`zephyra_core::property::PropertyValue::custom`] channel.
//! Every type below is `Clone + PartialEq + Send + Sync + 'static`, which is exactly
//! what `PropertyValue::custom` requires; the integrator only adds the property
//! keys, map rows, a single dispatch line, and (for the renderer-pending subset)
//! style getters. No change to `property.rs` is needed.
//!
//! # Renderer dependency is real — do not advertise pixels here
//!
//! - [`Translate2D`] / [`Scale2D`] (G14/G15) are 🟢 compiler-only sugar: the
//!   existing `TRANSLATE_X/Y` and `SCALE_X/Y` keys already have paint consumption,
//!   so `as_split()` / `as_split_px()` let the integrator expand them immediately.
//! - [`Rotate`], [`Skew`], [`TransformOrigin`], [`Transform`] (G16–G19) are 🔴
//!   RENDERER-PENDING: this module stores exact declarative data (radians, DIP or
//!   percent, anchor or point), but `Quad` has no transform matrix/pivot field yet.
//!   Parsing and equality/diff work today; visible rotation/skew/pivot does not.

use zephyra_core::layout::Anchor;

/// An angle, always stored in **radians**.
///
/// CSS-style units are converted at parse time (see `value_ext_transform`), so no
/// downstream consumer ever has to ask "is this deg or rad?". A plain number is
/// deliberately *not* an angle here: `rotate: 30` is an error, not a guess.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Angle(f32);

impl Angle {
    /// Zero radians.
    pub(crate) const ZERO: Self = Self(0.0);

    /// Build from radians (the canonical representation, e.g. `text-rotation`).
    pub(crate) const fn from_radians(radians: f32) -> Self {
        Self(radians)
    }

    /// Build from degrees (`30deg` → `π/6`).
    pub(crate) fn from_degrees(degrees: f32) -> Self {
        Self(degrees.to_radians())
    }

    /// Build from turns (`0.5turn` → `π`).
    pub(crate) fn from_turns(turns: f32) -> Self {
        Self(turns * std::f32::consts::TAU)
    }

    /// Value in radians.
    pub(crate) const fn radians(self) -> f32 {
        self.0
    }

    /// Value in degrees (useful for diagnostics and for a future shader API).
    pub(crate) fn degrees(self) -> f32 {
        self.0.to_degrees()
    }
}

/// One translate component: a DIP length or a fraction of the reference size.
///
/// `Percent(0.25)` means 25%, matching cssparser's `unit_value` convention. Keeping
/// the unit (instead of resolving to a float immediately) is required because a
/// percentage translate needs the element size, which the compiler does not have.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum TransformLength {
    /// Absolute DIP (`8px`, or a bare `8` per zstyle's length convention).
    Px(f32),
    /// Fraction of the reference axis (`50%` → `0.5`).
    Percent(f32),
}

impl TransformLength {
    /// Zero DIP.
    pub(crate) const fn zero() -> Self {
        Self::Px(0.0)
    }

    /// 50% — the default for the omitted axis of `transform-origin`.
    pub(crate) const fn center() -> Self {
        Self::Percent(0.5)
    }

    /// Absolute DIP length.
    pub(crate) const fn px(value: f32) -> Self {
        Self::Px(value)
    }

    /// Fractional percentage (callers pass `0.5` for `50%`).
    pub(crate) const fn percent(fraction: f32) -> Self {
        Self::Percent(fraction)
    }

    /// Resolve against a reference size in DIP (the element width for x, height for y).
    pub(crate) fn resolve(self, reference: f32) -> f32 {
        match self {
            Self::Px(value) => value,
            Self::Percent(fraction) => fraction * reference,
        }
    }

    /// Absolute part, if this length was written in DIP.
    pub(crate) fn as_px(self) -> Option<f32> {
        match self {
            Self::Px(value) => Some(value),
            Self::Percent(_) => None,
        }
    }

    /// Fraction, if this length was written as a percentage.
    pub(crate) fn as_percent(self) -> Option<f32> {
        match self {
            Self::Percent(fraction) => Some(fraction),
            Self::Px(_) => None,
        }
    }
}

/// `translate: dx dy` shorthand (G14, 🟢 compiler-only).
///
/// One value means `dy = 0px`, matching CSS. Both axes keep their own unit so a
/// subsequent percentage on either axis can be resolved by the renderer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Translate2D {
    pub(crate) dx: TransformLength,
    pub(crate) dy: TransformLength,
}

impl Translate2D {
    pub(crate) const fn new(dx: TransformLength, dy: TransformLength) -> Self {
        Self { dx, dy }
    }

    /// `translate: 8px` → `(8px, 0px)`.
    pub(crate) const fn x_only(dx: TransformLength) -> Self {
        Self {
            dx,
            dy: TransformLength::zero(),
        }
    }

    /// Split into the two already-authoritative keys (`TRANSLATE_X`, `TRANSLATE_Y`)
    /// so the 🟢 sugar can be expanded without any renderer work.
    pub(crate) const fn as_split(self) -> (TransformLength, TransformLength) {
        (self.dx, self.dy)
    }

    /// Split into plain DIP values; percentages resolve against `(width, height)`.
    pub(crate) fn as_split_px(self, size: (f32, f32)) -> (f32, f32) {
        (self.dx.resolve(size.0), self.dy.resolve(size.1))
    }
}

/// `scale: x y` shorthand (G15, 🟢 compiler-only).
///
/// Non-positive and non-finite factors are replaced by `1.0`: negative scaling would
/// mean mirroring, which none of the four zstyle primitives define, and NaN would
/// make vertices disappear. This is the same sanitization the existing `SCALE_X/Y`
/// keys apply at paint time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Scale2D {
    pub(crate) x: f32,
    pub(crate) y: f32,
}

fn sanitize_factor(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

impl Scale2D {
    pub(crate) fn new(x: f32, y: f32) -> Self {
        Self {
            x: sanitize_factor(x),
            y: sanitize_factor(y),
        }
    }

    /// `scale: 1.1` → `(1.1, 1.1)`.
    pub(crate) fn uniform(factor: f32) -> Self {
        Self::new(factor, factor)
    }

    /// Split into the already-authoritative `SCALE_X` / `SCALE_Y` values.
    pub(crate) const fn as_split(self) -> (f32, f32) {
        (self.x, self.y)
    }
}

/// `rotate: <angle>` (G16, 🔴 RENDERER-PENDING).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rotate {
    pub(crate) angle: Angle,
}

impl Rotate {
    pub(crate) const fn new(angle: Angle) -> Self {
        Self { angle }
    }
}

/// `skew-x` / `skew-y` (G17, 🔴 RENDERER-PENDING).
///
/// Both keys carry the same type; the axis actually set by the stylesheet is the
/// non-zero one, and the other axis is `Angle::ZERO`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Skew {
    pub(crate) x: Angle,
    pub(crate) y: Angle,
}

impl Skew {
    /// A skew on the x axis only (`skew-x: 10deg`).
    pub(crate) const fn x(angle: Angle) -> Self {
        Self {
            x: angle,
            y: Angle::ZERO,
        }
    }

    /// A skew on the y axis only (`skew-y: 10deg`).
    pub(crate) const fn y(angle: Angle) -> Self {
        Self {
            x: Angle::ZERO,
            y: angle,
        }
    }
}

/// `transform-origin` (G18, 🔴 RENDERER-PENDING).
///
/// The 9-point keyword form reuses core's [`Anchor`] vocabulary (the same nine
/// keywords `anchor:` accepts); the numeric form keeps DIP/percent components
/// because the compiler does not know the element size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum TransformOrigin {
    /// `center`, `left top`, `bottom-right`, …
    Anchor(Anchor),
    /// `50% 20%`, `8px 12px`, `left 20px`, …
    Point {
        x: TransformLength,
        y: TransformLength,
    },
}

impl TransformOrigin {
    /// CSS initial value.
    pub(crate) const CENTER: Self = Self::Anchor(Anchor::Center);

    /// Normalized pivot `(0..1, 0..1)` for a given element size in DIP.
    ///
    /// A zero-sized axis falls back to 0.5: there is no meaningful pivot on an axis
    /// of length zero, and dividing by zero would poison a future matrix with NaN.
    pub(crate) fn factors(self, size: (f32, f32)) -> (f32, f32) {
        let normalized = |reference: f32, length: TransformLength| {
            if reference > 0.0 {
                (length.resolve(reference) / reference).clamp(0.0, 1.0)
            } else {
                0.5
            }
        };
        match self {
            Self::Anchor(anchor) => anchor.factors(),
            Self::Point { x, y } => (normalized(size.0, x), normalized(size.1, y)),
        }
    }
}

/// One function inside a `transform:` list (G19, 🔴 RENDERER-PENDING).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum TransformFunction {
    Translate(Translate2D),
    Scale(Scale2D),
    Rotate(Angle),
    SkewX(Angle),
    SkewY(Angle),
}

/// `transform: translate(8px) rotate(30deg) scale(1.1)` (G19, 🔴).
///
/// Order is preserved: matrix composition is not commutative, so a `Vec` (not a
/// set) is part of the value's identity and therefore of `PartialEq`/diff.
/// `transform: none` is the empty list.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Transform {
    pub(crate) functions: Vec<TransformFunction>,
}

impl Transform {
    /// `transform: none`.
    pub(crate) fn none() -> Self {
        Self {
            functions: Vec::new(),
        }
    }

    pub(crate) fn new(functions: Vec<TransformFunction>) -> Self {
        Self { functions }
    }

    pub(crate) fn push(&mut self, function: TransformFunction) {
        self.functions.push(function);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.functions.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angle_units_are_normalized_to_radians() {
        let right = std::f32::consts::FRAC_PI_2;
        assert!((Angle::from_degrees(90.0).radians() - right).abs() < 1e-6);
        assert!((Angle::from_turns(0.25).radians() - right).abs() < 1e-6);
        assert_eq!(Angle::from_radians(right), Angle::from_degrees(90.0));
        assert!((Angle::from_degrees(180.0).degrees() - 180.0).abs() < 1e-4);
        assert_eq!(Angle::ZERO.radians(), 0.0);
    }

    #[test]
    fn transform_length_resolves_only_its_own_unit() {
        assert_eq!(TransformLength::px(8.0).resolve(200.0), 8.0);
        assert_eq!(TransformLength::percent(0.25).resolve(200.0), 50.0);
        assert_eq!(TransformLength::px(8.0).as_px(), Some(8.0));
        assert_eq!(TransformLength::px(8.0).as_percent(), None);
        assert_eq!(TransformLength::center().as_percent(), Some(0.5));
    }

    #[test]
    fn scale_sanitizes_non_positive_and_non_finite_factors() {
        assert_eq!(Scale2D::new(1.1, 0.9).as_split(), (1.1, 0.9));
        assert_eq!(Scale2D::uniform(1.05).as_split(), (1.05, 1.05));
        assert_eq!(Scale2D::new(0.0, -2.0).as_split(), (1.0, 1.0));
        assert_eq!(Scale2D::new(f32::NAN, f32::INFINITY).as_split(), (1.0, 1.0));
    }

    #[test]
    fn origin_factors_use_anchor_or_reference_size() {
        assert_eq!(TransformOrigin::CENTER.factors((100.0, 200.0)), (0.5, 0.5));
        assert_eq!(
            TransformOrigin::Anchor(Anchor::BottomRight).factors((100.0, 200.0)),
            (1.0, 1.0)
        );
        assert_eq!(
            TransformOrigin::Point {
                x: TransformLength::percent(0.5),
                y: TransformLength::px(50.0),
            }
            .factors((100.0, 200.0)),
            (0.5, 0.25)
        );
        // A zero-sized axis must never produce NaN.
        assert_eq!(
            TransformOrigin::Point {
                x: TransformLength::px(10.0),
                y: TransformLength::percent(1.0),
            }
            .factors((0.0, 0.0)),
            (0.5, 0.5)
        );
    }
}
