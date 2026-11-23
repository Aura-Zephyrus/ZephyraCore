//! 高级文字属性的值解析。
//!
//! 这些 key 的值要么是**枚举关键字**，要么是**多 token 的结构化值**
//! （`text-shadow`、`text-strut`、`text-variations`、`text-path` …），所以必须
//! 在 `input.next()` 之前由 [`parse_text`] 认领 key。

use cssparser::{Parser, Token};
use zephyra_core::core::Color;
use zephyra_core::property::{PropertyKey, PropertyValue};

use super::value_core::{parse_hex_color, unexpected};
use crate::parse::ZstyleParser;

/// 扩展契约实现：`None` = 这个 key 不是高级文字属性。
///
/// ⚠ 先认领 key，再让内部 helper 消费 token；函数 / 多 token 写法不能被通用分支
/// 提前吃掉第一个 token。
pub(crate) fn parse_text(
    input: &mut cssparser::Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &'static PropertyKey,
) -> Option<Result<PropertyValue, ()>> {
    if is_advanced_text_key(key) {
        return Some(parse_advanced_text(input, p, line, key));
    }
    None
}

fn is_advanced_text_key(key: &PropertyKey) -> bool {
    matches!(
        key.name(),
        "Text.Align"
            | "Text.Direction"
            | "Text.Lcd"
            | "Text.Decoration"
            | "Text.DecorationStyle"
            | "Text.DecorationMode"
            | "Text.Hyphens"
            | "Text.Shadow"
            | "Text.Strut"
            | "Text.Variations"
            | "Font.Features"
            | "Text.Path"
    )
}

fn next_number(input: &mut Parser<'_, '_>) -> Option<f32> {
    match input.next().ok()? {
        Token::Number { value, .. } | Token::Dimension { value, .. } => Some(*value as f64 as f32),
        _ => None,
    }
}

fn next_word(input: &mut Parser<'_, '_>) -> Option<String> {
    match input.next().ok()? {
        Token::Ident(w) => Some(w.as_ref().to_ascii_lowercase()),
        _ => None,
    }
}

/// 读一个标识符，跳过列表分隔符（`,`）。`font-features: a=1, b=0` 必需。
fn next_word_list(input: &mut Parser<'_, '_>) -> Option<String> {
    loop {
        match input.next().ok()? {
            Token::Comma => continue,
            Token::Ident(w) => return Some(w.as_ref().to_ascii_lowercase()),
            _ => return None,
        }
    }
}

fn bad_value(
    p: &mut ZstyleParser<'_>,
    line: u32,
    what: &str,
    expected: &[&str],
) -> Result<PropertyValue, ()> {
    p.errors
        .push(unexpected(p, line, &format!("invalid {what}."), expected));
    Err(())
}

fn parse_advanced_text(
    input: &mut Parser<'_, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &PropertyKey,
) -> Result<PropertyValue, ()> {
    use zephyra_core::text::{
        LcdOrder, StrutStyle, TextAlign, TextDecoration, TextDecorationMode, TextDecorationStyle,
        TextDirection, TextPath, TextShadow,
    };

    match key.name() {
        "Text.Align" => {
            let w = next_word(input).ok_or(())?;
            let v = match w.as_str() {
                "left" => TextAlign::Left,
                "center" => TextAlign::Center,
                "right" => TextAlign::Right,
                "justify" => TextAlign::Justify,
                _ => {
                    return bad_value(
                        p,
                        line,
                        "text-align",
                        &["left", "center", "right", "justify"],
                    )
                }
            };
            Ok(PropertyValue::custom(v))
        }
        "Text.Direction" => {
            let w = next_word(input).ok_or(())?;
            let v = match w.as_str() {
                "auto" => TextDirection::Auto,
                "ltr" => TextDirection::Ltr,
                "rtl" => TextDirection::Rtl,
                _ => return bad_value(p, line, "text-direction", &["auto", "ltr", "rtl"]),
            };
            Ok(PropertyValue::custom(v))
        }
        "Text.Lcd" => {
            let w = next_word(input).ok_or(())?;
            let v = match w.as_str() {
                "rgb" => LcdOrder::Rgb,
                "bgr" => LcdOrder::Bgr,
                _ => return bad_value(p, line, "text-lcd", &["rgb", "bgr"]),
            };
            Ok(PropertyValue::custom(v))
        }
        "Text.DecorationStyle" => {
            let w = next_word(input).ok_or(())?;
            let v = match w.as_str() {
                "solid" => TextDecorationStyle::Solid,
                "double" => TextDecorationStyle::Double,
                "dotted" => TextDecorationStyle::Dotted,
                "dashed" => TextDecorationStyle::Dashed,
                "wavy" => TextDecorationStyle::Wavy,
                _ => {
                    return bad_value(
                        p,
                        line,
                        "text-decoration-style",
                        &["solid", "double", "dotted", "dashed", "wavy"],
                    )
                }
            };
            Ok(PropertyValue::custom(v))
        }
        "Text.DecorationMode" => {
            let w = next_word(input).ok_or(())?;
            let v = match w.as_str() {
                "through" => TextDecorationMode::Through,
                "gaps" => TextDecorationMode::Gaps,
                _ => return bad_value(p, line, "text-decoration-mode", &["through", "gaps"]),
            };
            Ok(PropertyValue::custom(v))
        }
        "Text.Decoration" => {
            let mut d = TextDecoration::default();
            let mut any = false;
            while let Some(w) = next_word(input) {
                match w.as_str() {
                    "none" => {
                        d = TextDecoration::default();
                        any = true;
                    }
                    "underline" => {
                        d.underline = true;
                        any = true;
                    }
                    "strikethrough" => {
                        d.strikethrough = true;
                        any = true;
                    }
                    "overline" => {
                        d.overline = true;
                        any = true;
                    }
                    _ => {
                        return bad_value(
                            p,
                            line,
                            "text-decoration",
                            &["none", "underline", "strikethrough", "overline"],
                        )
                    }
                }
            }
            if !any {
                return bad_value(
                    p,
                    line,
                    "text-decoration",
                    &["none", "underline", "strikethrough", "overline"],
                );
            }
            Ok(PropertyValue::custom(d))
        }
        "Text.Hyphens" => {
            let w = next_word(input).ok_or(())?;
            let v = match w.as_str() {
                "true" | "on" => true,
                "false" | "off" => false,
                _ => return bad_value(p, line, "text-hyphens", &["true", "false"]),
            };
            Ok(PropertyValue::bool(v))
        }
        "Text.Shadow" => {
            let dx = next_number(input).ok_or(())?;
            let dy = next_number(input).ok_or(())?;
            let blur = next_number(input).ok_or(())?;
            let color = match input.next().map_err(|_| ())? {
                Token::Hash(h) | Token::IDHash(h) => parse_hex_color(h).ok_or(())?,
                _ => Color::rgba(0.0, 0.0, 0.0, 0.5),
            };
            Ok(PropertyValue::custom(TextShadow {
                color,
                offset: zephyra_core::core::Point::new(dx, dy),
                blur_sigma: blur,
            }))
        }
        "Text.Strut" => {
            let ascent = next_number(input).ok_or(())?;
            let descent = next_number(input).ok_or(())?;
            let leading = next_number(input).ok_or(())?;
            let mut force = false;
            if let Some(w) = next_word(input) {
                if w == "force" {
                    force = true;
                }
            }
            Ok(PropertyValue::custom(StrutStyle {
                ascent: Some(ascent),
                descent: Some(descent),
                leading: Some(leading),
                force,
            }))
        }
        "Text.Variations" | "Font.Features" => {
            let variations = key.name() == "Text.Variations";
            let mut out_v: Vec<([u8; 4], f32)> = Vec::new();
            let mut out_f: Vec<(u32, u32)> = Vec::new();
            while let Some(tag) = next_word_list(input) {
                if tag.len() != 4 {
                    return bad_value(p, line, key.name(), &["wght=700", "tnum=1"]);
                }
                let mut b = [0u8; 4];
                b.copy_from_slice(tag.as_bytes());
                // 允许 `wght=700` 或 `wght 700`。
                match input.next().ok() {
                    Some(Token::Delim('=')) => {}
                    Some(t) => {
                        // 已经取到 token：若不是数字就报错。
                        let value = match t {
                            Token::Number { value, .. } | Token::Dimension { value, .. } => {
                                *value as f64 as f32
                            }
                            _ => return bad_value(p, line, key.name(), &["wght=700", "tnum=1"]),
                        };
                        if variations {
                            out_v.push((b, value));
                        } else {
                            out_f.push((u32::from_be_bytes(b), value as u32));
                        }
                        continue;
                    }
                    None => break,
                }
                let value = next_number(input).ok_or(())?;
                if variations {
                    out_v.push((b, value));
                } else {
                    out_f.push((u32::from_be_bytes(b), value as u32));
                }
            }
            if variations {
                Ok(PropertyValue::custom(out_v))
            } else {
                Ok(PropertyValue::custom(out_f))
            }
        }
        "Text.Path" => {
            let token = input.next().map_err(|_| ())?;
            let Token::Function(name) = token else {
                return bad_value(p, line, "text-path", &["arc(120px)"]);
            };
            if !name.as_ref().eq_ignore_ascii_case("arc") {
                return bad_value(p, line, "text-path", &["arc(120px)"]);
            }
            let radius = input
                .parse_nested_block(|args| Ok::<_, cssparser::ParseError<()>>(next_number(args)))
                .map_err(|_| ())?
                .ok_or(())?;
            Ok(PropertyValue::custom(TextPath::Arc { radius }))
        }
        _ => Err(()),
    }
}
