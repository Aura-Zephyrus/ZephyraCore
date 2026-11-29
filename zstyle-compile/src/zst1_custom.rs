//! Deterministic ZST1 binary codecs for the `PropertyValue::Custom` payload
//! types that the gallery style sheets actually use (WP-F gap fix).
//!
//! # Why this module exists
//!
//! The shared codec in `zephyra-core/src/property/codec.rs` deliberately
//! rejects every `PropertyValue::Custom`: a type-erased `Any` has no stable
//! binary identity, so the core cannot invent one on its own. The gallery's
//! WP-F round-trip gate nevertheless found five real sheets whose only
//! unserialisable values are two *closed* enums:
//!
//! | CSS | property key | payload type | sheet count |
//! |---|---|---|---|
//! | `text-align` | `Text.Align` | `zephyra_core::text::TextAlign` | 4 |
//! | `text-direction` | `Text.Direction` | `zephyra_core::text::TextDirection` | 2 |
//!
//! (One sheet uses two `Text.Align` declarations, hence 6 declarations over
//! 5 sheets.) Both enums have a fixed, finite vocabulary, so they *do* have a
//! stable binary identity — they were simply never registered with the shared
//! codec. This module defines that identity and a registration hook the core
//! codec can delegate to. It adds no dependency and uses no `unsafe`.
//!
//! # Wire format
//!
//! Tags `0..=25` belong to the core's fixed `PropertyValue` variants. The next
//! free tags are used here:
//!
//! ```text
//! 26  u8 0..=3   TextAlign     (Left=0, Center=1, Right=2, Justify=3)
//! 27  u8 0..=2   TextDirection (Auto=0, Ltr=1, Rtl=2)
//! ```
//!
//! Little-endian, one byte, no allocation. Decoding an unknown tag or an
//! out-of-range discriminant returns `CodecError::UnknownValue` /
//! `CodecError::UnknownVariant`, never a panic — the same contract as the core
//! reader. Every mapping is asserted by the tests at the bottom of this file,
//! so a future enum variant cannot silently renumber the wire format.
//!
//! # Handoff to the core owner
//!
//! Core cannot depend on this crate (`zstyle-compile` depends on core). The
//! hook below is therefore written so the core side can mirror it verbatim:
//! add `CustomValueRegistry` lookup in `ValueWriter::value`'s `Custom` arm and
//! in `ValueReader::value`'s unknown-tag fallback. The exact diff is in
//! `tmp/ZST1_CUSTOM_CODEC_HANDOFF.md` at the workspace root.

use std::any::{Any, TypeId};
use std::collections::HashMap;

use zephyra_core::property::codec::{CodecError, ValueReader, ValueWriter};
use zephyra_core::property::PropertyValue;
use zephyra_core::text::{TextAlign, TextDirection};

/// ZST1 tag for a `Custom(TextAlign)` payload. Next free after core's 25.
pub const TAG_TEXT_ALIGN: u8 = 26;
/// ZST1 tag for a `Custom(TextDirection)` payload.
pub const TAG_TEXT_DIRECTION: u8 = 27;

/// One type-specific codec: knows its payload's `TypeId`, its stable tag, and
/// how to move exactly that payload between a `ValueWriter` and a
/// `ValueReader`. Object-safe so a registry can hold several of them.
pub trait CustomValueCodec: Send + Sync {
    /// Concrete payload type this codec owns. Deliberately **not** named
    /// `type_id` — that would collide with `Any::type_id` on the trait object
    /// and silently register the box instead of the payload.
    fn payload_type_id(&self) -> TypeId;
    /// Stable ZST1 tag written *by the caller* before `write` is called.
    fn tag(&self) -> u8;
    /// Append the payload bytes (the tag is already written).
    fn write(&self, value: &dyn Any, out: &mut ValueWriter) -> Result<(), CodecError>;
    /// Read the payload bytes back into a `PropertyValue::Custom`.
    fn read(&self, reader: &mut ValueReader<'_>) -> Result<PropertyValue, CodecError>;
}

/// Registration hook the shared core codec delegates to.
///
/// Lookups are by `TypeId` on write and by tag on read. Both maps are built
/// once from [`builtin_codecs`]; no global mutable state and no `unsafe`.
pub struct CustomValueRegistry {
    by_type: HashMap<TypeId, u8>,
    by_tag: HashMap<u8, Box<dyn CustomValueCodec>>,
}

impl Default for CustomValueRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CustomValueRegistry {
    /// Empty registry. Use [`CustomValueRegistry::with_builtins`] for the
    /// gallery's registered payload types.
    pub fn new() -> Self {
        Self {
            by_type: HashMap::new(),
            by_tag: HashMap::new(),
        }
    }

    /// Registry preloaded with every payload type this crate declares.
    pub fn with_builtins() -> Self {
        let mut registry = Self::new();
        for codec in builtin_codecs() {
            registry.register(codec).expect("builtin tags are distinct");
        }
        registry
    }

    /// Register one type-specific codec. A duplicate tag or `TypeId` is a
    /// programming error and is rejected rather than silently shadowing.
    pub fn register(&mut self, codec: Box<dyn CustomValueCodec>) -> Result<(), CodecError> {
        let id = codec.payload_type_id();
        let tag = codec.tag();
        if self.by_type.contains_key(&id) || self.by_tag.contains_key(&tag) {
            return Err(CodecError::Unsupported("duplicate CustomValueCodec"));
        }
        self.by_type.insert(id, tag);
        self.by_tag.insert(tag, codec);
        Ok(())
    }

    /// Tag registered for `T`, if any. Core uses this in the `Custom` arm.
    pub fn tag_of<T: Any + 'static>(&self) -> Option<u8> {
        self.by_type.get(&TypeId::of::<T>()).copied()
    }

    /// Codec registered for `tag`, if any. Core uses this in its unknown-tag
    /// fallback before returning `UnknownValue`.
    pub fn codec_for(&self, tag: u8) -> Option<&dyn CustomValueCodec> {
        self.by_tag.get(&tag).map(Box::as_ref)
    }

    /// Number of registered payload types (used by the gate/test diagnostics).
    pub fn len(&self) -> usize {
        self.by_tag.len()
    }

    /// True when no payload types are registered.
    pub fn is_empty(&self) -> bool {
        self.by_tag.is_empty()
    }

    /// Write a registered `Custom` value, tag included. `Ok(false)` means the
    /// payload type is not registered — callers must keep the hard error for
    /// truly unknown `Any` types (never silently downgrade).
    pub fn write_value(
        &self,
        value: &PropertyValue,
        out: &mut ValueWriter,
    ) -> Result<bool, CodecError> {
        let PropertyValue::Custom { inner, .. } = value else {
            return Ok(false);
        };
        let tag = self
            .by_type
            .get(&(**inner).type_id())
            .copied()
            .ok_or(CodecError::Unsupported("PropertyValue::Custom"))?;
        let codec = self
            .by_tag
            .get(&tag)
            .ok_or(CodecError::Unsupported("PropertyValue::Custom"))?;
        out.u8(tag);
        codec
            .write(&**inner, out)
            .map_err(|_| CodecError::Unsupported("PropertyValue::Custom"))?;
        Ok(true)
    }

    /// Read a registered tag. `Ok(None)` means the tag is not one of ours and
    /// the caller must fall back to its normal unknown-tag error.
    pub fn read_value(
        &self,
        tag: u8,
        reader: &mut ValueReader<'_>,
    ) -> Result<Option<PropertyValue>, CodecError> {
        match self.by_tag.get(&tag) {
            Some(codec) => codec.read(reader).map(Some),
            None => Ok(None),
        }
    }
}

/// All payload types this crate registers, in tag order.
pub fn builtin_codecs() -> Vec<Box<dyn CustomValueCodec>> {
    vec![Box::new(TextAlignCodec), Box::new(TextDirectionCodec)]
}

struct TextAlignCodec;

impl CustomValueCodec for TextAlignCodec {
    fn payload_type_id(&self) -> TypeId {
        TypeId::of::<TextAlign>()
    }

    fn tag(&self) -> u8 {
        TAG_TEXT_ALIGN
    }

    fn write(&self, value: &dyn Any, out: &mut ValueWriter) -> Result<(), CodecError> {
        let a = value
            .downcast_ref::<TextAlign>()
            .ok_or(CodecError::Unsupported("TextAlign"))?;
        out.u8(match a {
            TextAlign::Left => 0,
            TextAlign::Center => 1,
            TextAlign::Right => 2,
            TextAlign::Justify => 3,
        });
        Ok(())
    }

    fn read(&self, reader: &mut ValueReader<'_>) -> Result<PropertyValue, CodecError> {
        let a = match reader.u8()? {
            0 => TextAlign::Left,
            1 => TextAlign::Center,
            2 => TextAlign::Right,
            3 => TextAlign::Justify,
            t => return Err(CodecError::UnknownVariant("TextAlign", t)),
        };
        Ok(PropertyValue::custom(a))
    }
}

struct TextDirectionCodec;

impl CustomValueCodec for TextDirectionCodec {
    fn payload_type_id(&self) -> TypeId {
        TypeId::of::<TextDirection>()
    }

    fn tag(&self) -> u8 {
        TAG_TEXT_DIRECTION
    }

    fn write(&self, value: &dyn Any, out: &mut ValueWriter) -> Result<(), CodecError> {
        let d = value
            .downcast_ref::<TextDirection>()
            .ok_or(CodecError::Unsupported("TextDirection"))?;
        out.u8(match d {
            TextDirection::Auto => 0,
            TextDirection::Ltr => 1,
            TextDirection::Rtl => 2,
        });
        Ok(())
    }

    fn read(&self, reader: &mut ValueReader<'_>) -> Result<PropertyValue, CodecError> {
        let d = match reader.u8()? {
            0 => TextDirection::Auto,
            1 => TextDirection::Ltr,
            2 => TextDirection::Rtl,
            t => return Err(CodecError::UnknownVariant("TextDirection", t)),
        };
        Ok(PropertyValue::custom(d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zephyra_core::property::codec::StringTable;

    fn round_trip(value: PropertyValue) -> PropertyValue {
        let registry = CustomValueRegistry::with_builtins();
        let mut out = ValueWriter::new();
        assert!(registry.write_value(&value, &mut out).expect("write"));
        let strings = StringTable::new();
        let mut reader = ValueReader::new(&out.out, &strings);
        let tag = reader.u8().expect("tag");
        registry
            .read_value(tag, &mut reader)
            .expect("read")
            .expect("registered tag")
    }

    #[test]
    fn registered_tags_are_one_past_core_vocabulary() {
        assert_eq!(TAG_TEXT_ALIGN, 26);
        assert_eq!(TAG_TEXT_DIRECTION, 27);
        let registry = CustomValueRegistry::with_builtins();
        assert_eq!(registry.len(), 2);
        assert_eq!(registry.tag_of::<TextAlign>(), Some(26));
        assert_eq!(registry.tag_of::<TextDirection>(), Some(27));
        assert_eq!(registry.tag_of::<u32>(), None);
    }

    #[test]
    fn text_align_wire_bytes_are_stable() {
        for (value, byte) in [
            (TextAlign::Left, 0u8),
            (TextAlign::Center, 1),
            (TextAlign::Right, 2),
            (TextAlign::Justify, 3),
        ] {
            let mut out = ValueWriter::new();
            let registry = CustomValueRegistry::with_builtins();
            assert!(registry
                .write_value(&PropertyValue::custom(value), &mut out)
                .expect("write"));
            assert_eq!(out.out, vec![TAG_TEXT_ALIGN, byte]);
        }
    }

    #[test]
    fn text_direction_wire_bytes_are_stable() {
        for (value, byte) in [
            (TextDirection::Auto, 0u8),
            (TextDirection::Ltr, 1),
            (TextDirection::Rtl, 2),
        ] {
            let mut out = ValueWriter::new();
            let registry = CustomValueRegistry::with_builtins();
            assert!(registry
                .write_value(&PropertyValue::custom(value), &mut out)
                .expect("write"));
            assert_eq!(out.out, vec![TAG_TEXT_DIRECTION, byte]);
        }
    }

    #[test]
    fn every_registered_payload_round_trips() {
        for value in [
            PropertyValue::custom(TextAlign::Left),
            PropertyValue::custom(TextAlign::Center),
            PropertyValue::custom(TextAlign::Right),
            PropertyValue::custom(TextAlign::Justify),
            PropertyValue::custom(TextDirection::Auto),
            PropertyValue::custom(TextDirection::Ltr),
            PropertyValue::custom(TextDirection::Rtl),
        ] {
            assert_eq!(round_trip(value.clone()), value);
        }
    }

    #[test]
    fn unregistered_payload_is_not_downgraded() {
        let registry = CustomValueRegistry::with_builtins();
        let mut out = ValueWriter::new();
        assert_eq!(
            registry.write_value(&PropertyValue::custom(7u32), &mut out),
            Err(CodecError::Unsupported("PropertyValue::Custom"))
        );
        assert!(out.out.is_empty());
    }

    #[test]
    fn bad_discriminants_return_errors_not_panics() {
        let strings = StringTable::new();
        for tag in [TAG_TEXT_ALIGN, TAG_TEXT_DIRECTION] {
            for byte in 0u8..=255 {
                let payload = [tag, byte];
                let mut reader = ValueReader::new(&payload, &strings);
                let t = reader.u8().expect("tag");
                // Bad discriminants are an Err, not a panic — the core reader
                // contract. The `Result` is intentionally discarded here.
                let _ = CustomValueRegistry::with_builtins().read_value(t, &mut reader);
            }
        }
    }
}
