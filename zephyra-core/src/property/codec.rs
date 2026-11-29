//! Shared `PropertyValue` binary codec (WP-F).
//!
//! One codec, used by both compilers (`zstyle-compile` ZST1 encoder) and both
//! decoders (`zephyra-style` ZST1 decoder and compile-time baking). Values are
//! little-endian, length-delimited and fully boundary-checked on read: a reader
//! never panics on arbitrary bytes, it returns [`crate::property::codec::CodecError`].
//!
//! Strings are interned through [`crate::property::codec::StringTable`] so a style blob stores each
//! name once. Only **unregistered** `Custom` values are **unsupported**: a generic
//! type-erased `Any` has no stable binary identity, so encountering one during
//! compilation is a hard build error (C10), never a silent runtime downgrade.
//! The two closed enum payloads with a stable identity ([`crate::text::TextAlign`]
//! and [`crate::text::TextDirection`]) are registered under tags 26/27; their
//! discriminants mirror the single authority in `zstyle-compile/src/zst1_custom.rs`.

use std::collections::HashMap;
use std::sync::Arc;

use crate::core::{Color, CornerShape, Rect, UvRect};
use crate::decoration::{Decorations, Highlight, HighlightKind, InnerShadow, OuterShadow};
use crate::filter::{BlendMode, Filter, FilterChain, Material, MaterialParams};
use crate::layout::{
    AlignContent, AlignItems, AlignSelf, Anchor, Direction, FlexDirection, FlexWrap, MainAxisAlign,
    Overflow, Position,
};
use crate::paint::Layer;
use crate::property::PropertyValue;
use crate::text::{TextAlign, TextDirection};

/// Codec failure. Every variant is recoverable by the caller; none panics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodecError {
    /// Reader ran past the end of its slice.
    Eof,
    /// Unknown `PropertyValue` discriminant.
    UnknownValue(u8),
    /// Unknown discriminant inside a named sub-enum.
    UnknownVariant(&'static str, u8),
    /// String-table index out of range.
    BadString(u32),
    /// A value cannot be represented in a stable binary form.
    Unsupported(&'static str),
    /// Integer length does not fit the host address space.
    TooLarge,
}

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Eof => write!(f, "属性值字节流提前结束"),
            Self::UnknownValue(t) => write!(f, "未知 PropertyValue 标签 {t}"),
            Self::UnknownVariant(what, t) => write!(f, "未知 {what} 标签 {t}"),
            Self::BadString(i) => write!(f, "字符串表下标 {i} 越界"),
            Self::Unsupported(what) => write!(f, "无法序列化 {what}"),
            Self::TooLarge => write!(f, "长度超出本机地址空间"),
        }
    }
}

impl std::error::Error for CodecError {}

/// ZST1 tags for registered `PropertyValue::Custom` payload types.
///
/// Tags `0..=25` are the core's fixed `PropertyValue` variants; 26/27 are the
/// next free tags. The one-byte discriminants written below mirror the single
/// authority in `zstyle-compile/src/zst1_custom.rs`; the tests at the bottom of
/// this module assert the exact wire bytes so a future enum variant cannot
/// silently renumber the format on either side.
pub const CUSTOM_TAG_TEXT_ALIGN: u8 = 26;
pub const CUSTOM_TAG_TEXT_DIRECTION: u8 = 27;

/// Deterministic, insertion-ordered string interner.
///
/// `intern` appends on first sight; `get` is a plain table lookup. Decoders
/// keep the same table so a decoded `StaticStr` is a `'static` borrow of a
/// leaked string — the once-per-load leak matches `zypui::decode`.
#[derive(Debug, Default, Clone)]
pub struct StringTable {
    strings: Vec<&'static str>,
    by_str: HashMap<&'static str, u32>,
}

impl StringTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Intern a string, returning its stable index.
    pub fn intern(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.by_str.get(s) {
            return i;
        }
        let leaked: &'static str = Box::leak(s.to_string().into_boxed_str());
        let i = self.strings.len() as u32;
        self.strings.push(leaked);
        self.by_str.insert(leaked, i);
        i
    }

    /// Resolve an index.
    pub fn get(&self, i: u32) -> Result<&'static str, CodecError> {
        self.strings
            .get(i as usize)
            .copied()
            .ok_or(CodecError::BadString(i))
    }

    /// All interned strings, in index order.
    pub fn strings(&self) -> &[&'static str] {
        &self.strings
    }

    /// Build a table from a previously serialized string list.
    pub fn from_strings(strings: Vec<&'static str>) -> Self {
        let mut by_str = HashMap::with_capacity(strings.len());
        for (i, s) in strings.iter().enumerate() {
            by_str.insert(*s, i as u32);
        }
        Self { strings, by_str }
    }
}

/// Append-only binary writer (the interner is owned by the caller so the same
/// table also serves rule selectors and property names).
#[derive(Debug, Default)]
pub struct ValueWriter {
    pub out: Vec<u8>,
}

impl ValueWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn u8(&mut self, v: u8) {
        self.out.push(v);
    }

    pub fn u16(&mut self, v: u16) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u32(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    pub fn i32(&mut self, v: i32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    pub fn f32(&mut self, v: f32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    pub fn bytes(&mut self, b: &[u8]) {
        self.out.extend_from_slice(b);
    }

    /// Write one value; all string payloads are interned into `strings`.
    pub fn value(
        &mut self,
        v: &PropertyValue,
        strings: &mut StringTable,
    ) -> Result<(), CodecError> {
        match v {
            PropertyValue::Float(x) => {
                self.u8(0);
                self.f32(*x);
            }
            PropertyValue::Int(x) => {
                self.u8(1);
                self.i32(*x);
            }
            PropertyValue::Bool(x) => {
                self.u8(2);
                self.u8(u8::from(*x));
            }
            PropertyValue::Str(s) => {
                self.u8(3);
                self.u32(strings.intern(s.as_ref()));
            }
            PropertyValue::StaticStr(s) => {
                self.u8(4);
                self.u32(strings.intern(s));
            }
            PropertyValue::Color(c) => {
                self.u8(5);
                self.color(c);
            }
            PropertyValue::Direction(x) => {
                self.u8(6);
                self.u8(match x {
                    Direction::Horizontal => 0,
                    Direction::Vertical => 1,
                });
            }
            PropertyValue::CrossAlign(x) => {
                self.u8(7);
                self.u8(match x {
                    AlignItems::Stretch => 0,
                    AlignItems::Start => 1,
                    AlignItems::Center => 2,
                    AlignItems::End => 3,
                });
            }
            PropertyValue::MainAlign(x) => {
                self.u8(8);
                self.u8(match x {
                    MainAxisAlign::Start => 0,
                    MainAxisAlign::Center => 1,
                    MainAxisAlign::End => 2,
                    MainAxisAlign::SpaceBetween => 3,
                    MainAxisAlign::SpaceAround => 4,
                    MainAxisAlign::SpaceEvenly => 5,
                });
            }
            PropertyValue::AlignContent(x) => {
                self.u8(9);
                self.u8(match x {
                    AlignContent::Stretch => 0,
                    AlignContent::Start => 1,
                    AlignContent::Center => 2,
                    AlignContent::End => 3,
                    AlignContent::SpaceBetween => 4,
                    AlignContent::SpaceAround => 5,
                    AlignContent::SpaceEvenly => 6,
                });
            }
            PropertyValue::AlignSelf(x) => {
                self.u8(10);
                self.u8(match x {
                    AlignSelf::Auto => 0,
                    AlignSelf::Stretch => 1,
                    AlignSelf::Start => 2,
                    AlignSelf::Center => 3,
                    AlignSelf::End => 4,
                });
            }
            PropertyValue::FlexWrap(x) => {
                self.u8(11);
                self.u8(match x {
                    FlexWrap::NoWrap => 0,
                    FlexWrap::Wrap => 1,
                    FlexWrap::WrapReverse => 2,
                });
            }
            PropertyValue::FlexDirection(x) => {
                self.u8(12);
                self.u8(match x {
                    FlexDirection::Row => 0,
                    FlexDirection::RowReverse => 1,
                    FlexDirection::Column => 2,
                    FlexDirection::ColumnReverse => 3,
                });
            }
            PropertyValue::Layer(x) => {
                self.u8(13);
                self.u8(match x {
                    Layer::Background => 0,
                    Layer::Content => 1,
                    Layer::Overlay => 2,
                    Layer::Popup => 3,
                });
            }
            PropertyValue::Position(x) => {
                self.u8(14);
                self.u8(match x {
                    Position::Flow => 0,
                    Position::Parent => 1,
                    Position::Root => 2,
                });
            }
            PropertyValue::Overflow(x) => {
                self.u8(15);
                self.u8(match x {
                    Overflow::Visible => 0,
                    Overflow::Hidden => 1,
                    Overflow::Scroll => 2,
                    Overflow::Auto => 3,
                });
            }
            PropertyValue::Anchor(x) => {
                self.u8(16);
                self.u8(match x {
                    Anchor::TopLeft => 0,
                    Anchor::TopCenter => 1,
                    Anchor::TopRight => 2,
                    Anchor::CenterLeft => 3,
                    Anchor::Center => 4,
                    Anchor::CenterRight => 5,
                    Anchor::BottomLeft => 6,
                    Anchor::BottomCenter => 7,
                    Anchor::BottomRight => 8,
                });
            }
            PropertyValue::Filter(chain) => {
                self.u8(17);
                let filters = chain.filters();
                self.u32(filters.len() as u32);
                for f in filters {
                    self.filter(f);
                }
            }
            PropertyValue::BlendMode(x) => {
                self.u8(18);
                self.u8(blend_tag(x));
            }
            PropertyValue::Material(x) => {
                self.u8(19);
                self.u8(match x {
                    Material::Solid => 0,
                    Material::Frosted => 1,
                    Material::Glass => 2,
                    Material::GlassRefract => 3,
                });
            }
            PropertyValue::MaterialParams(p) => {
                self.u8(20);
                for opt in [p.amount, p.bezel, p.dispersion, p.ior] {
                    match opt {
                        Some(v) => {
                            self.u8(1);
                            self.f32(v);
                        }
                        None => self.u8(0),
                    }
                }
            }
            PropertyValue::Decorations(d) => {
                self.u8(21);
                self.decorations(d);
            }
            PropertyValue::UvRect(r) => {
                self.u8(22);
                self.rect_f32(r.x, r.y, r.width, r.height);
            }
            PropertyValue::CornerShape(s) => {
                self.u8(23);
                self.f32(s.k);
            }
            PropertyValue::Rect(r) => {
                self.u8(24);
                self.rect_f32(r.x, r.y, r.width, r.height);
            }
            PropertyValue::Resource(k) => {
                self.u8(25);
                self.u32(strings.intern(k.as_ref()));
            }
            PropertyValue::Custom { inner, .. } => {
                // Stable, closed-vocabulary payloads get the registered one-byte
                // discriminants from `zstyle-compile/src/zst1_custom.rs` (the
                // single authority; kept in sync by the wire-byte parity tests).
                if let Some(a) = (**inner).downcast_ref::<TextAlign>() {
                    self.u8(CUSTOM_TAG_TEXT_ALIGN);
                    self.u8(match a {
                        TextAlign::Left => 0,
                        TextAlign::Center => 1,
                        TextAlign::Right => 2,
                        TextAlign::Justify => 3,
                    });
                } else if let Some(d) = (**inner).downcast_ref::<TextDirection>() {
                    self.u8(CUSTOM_TAG_TEXT_DIRECTION);
                    self.u8(match d {
                        TextDirection::Auto => 0,
                        TextDirection::Ltr => 1,
                        TextDirection::Rtl => 2,
                    });
                } else {
                    // Unknown `Any` still has no stable identity: hard error,
                    // never a silent runtime downgrade.
                    return Err(CodecError::Unsupported("PropertyValue::Custom"));
                }
            }
        }
        Ok(())
    }

    fn color(&mut self, c: &Color) {
        self.f32(c.r);
        self.f32(c.g);
        self.f32(c.b);
        self.f32(c.a);
    }

    fn rect_f32(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.f32(x);
        self.f32(y);
        self.f32(w);
        self.f32(h);
    }

    fn filter(&mut self, f: &Filter) {
        match f {
            Filter::Blur { sigma_x, sigma_y } => {
                self.u8(0);
                self.f32(*sigma_x);
                self.f32(*sigma_y);
            }
            Filter::DropShadow {
                color,
                offset,
                sigma,
            } => {
                self.u8(1);
                self.color(color);
                self.f32(offset.x);
                self.f32(offset.y);
                self.f32(*sigma);
            }
            Filter::PixelOffset { amount, bezel } => {
                self.u8(2);
                self.f32(*amount);
                self.f32(*bezel);
            }
            Filter::Refraction {
                strength,
                bezel,
                dispersion,
                ior,
            } => {
                self.u8(3);
                self.f32(*strength);
                self.f32(*bezel);
                self.f32(*dispersion);
                self.f32(*ior);
            }
            Filter::Lens {
                refraction_height,
                refraction_amount,
            } => {
                self.u8(4);
                self.f32(*refraction_height);
                self.f32(*refraction_amount);
            }
            Filter::BackdropBlur { sigma } => {
                self.u8(5);
                self.f32(*sigma);
            }
        }
    }

    fn decorations(&mut self, d: &Decorations) {
        match &d.highlight {
            None => self.u8(0),
            Some(h) => {
                self.u8(1);
                self.highlight(h);
            }
        }
        match &d.shadow {
            None => self.u8(0),
            Some(s) => {
                self.u8(1);
                self.outer_shadow(s);
            }
        }
        match &d.inner_shadow {
            None => self.u8(0),
            Some(s) => {
                self.u8(1);
                self.inner_shadow(s);
            }
        }
    }

    fn highlight(&mut self, h: &Highlight) {
        self.f32(h.width);
        self.f32(h.blur_radius);
        self.color(&h.color);
        self.f32(h.alpha);
        self.u8(blend_tag(&h.blend));
        self.u8(match h.kind {
            HighlightKind::Plain => 0,
            HighlightKind::Directional => 1,
            HighlightKind::Ambient => 2,
        });
        self.f32(h.angle_deg);
        self.f32(h.falloff);
        self.f32(h.ambient_intensity);
    }

    fn outer_shadow(&mut self, s: &OuterShadow) {
        self.f32(s.radius);
        self.f32(s.offset.x);
        self.f32(s.offset.y);
        self.color(&s.color);
        self.f32(s.alpha);
        self.u8(u8::from(s.hollow_inside));
    }

    fn inner_shadow(&mut self, s: &InnerShadow) {
        self.f32(s.radius);
        self.f32(s.offset.x);
        self.f32(s.offset.y);
        self.color(&s.color);
        self.f32(s.alpha);
    }
}

fn blend_tag(b: &BlendMode) -> u8 {
    match b {
        BlendMode::Clear => 0,
        BlendMode::Src => 1,
        BlendMode::Dst => 2,
        BlendMode::SrcOver => 3,
        BlendMode::DstOver => 4,
        BlendMode::SrcIn => 5,
        BlendMode::DstIn => 6,
        BlendMode::SrcOut => 7,
        BlendMode::DstOut => 8,
        BlendMode::SrcATop => 9,
        BlendMode::DstATop => 10,
        BlendMode::Xor => 11,
        BlendMode::Plus => 12,
        BlendMode::Modulate => 13,
        BlendMode::Screen => 14,
        BlendMode::Overlay => 15,
        BlendMode::Darken => 16,
        BlendMode::Lighten => 17,
        BlendMode::ColorDodge => 18,
        BlendMode::ColorBurn => 19,
        BlendMode::HardLight => 20,
        BlendMode::SoftLight => 21,
        BlendMode::Difference => 22,
        BlendMode::Exclusion => 23,
        BlendMode::Multiply => 24,
        BlendMode::Hue => 25,
        BlendMode::Saturation => 26,
        BlendMode::Color => 27,
        BlendMode::Luminosity => 28,
    }
}

fn blend_from(tag: u8) -> Result<BlendMode, CodecError> {
    Ok(match tag {
        0 => BlendMode::Clear,
        1 => BlendMode::Src,
        2 => BlendMode::Dst,
        3 => BlendMode::SrcOver,
        4 => BlendMode::DstOver,
        5 => BlendMode::SrcIn,
        6 => BlendMode::DstIn,
        7 => BlendMode::SrcOut,
        8 => BlendMode::DstOut,
        9 => BlendMode::SrcATop,
        10 => BlendMode::DstATop,
        11 => BlendMode::Xor,
        12 => BlendMode::Plus,
        13 => BlendMode::Modulate,
        14 => BlendMode::Screen,
        15 => BlendMode::Overlay,
        16 => BlendMode::Darken,
        17 => BlendMode::Lighten,
        18 => BlendMode::ColorDodge,
        19 => BlendMode::ColorBurn,
        20 => BlendMode::HardLight,
        21 => BlendMode::SoftLight,
        22 => BlendMode::Difference,
        23 => BlendMode::Exclusion,
        24 => BlendMode::Multiply,
        25 => BlendMode::Hue,
        26 => BlendMode::Saturation,
        27 => BlendMode::Color,
        28 => BlendMode::Luminosity,
        t => return Err(CodecError::UnknownVariant("BlendMode", t)),
    })
}

/// Bounds-checked reader. `p` always advances only after a successful read.
pub struct ValueReader<'a> {
    pub bytes: &'a [u8],
    pub pos: usize,
    pub strings: &'a StringTable,
}

impl<'a> ValueReader<'a> {
    pub fn new(bytes: &'a [u8], strings: &'a StringTable) -> Self {
        Self {
            bytes,
            pos: 0,
            strings,
        }
    }

    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    pub fn u8(&mut self) -> Result<u8, CodecError> {
        let b = *self.bytes.get(self.pos).ok_or(CodecError::Eof)?;
        self.pos += 1;
        Ok(b)
    }

    /// Consume `n` bytes with a bounds check.
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        let end = self.pos.checked_add(n).ok_or(CodecError::TooLarge)?;
        let slice = self.bytes.get(self.pos..end).ok_or(CodecError::Eof)?;
        self.pos = end;
        Ok(slice)
    }

    pub fn u16(&mut self) -> Result<u16, CodecError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    pub fn u32(&mut self) -> Result<u32, CodecError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn i32(&mut self) -> Result<i32, CodecError> {
        Ok(self.u32()? as i32)
    }

    pub fn f32(&mut self) -> Result<f32, CodecError> {
        Ok(f32::from_bits(self.u32()?))
    }

    pub fn string(&mut self) -> Result<&'static str, CodecError> {
        let i = self.u32()?;
        self.strings.get(i)
    }

    pub fn value(&mut self) -> Result<PropertyValue, CodecError> {
        Ok(match self.u8()? {
            0 => PropertyValue::Float(self.f32()?),
            1 => PropertyValue::Int(self.i32()?),
            2 => PropertyValue::Bool(self.u8()? != 0),
            3 => PropertyValue::Str(Arc::from(self.string()?)),
            4 => PropertyValue::StaticStr(self.string()?),
            5 => PropertyValue::Color(self.color()?),
            6 => PropertyValue::Direction(match self.u8()? {
                0 => Direction::Horizontal,
                1 => Direction::Vertical,
                t => return Err(CodecError::UnknownVariant("Direction", t)),
            }),
            7 => PropertyValue::CrossAlign(match self.u8()? {
                0 => AlignItems::Stretch,
                1 => AlignItems::Start,
                2 => AlignItems::Center,
                3 => AlignItems::End,
                t => return Err(CodecError::UnknownVariant("AlignItems", t)),
            }),
            8 => PropertyValue::MainAlign(match self.u8()? {
                0 => MainAxisAlign::Start,
                1 => MainAxisAlign::Center,
                2 => MainAxisAlign::End,
                3 => MainAxisAlign::SpaceBetween,
                4 => MainAxisAlign::SpaceAround,
                5 => MainAxisAlign::SpaceEvenly,
                t => return Err(CodecError::UnknownVariant("MainAxisAlign", t)),
            }),
            9 => PropertyValue::AlignContent(match self.u8()? {
                0 => AlignContent::Stretch,
                1 => AlignContent::Start,
                2 => AlignContent::Center,
                3 => AlignContent::End,
                4 => AlignContent::SpaceBetween,
                5 => AlignContent::SpaceAround,
                6 => AlignContent::SpaceEvenly,
                t => return Err(CodecError::UnknownVariant("AlignContent", t)),
            }),
            10 => PropertyValue::AlignSelf(match self.u8()? {
                0 => AlignSelf::Auto,
                1 => AlignSelf::Stretch,
                2 => AlignSelf::Start,
                3 => AlignSelf::Center,
                4 => AlignSelf::End,
                t => return Err(CodecError::UnknownVariant("AlignSelf", t)),
            }),
            11 => PropertyValue::FlexWrap(match self.u8()? {
                0 => FlexWrap::NoWrap,
                1 => FlexWrap::Wrap,
                2 => FlexWrap::WrapReverse,
                t => return Err(CodecError::UnknownVariant("FlexWrap", t)),
            }),
            12 => PropertyValue::FlexDirection(match self.u8()? {
                0 => FlexDirection::Row,
                1 => FlexDirection::RowReverse,
                2 => FlexDirection::Column,
                3 => FlexDirection::ColumnReverse,
                t => return Err(CodecError::UnknownVariant("FlexDirection", t)),
            }),
            13 => PropertyValue::Layer(match self.u8()? {
                0 => Layer::Background,
                1 => Layer::Content,
                2 => Layer::Overlay,
                3 => Layer::Popup,
                t => return Err(CodecError::UnknownVariant("Layer", t)),
            }),
            14 => PropertyValue::Position(match self.u8()? {
                0 => Position::Flow,
                1 => Position::Parent,
                2 => Position::Root,
                t => return Err(CodecError::UnknownVariant("Position", t)),
            }),
            15 => PropertyValue::Overflow(match self.u8()? {
                0 => Overflow::Visible,
                1 => Overflow::Hidden,
                2 => Overflow::Scroll,
                3 => Overflow::Auto,
                t => return Err(CodecError::UnknownVariant("Overflow", t)),
            }),
            16 => PropertyValue::Anchor(match self.u8()? {
                0 => Anchor::TopLeft,
                1 => Anchor::TopCenter,
                2 => Anchor::TopRight,
                3 => Anchor::CenterLeft,
                4 => Anchor::Center,
                5 => Anchor::CenterRight,
                6 => Anchor::BottomLeft,
                7 => Anchor::BottomCenter,
                8 => Anchor::BottomRight,
                t => return Err(CodecError::UnknownVariant("Anchor", t)),
            }),
            17 => {
                let n = self.u32()?;
                let mut filters = Vec::with_capacity((n as usize).min(4096));
                for _ in 0..n {
                    filters.push(self.filter()?);
                }
                PropertyValue::Filter(FilterChain::new(filters))
            }
            18 => PropertyValue::BlendMode(blend_from(self.u8()?)?),
            19 => PropertyValue::Material(match self.u8()? {
                0 => Material::Solid,
                1 => Material::Frosted,
                2 => Material::Glass,
                3 => Material::GlassRefract,
                t => return Err(CodecError::UnknownVariant("Material", t)),
            }),
            20 => {
                let amount = self.opt_f32()?;
                let bezel = self.opt_f32()?;
                let dispersion = self.opt_f32()?;
                let ior = self.opt_f32()?;
                PropertyValue::MaterialParams(MaterialParams {
                    amount,
                    bezel,
                    dispersion,
                    ior,
                })
            }
            21 => PropertyValue::Decorations(self.decorations()?),
            22 => PropertyValue::UvRect(self.uv_rect()?),
            23 => PropertyValue::CornerShape(CornerShape::superellipse(self.f32()?)),
            24 => PropertyValue::Rect(self.rect()?),
            25 => PropertyValue::Resource(Arc::from(self.string()?)),
            CUSTOM_TAG_TEXT_ALIGN => PropertyValue::custom(match self.u8()? {
                0 => TextAlign::Left,
                1 => TextAlign::Center,
                2 => TextAlign::Right,
                3 => TextAlign::Justify,
                t => return Err(CodecError::UnknownVariant("TextAlign", t)),
            }),
            CUSTOM_TAG_TEXT_DIRECTION => PropertyValue::custom(match self.u8()? {
                0 => TextDirection::Auto,
                1 => TextDirection::Ltr,
                2 => TextDirection::Rtl,
                t => return Err(CodecError::UnknownVariant("TextDirection", t)),
            }),
            t => return Err(CodecError::UnknownValue(t)),
        })
    }

    fn color(&mut self) -> Result<Color, CodecError> {
        Ok(Color::rgba(
            self.f32()?,
            self.f32()?,
            self.f32()?,
            self.f32()?,
        ))
    }

    fn opt_f32(&mut self) -> Result<Option<f32>, CodecError> {
        Ok(if self.u8()? == 0 {
            None
        } else {
            Some(self.f32()?)
        })
    }

    fn rect(&mut self) -> Result<Rect, CodecError> {
        Ok(Rect::new(
            self.f32()?,
            self.f32()?,
            self.f32()?,
            self.f32()?,
        ))
    }

    fn uv_rect(&mut self) -> Result<UvRect, CodecError> {
        Ok(UvRect::new(
            self.f32()?,
            self.f32()?,
            self.f32()?,
            self.f32()?,
        ))
    }

    fn filter(&mut self) -> Result<Filter, CodecError> {
        Ok(match self.u8()? {
            0 => Filter::Blur {
                sigma_x: self.f32()?,
                sigma_y: self.f32()?,
            },
            1 => Filter::DropShadow {
                color: self.color()?,
                offset: crate::core::Point::new(self.f32()?, self.f32()?),
                sigma: self.f32()?,
            },
            2 => Filter::PixelOffset {
                amount: self.f32()?,
                bezel: self.f32()?,
            },
            3 => Filter::Refraction {
                strength: self.f32()?,
                bezel: self.f32()?,
                dispersion: self.f32()?,
                ior: self.f32()?,
            },
            4 => Filter::Lens {
                refraction_height: self.f32()?,
                refraction_amount: self.f32()?,
            },
            5 => Filter::BackdropBlur { sigma: self.f32()? },
            t => return Err(CodecError::UnknownVariant("Filter", t)),
        })
    }

    fn decorations(&mut self) -> Result<Decorations, CodecError> {
        let highlight = if self.u8()? == 0 {
            None
        } else {
            Some(self.highlight()?)
        };
        let shadow = if self.u8()? == 0 {
            None
        } else {
            Some(self.outer_shadow()?)
        };
        let inner_shadow = if self.u8()? == 0 {
            None
        } else {
            Some(self.inner_shadow()?)
        };
        Ok(Decorations {
            highlight,
            shadow,
            inner_shadow,
        })
    }

    fn highlight(&mut self) -> Result<Highlight, CodecError> {
        Ok(Highlight {
            width: self.f32()?,
            blur_radius: self.f32()?,
            color: self.color()?,
            alpha: self.f32()?,
            blend: blend_from(self.u8()?)?,
            kind: match self.u8()? {
                0 => HighlightKind::Plain,
                1 => HighlightKind::Directional,
                2 => HighlightKind::Ambient,
                t => return Err(CodecError::UnknownVariant("HighlightKind", t)),
            },
            angle_deg: self.f32()?,
            falloff: self.f32()?,
            ambient_intensity: self.f32()?,
        })
    }

    fn outer_shadow(&mut self) -> Result<OuterShadow, CodecError> {
        Ok(OuterShadow {
            radius: self.f32()?,
            offset: crate::core::Point::new(self.f32()?, self.f32()?),
            color: self.color()?,
            alpha: self.f32()?,
            hollow_inside: self.u8()? != 0,
        })
    }

    fn inner_shadow(&mut self) -> Result<InnerShadow, CodecError> {
        Ok(InnerShadow {
            radius: self.f32()?,
            offset: crate::core::Point::new(self.f32()?, self.f32()?),
            color: self.color()?,
            alpha: self.f32()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Color, Point};
    use crate::filter::Filter;

    fn roundtrip(v: PropertyValue) {
        let mut strings = StringTable::new();
        let mut w = ValueWriter::new();
        w.value(&v, &mut strings).expect("value encodes");
        let mut r = ValueReader::new(&w.out, &strings);
        let got = r.value().expect("value decodes");
        assert_eq!(r.remaining(), 0, "reader consumed exactly the value");
        assert_eq!(format!("{v:?}"), format!("{got:?}"), "Debug byte parity");
        assert!(v == got, "value parity");
    }

    #[test]
    fn every_representable_variant_round_trips() {
        roundtrip(PropertyValue::Float(1.5));
        roundtrip(PropertyValue::Int(-7));
        roundtrip(PropertyValue::Bool(true));
        roundtrip(PropertyValue::Str(Arc::from("string")));
        roundtrip(PropertyValue::StaticStr("static"));
        roundtrip(PropertyValue::Color(Color::rgba(0.1, 0.2, 0.3, 0.4)));
        roundtrip(PropertyValue::Direction(Direction::Vertical));
        roundtrip(PropertyValue::CrossAlign(AlignItems::Center));
        roundtrip(PropertyValue::MainAlign(MainAxisAlign::SpaceEvenly));
        roundtrip(PropertyValue::AlignContent(AlignContent::SpaceAround));
        roundtrip(PropertyValue::AlignSelf(AlignSelf::End));
        roundtrip(PropertyValue::FlexWrap(FlexWrap::WrapReverse));
        roundtrip(PropertyValue::FlexDirection(FlexDirection::ColumnReverse));
        roundtrip(PropertyValue::Layer(Layer::Popup));
        roundtrip(PropertyValue::Position(Position::Root));
        roundtrip(PropertyValue::Overflow(Overflow::Scroll));
        roundtrip(PropertyValue::Anchor(Anchor::BottomRight));
        roundtrip(PropertyValue::Filter(FilterChain::new([
            Filter::Blur {
                sigma_x: 1.0,
                sigma_y: 2.0,
            },
            Filter::DropShadow {
                color: Color::rgb(0.0, 0.0, 0.0),
                offset: Point::new(3.0, 4.0),
                sigma: 5.0,
            },
            Filter::PixelOffset {
                amount: 6.0,
                bezel: 7.0,
            },
            Filter::Refraction {
                strength: 8.0,
                bezel: 9.0,
                dispersion: 0.5,
                ior: 1.5,
            },
            Filter::Lens {
                refraction_height: 10.0,
                refraction_amount: 11.0,
            },
            Filter::BackdropBlur { sigma: 12.0 },
        ])));
        roundtrip(PropertyValue::BlendMode(BlendMode::Luminosity));
        roundtrip(PropertyValue::Material(Material::GlassRefract));
        roundtrip(PropertyValue::MaterialParams(MaterialParams {
            amount: Some(1.0),
            bezel: None,
            dispersion: Some(0.25),
            ior: None,
        }));
        roundtrip(PropertyValue::Decorations(Decorations {
            highlight: Some(Highlight::directional()),
            shadow: None,
            inner_shadow: None,
        }));
        roundtrip(PropertyValue::UvRect(UvRect::new(0.0, 0.0, 0.5, 0.5)));
        roundtrip(PropertyValue::Rect(Rect::new(1.0, 2.0, 3.0, 4.0)));
        roundtrip(PropertyValue::Resource(Arc::from("Brush.Accent")));
        roundtrip(PropertyValue::CornerShape(CornerShape::superellipse(1.5)));
    }

    #[test]
    fn custom_value_is_a_hard_error() {
        let mut strings = StringTable::new();
        let mut w = ValueWriter::new();
        let err = w
            .value(&PropertyValue::custom(42u32), &mut strings)
            .unwrap_err();
        assert_eq!(err, CodecError::Unsupported("PropertyValue::Custom"));
    }

    /// Wire-byte parity with the single authority in
    /// `zstyle-compile/src/zst1_custom.rs` (`TAG_*` + "wire bytes are stable").
    /// If a closed enum gains a variant, both sides must be renumbered together.
    #[test]
    fn registered_custom_wire_bytes_are_stable() {
        assert_eq!(CUSTOM_TAG_TEXT_ALIGN, 26);
        assert_eq!(CUSTOM_TAG_TEXT_DIRECTION, 27);

        for (value, byte) in [
            (TextAlign::Left, 0u8),
            (TextAlign::Center, 1),
            (TextAlign::Right, 2),
            (TextAlign::Justify, 3),
        ] {
            let mut strings = StringTable::new();
            let mut w = ValueWriter::new();
            w.value(&PropertyValue::custom(value), &mut strings)
                .expect("TextAlign encodes");
            assert_eq!(w.out, vec![CUSTOM_TAG_TEXT_ALIGN, byte]);
        }

        for (value, byte) in [
            (TextDirection::Auto, 0u8),
            (TextDirection::Ltr, 1),
            (TextDirection::Rtl, 2),
        ] {
            let mut strings = StringTable::new();
            let mut w = ValueWriter::new();
            w.value(&PropertyValue::custom(value), &mut strings)
                .expect("TextDirection encodes");
            assert_eq!(w.out, vec![CUSTOM_TAG_TEXT_DIRECTION, byte]);
        }
    }

    #[test]
    fn registered_custom_payloads_round_trip() {
        roundtrip(PropertyValue::custom(TextAlign::Left));
        roundtrip(PropertyValue::custom(TextAlign::Center));
        roundtrip(PropertyValue::custom(TextAlign::Right));
        roundtrip(PropertyValue::custom(TextAlign::Justify));
        roundtrip(PropertyValue::custom(TextDirection::Auto));
        roundtrip(PropertyValue::custom(TextDirection::Ltr));
        roundtrip(PropertyValue::custom(TextDirection::Rtl));
    }

    #[test]
    fn custom_debug_is_literal_custom() {
        // `PropertyValue::Custom`'s Debug ignores the payload, so a decoded
        // registered value is Debug-identical to the source value.
        assert_eq!(
            format!("{:?}", PropertyValue::custom(TextAlign::Center)),
            "Custom"
        );
        assert_eq!(
            format!("{:?}", PropertyValue::custom(TextDirection::Rtl)),
            "Custom"
        );
    }

    #[test]
    fn bad_custom_discriminants_return_err_never_panic() {
        let strings = StringTable::new();
        for tag in [CUSTOM_TAG_TEXT_ALIGN, CUSTOM_TAG_TEXT_DIRECTION] {
            // A missing discriminant byte is a clean Eof, never a panic.
            let missing_bytes = [tag];
            let mut missing = ValueReader::new(&missing_bytes, &strings);
            assert_eq!(missing.value().unwrap_err(), CodecError::Eof);

            let (name, valid) = if tag == CUSTOM_TAG_TEXT_ALIGN {
                ("TextAlign", 4u8)
            } else {
                ("TextDirection", 3u8)
            };
            for byte in 0u8..=255 {
                let payload = [tag, byte];
                let mut r = ValueReader::new(&payload, &strings);
                let result = r.value();
                if byte < valid {
                    assert!(result.is_ok(), "tag {tag} byte {byte} must decode");
                } else {
                    assert_eq!(result.unwrap_err(), CodecError::UnknownVariant(name, byte));
                }
            }
        }
    }

    #[test]
    fn truncated_bytes_return_err_never_panic() {
        let mut strings = StringTable::new();
        let mut w = ValueWriter::new();
        w.value(
            &PropertyValue::color(Color::rgb(1.0, 0.0, 0.0)),
            &mut strings,
        )
        .unwrap();
        for cut in 0..w.out.len() {
            let mut r = ValueReader::new(&w.out[..cut], &strings);
            assert!(r.value().is_err(), "cut {cut} must be rejected");
        }
        let mut r = ValueReader::new(&[99], &strings);
        assert_eq!(r.value().unwrap_err(), CodecError::UnknownValue(99));
    }
}
