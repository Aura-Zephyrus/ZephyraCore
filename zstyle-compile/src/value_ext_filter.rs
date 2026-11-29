//! WP4 扩展值解析：`blend-mode`、扩展 `filter:` 链、`box-shadow` 糖、`text-shadow` 令牌。
//!
//! # 扩展契约（见 docs/ZSTYLE_CSS_COVERAGE.md §6.1）
//!
//! [`parse_filter_ext`] 只认自己的 key；不认的返回 `None`。所有分支都**先认领 key**，
//! 再消费 token —— 函数列表必须在未推进的 `input` 上解析。
//!
//! # 本模块与现有 `value_filter` / `value_text` 的关系
//!
//! 集成时本模块的分派必须放在 `value_filter::parse_filter` 与 `value_text::parse_text`
//! **之前**：它对 `FILTER` / `TEXT_SHADOW` 是"完整接管"（含现有语法的超集），
//! 因此放在前面不会丢任何既有写法；放在后面则这两个 key 被旧模块先认领，新增语法
//! 永远走不到。详见最终报告里的集成清单。
//!
//! # 能力边界
//!
//! `brightness` / `contrast` / `saturate` / `hue-rotate` / `grayscale` / `sepia` /
//! `invert` / `opacity`（颜色矩阵滤镜）与 `isolation` 需要 core 新增值类型与渲染支持，
//! 本轮**不**接受这些语法（避免"语法过了但像素没变"的静默错误）。见报告里的 🔴 标记。

use cssparser::{Parser, Token};
use zephyra_core::core::{Color, Point};
use zephyra_core::filter::{BlendMode, Filter, FilterChain};
use zephyra_core::property::{PropertyKey, PropertyValue};
// Manifest-directed (P0): the token-carrying type lives in core so the style
// getter can resolve it against the current theme.
pub(crate) use zephyra_core::text::TextShadowToken;

use super::value_core::{parse_hex_color, unexpected};
use crate::errors::Error;
use crate::parse::ZstyleParser;

/// 扩展契约实现。`None` = 这个 key 不归 WP4。
pub(crate) fn parse_filter_ext(
    input: &mut cssparser::Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &'static PropertyKey,
) -> Option<Result<PropertyValue, ()>> {
    // G33：key / 值类型 / 29 个 core 值 / paint 消费都已存在，只缺这张关键字表。
    if std::ptr::eq(key, &zephyra_core::props::BLEND_MODE) {
        return Some(parse_blend_mode(input, p, line));
    }
    // G34–G36 + G42：完整接管 filter 链（含旧语法）+ 按值形状识别 box-shadow 糖。
    if std::ptr::eq(key, &zephyra_core::props::FILTER) {
        return Some(parse_filter_chain_ext(input, p, line));
    }
    // G42：若集成方选择新增专用 key（名 "BoxShadow"），按名字认领；
    // 若选择别名 `box-shadow` → FILTER，则上面的值形状分支已经覆盖。
    if key.name() == "BoxShadow" {
        return Some(parse_box_shadow(input, p, line, None));
    }
    // G44：完整接管 text-shadow（旧语法保持不变），额外接受第 4 个 token 为 @令牌。
    if std::ptr::eq(key, &zephyra_core::props::TEXT_SHADOW) {
        return Some(parse_text_shadow_ext(input, p, line));
    }
    None
}

// ---------------------------------------------------------------------------
// G33 — blend-mode
// ---------------------------------------------------------------------------

/// 诊断提示里列出的关键字（CSS 16 个 + 常用别名）。
pub(crate) const BLEND_MODE_WORDS: &[&str] = &[
    "normal",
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
    "src-over",
    "clear",
    "src-in",
    "dst-out",
    "xor",
    "plus",
    "modulate",
];

/// 关键字 → core 的 29 值 `BlendMode`。大小写不敏感（调用方已转小写，这里也防一手）。
///
/// 16 个 CSS `mix-blend-mode` 关键字全部覆盖；`normal` 与 `src-over` 同义，
/// 对应 core 默认值 `SrcOver`。其余 13 个 core 值用 Porter-Duff / Skia 拼写暴露，
/// 保证 29 个 core 值从样式表都可达。
pub(crate) fn blend_mode_by_name(name: &str) -> Option<BlendMode> {
    let lower = name.to_ascii_lowercase();
    Some(match lower.as_str() {
        // CSS 的 16 个。CSS `normal` = 普通 alpha 合成 = Skia `SrcOver`。
        "normal" => BlendMode::SrcOver,
        "multiply" => BlendMode::Multiply,
        "screen" => BlendMode::Screen,
        "overlay" => BlendMode::Overlay,
        "darken" => BlendMode::Darken,
        "lighten" => BlendMode::Lighten,
        "color-dodge" => BlendMode::ColorDodge,
        "color-burn" => BlendMode::ColorBurn,
        "hard-light" => BlendMode::HardLight,
        "soft-light" => BlendMode::SoftLight,
        "difference" => BlendMode::Difference,
        "exclusion" => BlendMode::Exclusion,
        "hue" => BlendMode::Hue,
        "saturation" => BlendMode::Saturation,
        "color" => BlendMode::Color,
        "luminosity" => BlendMode::Luminosity,
        // 其余 core 值 + 别名（key-scoped，不会污染别的属性）。
        "src-over" | "source-over" => BlendMode::SrcOver,
        "clear" => BlendMode::Clear,
        "src" | "source" => BlendMode::Src,
        "dst" | "destination" => BlendMode::Dst,
        "dst-over" | "destination-over" => BlendMode::DstOver,
        "src-in" | "source-in" => BlendMode::SrcIn,
        "dst-in" | "destination-in" => BlendMode::DstIn,
        "src-out" | "source-out" => BlendMode::SrcOut,
        "dst-out" | "destination-out" => BlendMode::DstOut,
        "src-atop" | "source-atop" => BlendMode::SrcATop,
        "dst-atop" | "destination-atop" => BlendMode::DstATop,
        "xor" => BlendMode::Xor,
        "plus" | "add" | "lighter" => BlendMode::Plus,
        "modulate" => BlendMode::Modulate,
        _ => return None,
    })
}

/// `blend-mode: <keyword>`。关键字非法时报一条带候选表的错误。
pub(crate) fn parse_blend_mode(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let word = match input.next().map_err(|_: cssparser::BasicParseError| ())? {
        Token::Ident(w) => w.as_ref().to_ascii_lowercase(),
        _ => String::new(),
    };
    match blend_mode_by_name(&word) {
        Some(mode) => Ok(PropertyValue::blend_mode(mode)),
        None => {
            p.errors.push(unexpected(
                p,
                line,
                &format!("unknown blend mode '{word}'."),
                BLEND_MODE_WORDS,
            ));
            Err(())
        }
    }
}

// ---------------------------------------------------------------------------
// G34–G36, G42 — filter 链
// ---------------------------------------------------------------------------

/// 已从 `input` 读出的第一个 token 的**自有**副本。
///
/// 不能把 `Token<'i>` 借用跨多次 `input.next()` 保存（会触发 E0499），所以在这里
/// 就把需要的信息拷成拥有所有权的枚举。
enum FirstToken {
    Number(f32),
    Function(String),
    NoneKeyword,
    Separator,
    /// A8：既不是函数也不是分隔符的 token —— 未注册语法，必须拒绝。
    Garbage,
    End,
}

/// 循环里读下一个 filter token，同样立刻转成自有副本。
enum FilterToken {
    Function(String),
    NoneKeyword,
    Separator,
    Garbage,
    End,
}

fn read_filter_token(input: &mut Parser) -> FilterToken {
    match input.next() {
        Ok(Token::Ident(w)) if w.eq_ignore_ascii_case("none") => FilterToken::NoneKeyword,
        Ok(Token::Function(name)) => FilterToken::Function(name.as_ref().to_ascii_lowercase()),
        Ok(Token::Comma) => FilterToken::Separator,
        // A8：EOF 才是正常结束；其它 token 是链尾垃圾，不能被当成 End 吞掉。
        Ok(_) => FilterToken::Garbage,
        Err(_) => FilterToken::End,
    }
}

/// 滤镜链的参数默认值（与 `value_filter.rs` 保持一致）。
const DEFAULT_BEZEL_PX: f32 = 20.0;
const DEFAULT_IOR: f32 = 1.5;

/// 扩展的 `filter:` 链。
///
/// 支持旧语法 `blur` / `drop-shadow` / `refraction`，以及本轮新增的
/// `backdrop-blur` / `lens` / `pixel-offset`。`none` 仍按"清空已收集"处理。
///
/// 另外：若第一个 token 是数字/长度（而非函数/关键字），按 G42 的 `box-shadow`
/// 糖解析成一个 `drop-shadow` 滤镜。`filter` 本身不接受裸数字，所以两者无歧义。
pub(crate) fn parse_filter_chain_ext(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let first = match input.next() {
        Ok(Token::Number { value, .. }) | Ok(Token::Dimension { value, .. }) => {
            FirstToken::Number(*value)
        }
        Ok(Token::Ident(w)) if w.eq_ignore_ascii_case("none") => FirstToken::NoneKeyword,
        Ok(Token::Function(name)) => FirstToken::Function(name.as_ref().to_ascii_lowercase()),
        Ok(Token::Comma) => FirstToken::Separator,
        Ok(_) => FirstToken::Garbage,
        Err(_) => FirstToken::End,
    };

    if let FirstToken::Number(n) = first {
        return parse_box_shadow(input, p, line, Some(n));
    }

    let mut filters: Vec<Filter> = Vec::new();
    let mut token = match first {
        FirstToken::NoneKeyword => FilterToken::NoneKeyword,
        FirstToken::Function(name) => FilterToken::Function(name),
        FirstToken::Separator => FilterToken::Separator,
        FirstToken::Garbage => FilterToken::Garbage,
        FirstToken::End | FirstToken::Number(_) => FilterToken::End,
    };

    loop {
        match token {
            FilterToken::NoneKeyword => {
                filters.clear();
                token = read_filter_token(input);
            }
            FilterToken::Separator => {
                token = read_filter_token(input);
            }
            FilterToken::Garbage => {
                // A8 gate：未注册的 motion-*/state-selector 等裸 token 不许
                // 被当作链尾静默吞掉。
                p.errors.push(unexpected(
                    p,
                    line,
                    "unregistered syntax in filter chain is rejected.",
                    &[
                        "blur(4px)",
                        "drop-shadow(0px 4px 6px #000000a0)",
                        "pixel-offset(6px, 14px)",
                        "none",
                    ],
                ));
                return Err(());
            }
            FilterToken::End => break,
            FilterToken::Function(name) => {
                let got = input.parse_nested_block(|args| {
                    Ok::<_, cssparser::ParseError<()>>(filter_by_name_ext(&name, args))
                });
                match got {
                    Ok(Some(f)) => filters.push(f),
                    _ => {
                        p.errors.push(unexpected(
                            p,
                            line,
                            &format!("unknown or malformed filter '{name}(...)'."),
                            &[
                                "blur(4px)",
                                "drop-shadow(0px 4px 6px #000000a0)",
                                "backdrop-blur(8px)",
                                "lens(24px, 12px)",
                                "pixel-offset(6px, 14px)",
                                "none",
                            ],
                        ));
                        return Err(());
                    }
                }
                token = read_filter_token(input);
            }
        }
    }
    // A8 gate：链解析完必须吃干净整段输入，否则 trailing garbage 会静默通过。
    if !input.is_exhausted() {
        p.errors.push(unexpected(
            p,
            line,
            "unregistered syntax after filter chain is rejected.",
            &["blur(4px)", "drop-shadow(0px 4px 6px #000000a0)", "none"],
        ));
        return Err(());
    }
    Ok(PropertyValue::filter(FilterChain::new(filters)))
}

/// 函数名 → core `Filter`。复用 core 已有变体，不引入任何新值类型。
pub(crate) fn filter_by_name_ext(name: &str, args: &mut Parser) -> Option<Filter> {
    let mut nums: Vec<f32> = Vec::new();
    let mut col: Option<Color> = None;
    loop {
        match args.next() {
            Ok(Token::Number { value, .. }) | Ok(Token::Dimension { value, .. }) => {
                nums.push(*value)
            }
            Ok(Token::Percentage { unit_value, .. }) => nums.push(*unit_value),
            Ok(Token::IDHash(h) | Token::Hash(h)) => col = parse_hex_color(h),
            Ok(Token::Comma) => {}
            _ => break,
        }
    }
    let dim = |i: usize| nums.get(i).copied();
    match name {
        // 旧语法（与 value_filter.rs 逐项一致，保证无回归）。
        "blur" => match (dim(0), dim(1)) {
            (Some(x), Some(y)) => Some(Filter::Blur {
                sigma_x: x,
                sigma_y: y,
            }),
            (Some(x), None) => Some(Filter::Blur {
                sigma_x: x,
                sigma_y: x,
            }),
            _ => None,
        },
        "refraction" => dim(0).map(|strength| Filter::Refraction {
            strength,
            bezel: dim(1).unwrap_or(DEFAULT_BEZEL_PX),
            dispersion: dim(2).unwrap_or(0.0),
            ior: dim(3).unwrap_or(DEFAULT_IOR),
        }),
        "drop-shadow" if nums.len() >= 2 => Some(Filter::DropShadow {
            color: col.unwrap_or(Color::rgba(0.0, 0.0, 0.0, 0.4)),
            offset: Point::new(nums[0], nums[1]),
            sigma: dim(2).unwrap_or(0.0),
        }),
        // G34 — `backdrop-blur(<σ>)` = `material: frosted` + `material-params: <σ>`。
        "backdrop-blur" => dim(0).map(|sigma| Filter::BackdropBlur { sigma }),
        // G35 — `lens(<倒角带>, <位移>)`；core `Lens` 要求两个参数都有效。
        "lens" => match (dim(0), dim(1)) {
            (Some(refraction_height), Some(refraction_amount)) => Some(Filter::Lens {
                refraction_height,
                refraction_amount,
            }),
            _ => None,
        },
        // G36 — `pixel-offset(<amount>[, <bezel>])`；bezel 用玻璃默认值兜底。
        "pixel-offset" => dim(0).map(|amount| Filter::PixelOffset {
            amount,
            bezel: dim(1).unwrap_or(zephyra_core::filter::Material::GLASS_OFFSET_BEZEL),
        }),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// G42 — box-shadow 糖
// ---------------------------------------------------------------------------

/// `box-shadow: dx dy [blur] [#hex|transparent]` → 一条 `drop-shadow` 滤镜。
///
/// 不透明盒子的 alpha 剪影就是盒子本身，所以这条糖对"实心矩形 + 偏移阴影"是精确的；
/// 复杂形状得到的是 alpha 剪影阴影（见 G42 文档）。
///
/// `first_number` 是分派层已经读出的第一个数（值形状检测时）；专用 key 路径传 `None`。
pub(crate) fn parse_box_shadow(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    first_number: Option<f32>,
) -> Result<PropertyValue, ()> {
    let mut nums: Vec<f32> = Vec::new();
    if let Some(n) = first_number {
        nums.push(n);
    }
    let mut color: Option<Color> = None;
    loop {
        match input.next() {
            Ok(Token::Number { value, .. }) | Ok(Token::Dimension { value, .. }) => {
                nums.push(*value)
            }
            Ok(Token::Percentage { unit_value, .. }) => nums.push(*unit_value),
            Ok(Token::IDHash(h) | Token::Hash(h)) => color = parse_hex_color(h),
            Ok(Token::Ident(w)) if w.eq_ignore_ascii_case("transparent") => {
                color = Some(Color::rgba(0.0, 0.0, 0.0, 0.0));
            }
            Ok(Token::Comma) => {}
            Ok(_) | Err(_) => break,
        }
    }
    if nums.len() < 2 {
        p.errors.push(unexpected(
            p,
            line,
            "box-shadow expects at least dx and dy numbers.",
            &["0 4px 8px #00000080", "0 0 6px"],
        ));
        return Err(());
    }
    let shadow = Filter::DropShadow {
        color: color.unwrap_or(Color::rgba(0.0, 0.0, 0.0, 0.4)),
        offset: Point::new(nums[0], nums[1]),
        sigma: nums.get(2).copied().unwrap_or(0.0),
    };
    Ok(PropertyValue::filter(FilterChain::single(shadow)))
}

// ---------------------------------------------------------------------------
// G44 — text-shadow 的 @令牌颜色
// ---------------------------------------------------------------------------

/// 颜色是 `@令牌` 时的 text-shadow 载荷。
///
/// `TextShadow.color` 的类型是 `Color`，装不下资源键；本类型把键原样带到主题解析阶段，
/// 由 core 在应用时解析成真正的 `Color`（见报告里的 🟡 核心改动项）。
/// `#hex` 写法仍然产出原来的 `zephyra_core::text::TextShadow`，零行为变化。
fn next_number(input: &mut Parser) -> Option<f32> {
    match input.next().ok()? {
        Token::Number { value, .. } | Token::Dimension { value, .. } => Some(*value),
        _ => None,
    }
}

fn bad_text_shadow(p: &ZstyleParser<'_>, line: u32) -> Error {
    unexpected(
        p,
        line,
        "text-shadow expects dx dy blur and an optional color.",
        &["2px 3px 1px #00000080", "0 2px 4px @accent_fill"],
    )
}

/// `text-shadow: dx dy blur <#hex|@token|transparent>`。
pub(crate) fn parse_text_shadow_ext(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    use zephyra_core::text::TextShadow;

    let dx = match next_number(input) {
        Some(v) => v,
        None => {
            p.errors.push(bad_text_shadow(p, line));
            return Err(());
        }
    };
    let dy = match next_number(input) {
        Some(v) => v,
        None => {
            p.errors.push(bad_text_shadow(p, line));
            return Err(());
        }
    };
    let blur = match next_number(input) {
        Some(v) => v,
        None => {
            p.errors.push(bad_text_shadow(p, line));
            return Err(());
        }
    };

    let token = match input.next() {
        Ok(Token::Hash(h) | Token::IDHash(h)) => {
            let color = match parse_hex_color(h) {
                Some(c) => c,
                None => {
                    p.errors.push(bad_text_shadow(p, line));
                    return Err(());
                }
            };
            return Ok(PropertyValue::custom(TextShadow {
                color,
                offset: Point::new(dx, dy),
                blur_sigma: blur,
            }));
        }
        Ok(Token::Ident(w)) if w.eq_ignore_ascii_case("transparent") => {
            return Ok(PropertyValue::custom(TextShadow {
                color: Color::rgba(0.0, 0.0, 0.0, 0.0),
                offset: Point::new(dx, dy),
                blur_sigma: blur,
            }));
        }
        // G44：这里原本落到兜底分支被静默换成默认黑；现在保留令牌键。
        Ok(Token::AtKeyword(t)) => Some(t.to_string().into()),
        // 其它 token（含 EOF）保持与旧解析器一致：用默认颜色，不报错。
        Ok(_) | Err(_) => None,
    };

    match token {
        Some(color_token) => Ok(PropertyValue::custom(TextShadowToken {
            offset: Point::new(dx, dy),
            blur_sigma: blur,
            color_token,
        })),
        None => Ok(PropertyValue::custom(TextShadow {
            color: Color::rgba(0.0, 0.0, 0.0, 0.5),
            offset: Point::new(dx, dy),
            blur_sigma: blur,
        })),
    }
}
