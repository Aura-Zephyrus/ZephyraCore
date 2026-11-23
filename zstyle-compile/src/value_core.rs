//! 通用值解析：标量、颜色、令牌、字符串，以及供其它域共用的小工具。
//!
//! 这里放的是「单 token 值」的兜底分支；函数列表 / 多 token 值由 `value_filter` /
//! `value_text` 在 token 被消费之前认领。共享工具（`parse_hex_color`、`unexpected`、
//! `enum_value`）是 `pub(crate)`，供领域模块复用，保证诊断格式完全一致。

use cssparser::{Parser, Token};
use zephyra_core::core::Color;
use zephyra_core::property::{PropertyKey, PropertyValue};

use crate::errors::Error;
use crate::parse::ZstyleParser;

/// 通用标量 / 颜色 / 令牌 / 字符串分支。领域模块都没认领 key 时走这里。
pub(crate) fn parse_scalar(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &PropertyKey,
) -> Result<PropertyValue, ()> {
    let value = input.next().map_err(|_: cssparser::BasicParseError| ())?;
    match value {
        // ---- 数字 ----
        Token::Number { value, .. } => Ok(PropertyValue::float(*value as f64 as f32)),
        // `12px` —— Dimension 是「数字 + 单位」，CSS 里 px 等价于我们的 DIP。
        Token::Dimension { value, unit, .. } => {
            let _ = unit;
            Ok(PropertyValue::float(*value as f64 as f32))
        }
        // ---- 颜色：`#rgb` / `#rrggbb` / `#rrggbbaa` ----
        Token::IDHash(h) | Token::Hash(h) => match parse_hex_color(h) {
            Some(c) => Ok(PropertyValue::color(c)),
            None => {
                p.errors.push(unexpected(
                    p,
                    line,
                    &format!("'#{h}' is not a valid color."),
                    &["#rgb", "#rrggbb", "#rrggbbaa"],
                ));
                Err(())
            }
        },
        // ---- 命名颜色 / 关键字 ----
        Token::Ident(word) => {
            let w = word.as_ref();
            if w.eq_ignore_ascii_case("transparent") {
                return Ok(PropertyValue::color(Color::rgba(0.0, 0.0, 0.0, 0.0)));
            }
            // D1 clean-break migration: static/absolute/fixed must error with mapping.
            if key.name() == "Position" {
                if w.eq_ignore_ascii_case("static") {
                    p.errors.push(Error {
                        file: p.file.to_string(),
                        line_text: p.line_text(line),
                        at: crate::errors::Pos { line, col: 1 },
                        underline_len: p.line_text(line).chars().count(),
                        headline: "position: static is no longer supported.".to_string(),
                        near: Vec::new(),
                        hint: "use `position: flow` (default). Migration: static -> flow."
                            .to_string(),
                    });
                    return Err(());
                }
                if w.eq_ignore_ascii_case("absolute") {
                    p.errors.push(Error {
                        file: p.file.to_string(),
                        line_text: p.line_text(line),
                        at: crate::errors::Pos { line, col: 1 },
                        underline_len: p.line_text(line).chars().count(),
                        headline: "position: absolute is no longer supported.".to_string(),
                        near: Vec::new(),
                        hint: "use `position: root; anchor: center` for the old window-centered semantics, or `position: parent` for parent-content coordinates. Migration: absolute -> root + anchor: center."
                            .to_string(),
                    });
                    return Err(());
                }
                if w.eq_ignore_ascii_case("fixed") {
                    p.errors.push(Error {
                        file: p.file.to_string(),
                        line_text: p.line_text(line),
                        at: crate::errors::Pos { line, col: 1 },
                        underline_len: p.line_text(line).chars().count(),
                        headline: "position: fixed is no longer supported.".to_string(),
                        near: Vec::new(),
                        hint: "use `position: root`. Migration: fixed -> root.".to_string(),
                    });
                    return Err(());
                }
            }
            // 枚举值：按 key 认。`direction: vertical` / `main-align: center` 一类。
            if let Some(v) = enum_value(key, w) {
                return Ok(v);
            }
            // 命名颜色（red / tomato…）**不做**。理由：整套表约 148 个名字，
            // 而这套框架用 `@` 令牌引用主题色，命名颜色会和令牌体系冲突
            // （到底该写 `red` 还是 `@danger`？）。需要时再加，且只加窄的一批。
            p.errors.push(unexpected(
                p,
                line,
                &format!("unknown value '{w}'."),
                &["transparent", "#rrggbb", "@theme-token"],
            ));
            Err(())
        }
        // ---- 令牌引用：`@control_fill` ----
        Token::AtKeyword(tok) => {
            // 与 `theme::roles::*` 同型：存键而不是字面值，主题切换时只需重解析。
            Ok(PropertyValue::Resource(tok.to_string().into()))
        }
        // ---- 字符串 ----
        Token::QuotedString(s) => Ok(PropertyValue::Str(s.to_string().into())),
        other => {
            p.errors.push(unexpected(
                p,
                line,
                &format!("unexpected here: {other:?}"),
                &["number", "#rrggbb", "@token", "transparent"],
            ));
            Err(())
        }
    }
}

/// 把关键字按属性翻成对应的枚举值。
///
/// # 为什么按 key 认，而不是全局认
///
/// 同一个词在不同属性里含义不同：`center` 在 `main-align` 是居中，
/// 在 `cross-align` 也是居中（目前巧合相同），但 `horizontal` 在 `direction`
/// 是横向排布，在别处没有意义。全局认会把「非法组合」静默变成合法值。
///
/// 目前只覆盖**真的出现在样式表里的枚举属性**。加属性时往这里加一行，
/// 不在这张表里的属性收到关键字就报错。
pub(crate) fn enum_value(key: &PropertyKey, word: &str) -> Option<PropertyValue> {
    use zephyra_core::layout::{
        AlignContent, AlignItems, AlignSelf, Direction, FlexDirection, FlexWrap, MainAxisAlign,
        Position,
    };
    let eq = |s: &str| s.eq_ignore_ascii_case(word);

    // 材质：一个词 = 一整块表面。参数藏进 `Material` 的默认值（见其文档）。
    if key.name() == "Material" {
        use zephyra_core::filter::Material;
        if eq("solid") {
            return Some(PropertyValue::material(Material::solid()));
        }
        if eq("frosted") {
            return Some(PropertyValue::material(Material::frosted()));
        }
        if eq("glass") {
            return Some(PropertyValue::material(Material::glass()));
        }
        // 真实液态玻璃（斯涅尔折射）—— 保留，但贵（每个元素一次全屏副本）。
        if eq("glass-refract") {
            return Some(PropertyValue::material(Material::glass_refract()));
        }
        return None;
    }

    if key.name() == "Position" {
        if eq("flow") {
            return Some(PropertyValue::position(Position::Flow));
        }
        if eq("parent") {
            return Some(PropertyValue::position(Position::Parent));
        }
        if eq("root") {
            return Some(PropertyValue::position(Position::Root));
        }
        // D1 clean-break: static/absolute/fixed are rejected with migration mapping.
        // Return None here so the caller emits a generic error; migration-specific
        // diagnostics are handled in parse() for better messages.
        return None;
    }
    if key.name() == "Anchor" {
        if eq("top-left") {
            return Some(PropertyValue::anchor(zephyra_core::layout::Anchor::TopLeft));
        }
        if eq("top-center") {
            return Some(PropertyValue::anchor(
                zephyra_core::layout::Anchor::TopCenter,
            ));
        }
        if eq("top-right") {
            return Some(PropertyValue::anchor(
                zephyra_core::layout::Anchor::TopRight,
            ));
        }
        if eq("center-left") {
            return Some(PropertyValue::anchor(
                zephyra_core::layout::Anchor::CenterLeft,
            ));
        }
        if eq("center") {
            return Some(PropertyValue::anchor(zephyra_core::layout::Anchor::Center));
        }
        if eq("center-right") {
            return Some(PropertyValue::anchor(
                zephyra_core::layout::Anchor::CenterRight,
            ));
        }
        if eq("bottom-left") {
            return Some(PropertyValue::anchor(
                zephyra_core::layout::Anchor::BottomLeft,
            ));
        }
        if eq("bottom-center") {
            return Some(PropertyValue::anchor(
                zephyra_core::layout::Anchor::BottomCenter,
            ));
        }
        if eq("bottom-right") {
            return Some(PropertyValue::anchor(
                zephyra_core::layout::Anchor::BottomRight,
            ));
        }
        return None;
    }
    if key.name() == "Overflow" {
        use zephyra_core::layout::Overflow;
        if eq("visible") {
            return Some(PropertyValue::overflow(Overflow::Visible));
        }
        if eq("hidden") {
            return Some(PropertyValue::overflow(Overflow::Hidden));
        }
        if eq("scroll") {
            return Some(PropertyValue::overflow(Overflow::Scroll));
        }
        if eq("auto") {
            return Some(PropertyValue::overflow(Overflow::Auto));
        }
        return None;
    }
    if key.name() == "Layer" {
        use zephyra_core::paint::Layer;
        if eq("background") {
            return Some(PropertyValue::layer(Layer::Background));
        }
        if eq("content") {
            return Some(PropertyValue::layer(Layer::Content));
        }
        if eq("overlay") {
            return Some(PropertyValue::layer(Layer::Overlay));
        }
        if eq("popup") {
            return Some(PropertyValue::layer(Layer::Popup));
        }
        return None;
    }
    if key.name() == "Direction" {
        if eq("horizontal") {
            return Some(PropertyValue::direction(Direction::Horizontal));
        }
        if eq("vertical") {
            return Some(PropertyValue::direction(Direction::Vertical));
        }
        return None;
    }
    if key.name() == "CrossAlign" {
        if eq("start") {
            return Some(PropertyValue::cross_align(AlignItems::Start));
        }
        if eq("center") {
            return Some(PropertyValue::cross_align(AlignItems::Center));
        }
        if eq("end") {
            return Some(PropertyValue::cross_align(AlignItems::End));
        }
        if eq("stretch") {
            return Some(PropertyValue::cross_align(AlignItems::Stretch));
        }
        return None;
    }
    if key.name() == "MainAlign" {
        if eq("start") {
            return Some(PropertyValue::main_align(MainAxisAlign::Start));
        }
        if eq("center") {
            return Some(PropertyValue::main_align(MainAxisAlign::Center));
        }
        if eq("end") {
            return Some(PropertyValue::main_align(MainAxisAlign::End));
        }
        if eq("space-between") {
            return Some(PropertyValue::main_align(MainAxisAlign::SpaceBetween));
        }
        if eq("space-around") {
            return Some(PropertyValue::main_align(MainAxisAlign::SpaceAround));
        }
        if eq("space-evenly") {
            return Some(PropertyValue::main_align(MainAxisAlign::SpaceEvenly));
        }
        return None;
    }
    if key.name() == "FlexWrap" {
        if eq("nowrap") {
            return Some(PropertyValue::flex_wrap(FlexWrap::NoWrap));
        }
        if eq("wrap") {
            return Some(PropertyValue::flex_wrap(FlexWrap::Wrap));
        }
        if eq("wrap-reverse") {
            return Some(PropertyValue::flex_wrap(FlexWrap::WrapReverse));
        }
        return None;
    }
    if key.name() == "FlexDirection" {
        if eq("row") {
            return Some(PropertyValue::flex_direction(FlexDirection::Row));
        }
        if eq("row-reverse") {
            return Some(PropertyValue::flex_direction(FlexDirection::RowReverse));
        }
        if eq("column") {
            return Some(PropertyValue::flex_direction(FlexDirection::Column));
        }
        if eq("column-reverse") {
            return Some(PropertyValue::flex_direction(FlexDirection::ColumnReverse));
        }
        return None;
    }
    if key.name() == "AlignContent" {
        if eq("stretch") {
            return Some(PropertyValue::align_content(AlignContent::Stretch));
        }
        if eq("start") {
            return Some(PropertyValue::align_content(AlignContent::Start));
        }
        if eq("center") {
            return Some(PropertyValue::align_content(AlignContent::Center));
        }
        if eq("end") {
            return Some(PropertyValue::align_content(AlignContent::End));
        }
        if eq("space-between") {
            return Some(PropertyValue::align_content(AlignContent::SpaceBetween));
        }
        if eq("space-around") {
            return Some(PropertyValue::align_content(AlignContent::SpaceAround));
        }
        if eq("space-evenly") {
            return Some(PropertyValue::align_content(AlignContent::SpaceEvenly));
        }
        return None;
    }
    if key.name() == "AlignSelf" {
        if eq("auto") {
            return Some(PropertyValue::align_self(AlignSelf::Auto));
        }
        if eq("stretch") {
            return Some(PropertyValue::align_self(AlignSelf::Stretch));
        }
        if eq("start") {
            return Some(PropertyValue::align_self(AlignSelf::Start));
        }
        if eq("center") {
            return Some(PropertyValue::align_self(AlignSelf::Center));
        }
        if eq("end") {
            return Some(PropertyValue::align_self(AlignSelf::End));
        }
        return None;
    }
    None
}

/// 造一条「值不对」的错误。所有领域模块共用，保证诊断格式一致。
pub(crate) fn unexpected(p: &ZstyleParser<'_>, line: u32, msg: &str, want: &[&str]) -> Error {
    Error {
        file: p.file.to_string(),
        line_text: p.line_text(line),
        at: crate::errors::Pos { line, col: 1 },
        underline_len: p.line_text(line).chars().count(),
        headline: format!("property {msg}"),
        near: Vec::new(),
        hint: format!(
            "this property accepts: {}.",
            if want.is_empty() {
                "see props_map.rs".to_string()
            } else {
                want.join(" / ")
            }
        ),
    }
}

/// `#rgb` / `#rrggbb` / `#rrggbbaa` → `Color`。
pub(crate) fn parse_hex_color(hex: &str) -> Option<Color> {
    let h = hex.trim_start_matches('#');
    let byte = |s: &str| u8::from_str_radix(s, 16).ok();
    match h.len() {
        3 => {
            let r = u32::from_str_radix(&h[0..1], 16).ok()?;
            let g = u32::from_str_radix(&h[1..2], 16).ok()?;
            let b = u32::from_str_radix(&h[2..3], 16).ok()?;
            // `#abc` 的每一位要摊成两位（a → aa）。
            Some(Color::rgba(
                (r * 17) as f32 / 255.0,
                (g * 17) as f32 / 255.0,
                (b * 17) as f32 / 255.0,
                1.0,
            ))
        }
        6 => {
            let _ = byte;
            Some(Color::rgba(
                u32::from_str_radix(&h[0..2], 16).ok()? as f32 / 255.0,
                u32::from_str_radix(&h[2..4], 16).ok()? as f32 / 255.0,
                u32::from_str_radix(&h[4..6], 16).ok()? as f32 / 255.0,
                1.0,
            ))
        }
        8 => Some(Color::rgba(
            u32::from_str_radix(&h[0..2], 16).ok()? as f32 / 255.0,
            u32::from_str_radix(&h[2..4], 16).ok()? as f32 / 255.0,
            u32::from_str_radix(&h[4..6], 16).ok()? as f32 / 255.0,
            u32::from_str_radix(&h[6..8], 16).ok()? as f32 / 255.0,
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zephyra_core::core::Color;
    use zephyra_core::filter::Material;
    use zephyra_core::layout::{
        AlignContent, AlignItems, AlignSelf, Anchor, Direction, FlexDirection, FlexWrap,
        MainAxisAlign, Overflow, Position,
    };
    use zephyra_core::paint::Layer;
    use zephyra_core::property::PropertyKey;
    use zephyra_core::props;

    fn assert_enum<T: PartialEq + std::fmt::Debug + Clone + 'static>(
        key: &'static PropertyKey,
        word: &str,
        want: T,
    ) {
        let got = enum_value(key, word)
            .unwrap_or_else(|| panic!("'{word}' should map for {}", key.name()));
        assert_eq!(got.get::<T>(), Some(want), "key={} word={word}", key.name());
    }

    #[test]
    fn parse_hex_color_expands_three_digit_forms() {
        assert_eq!(
            parse_hex_color("fff"),
            Some(Color::rgba(1.0, 1.0, 1.0, 1.0))
        );
        assert_eq!(
            parse_hex_color("#000"),
            Some(Color::rgba(0.0, 0.0, 0.0, 1.0))
        );
        assert_eq!(
            parse_hex_color("#f00"),
            Some(Color::rgba(1.0, 0.0, 0.0, 1.0))
        );
        // 每个 16 进制位摊成两位：a→aa=170、b→bb=187、c→cc=204。
        assert_eq!(
            parse_hex_color("#abc"),
            Some(Color::rgba(
                170.0 / 255.0,
                187.0 / 255.0,
                204.0 / 255.0,
                1.0
            ))
        );
        assert_eq!(parse_hex_color("#abc"), parse_hex_color("#aabbcc"));
        // 所有前导 '#' 都会被剥掉，而不只是第一个。
        assert_eq!(
            parse_hex_color("##ff0000"),
            Some(Color::rgba(1.0, 0.0, 0.0, 1.0))
        );
    }

    #[test]
    fn parse_hex_color_parses_six_and_eight_digit_forms() {
        assert_eq!(
            parse_hex_color("ff0000"),
            Some(Color::rgba(1.0, 0.0, 0.0, 1.0))
        );
        assert_eq!(
            parse_hex_color("#00ff00"),
            Some(Color::rgba(0.0, 1.0, 0.0, 1.0))
        );
        assert_eq!(
            parse_hex_color("#0000ff"),
            Some(Color::rgba(0.0, 0.0, 1.0, 1.0))
        );
        // 后两位是 alpha，不做预乘。
        assert_eq!(
            parse_hex_color("#ff000080"),
            Some(Color::rgba(1.0, 0.0, 0.0, 128.0 / 255.0))
        );
        assert_eq!(
            parse_hex_color("#00000000"),
            Some(Color::rgba(0.0, 0.0, 0.0, 0.0))
        );
        assert_eq!(
            parse_hex_color("#ffffffff"),
            Some(Color::rgba(1.0, 1.0, 1.0, 1.0))
        );
    }

    #[test]
    fn parse_hex_color_rejects_unsupported_widths_and_non_hex() {
        // 4 位简写（#rgba）明确不在支持列表里：只列了 3 / 6 / 8。
        for bad in ["#abcd", "#fff8", "#0000"] {
            assert_eq!(parse_hex_color(bad), None, "bad={bad}");
        }
        for bad in [
            "",
            "#",
            "#12",
            "#12345",
            "#1234567",
            "#123456789",
            "#gg0000",
            "#12x456",
            "xyz",
        ] {
            assert_eq!(parse_hex_color(bad), None, "bad={bad}");
        }
    }

    #[test]
    fn enum_value_maps_material_and_position_keywords() {
        assert_enum(&props::MATERIAL, "solid", Material::solid());
        assert_enum(&props::MATERIAL, "frosted", Material::frosted());
        assert_enum(&props::MATERIAL, "glass", Material::glass());
        assert_enum(&props::MATERIAL, "glass-refract", Material::glass_refract());

        assert_enum(&props::POSITION, "flow", Position::Flow);
        assert_enum(&props::POSITION, "parent", Position::Parent);
        assert_enum(&props::POSITION, "root", Position::Root);
        // D1 clean-break：迁移映射在 parse() 里报，这里必须返回 None。
        assert_eq!(enum_value(&props::POSITION, "static"), None);
        assert_eq!(enum_value(&props::POSITION, "absolute"), None);
        assert_eq!(enum_value(&props::POSITION, "fixed"), None);
    }

    #[test]
    fn enum_value_maps_all_layout_keyword_tables() {
        assert_enum(&props::DIRECTION, "horizontal", Direction::Horizontal);
        assert_enum(&props::DIRECTION, "vertical", Direction::Vertical);

        assert_enum(&props::ANCHOR, "top-left", Anchor::TopLeft);
        assert_enum(&props::ANCHOR, "center", Anchor::Center);
        assert_enum(&props::ANCHOR, "bottom-right", Anchor::BottomRight);

        assert_enum(&props::OVERFLOW, "visible", Overflow::Visible);
        assert_enum(&props::OVERFLOW, "hidden", Overflow::Hidden);
        assert_enum(&props::OVERFLOW, "scroll", Overflow::Scroll);
        assert_enum(&props::OVERFLOW, "auto", Overflow::Auto);

        assert_enum(&props::LAYER, "background", Layer::Background);
        assert_enum(&props::LAYER, "popup", Layer::Popup);

        assert_enum(&props::CROSS_ALIGN, "start", AlignItems::Start);
        assert_enum(&props::CROSS_ALIGN, "stretch", AlignItems::Stretch);
        assert_enum(
            &props::MAIN_ALIGN,
            "space-between",
            MainAxisAlign::SpaceBetween,
        );
        assert_enum(
            &props::MAIN_ALIGN,
            "space-evenly",
            MainAxisAlign::SpaceEvenly,
        );

        assert_enum(&props::FLEX_WRAP, "nowrap", FlexWrap::NoWrap);
        assert_enum(&props::FLEX_WRAP, "wrap-reverse", FlexWrap::WrapReverse);
        assert_enum(&props::FLEX_DIRECTION, "row", FlexDirection::Row);
        assert_enum(
            &props::FLEX_DIRECTION,
            "column-reverse",
            FlexDirection::ColumnReverse,
        );

        assert_enum(&props::ALIGN_CONTENT, "stretch", AlignContent::Stretch);
        assert_enum(
            &props::ALIGN_CONTENT,
            "space-around",
            AlignContent::SpaceAround,
        );
        assert_enum(&props::ALIGN_SELF, "auto", AlignSelf::Auto);
        assert_enum(&props::ALIGN_SELF, "center", AlignSelf::Center);
    }

    #[test]
    fn enum_value_is_key_scoped_and_ascii_case_insensitive() {
        assert_enum(&props::DIRECTION, "VERTICAL", Direction::Vertical);
        assert_enum(&props::CROSS_ALIGN, "Center", AlignItems::Center);
        assert_enum(&props::MATERIAL, "GLASS", Material::glass());

        // 同一个词换属性就不再合法：全局认词会把非法组合静默变成合法值。
        assert_eq!(enum_value(&props::WIDTH, "vertical"), None);
        assert_eq!(enum_value(&props::WIDTH, "center"), None);
        assert_eq!(enum_value(&props::DIRECTION, "center"), None);
        assert_eq!(enum_value(&props::MATERIAL, "nope"), None);
        assert_eq!(enum_value(&props::ANCHOR, "top"), None);
        assert_eq!(enum_value(&props::MAIN_ALIGN, "stretch"), None);
    }
}
