//! CSS 值 → [`PropertyValue`]。
//!
//! # 支持哪些，全部**显式**列出来
//!
//! | CSS 写法 | 变成 |
//! |---|---|
//! | `12` | `Float(12.0)` |
//! | `12px` | `Float(12.0)`（单位记都不记） |
//! | `#rgb` | `Color` |
//! | `#rrggbb` | `Color` |
//! | `#rrggbbaa` | `Color` |
//! | `transparent` | `Color(0,0,0,0)` |
//! | `@令牌` | `Resource("令牌")` |
//!
//! # 其余一律报错，**不猜**
//!
//! 猜是最坏的选项：`background: 233px` 会变成一个看起来合法的颜色，
//! 而设计者看到的是错的东西。宁可编译不过。
//!
//! # 模块结构（Round 0 拆分，见 docs/ZSTYLE_CSS_COVERAGE.md §6.1）
//!
//! 本文件只保留薄分派层。实际解析按域拆分：
//!
//! - [`value_core`] — 标量 / 颜色 / 令牌 / 字符串、`enum_value`、`parse_hex_color`、`unexpected`。
//! - [`value_filter`] — `filter` 链、`material-params`、`decoration`、`clip-rect`、`corner-shape`。
//! - [`value_text`] — 12 个高级文字属性的枚举关键字与结构化值。
//! - [`value_ext_filter`] — P0：`blend-mode`、扩展 `filter:`、`box-shadow` 糖、`text-shadow @token`。
//! - [`value_ext_typography`] — P2：排版关键字与结构化值。
//! - [`value_ext_layout`] — P3：布局/网格/遮罩等结构化值。
//! - [`value_ext_transform`] — P4：`translate:`/`scale:` 糖与角度/变换值。
//! - [`value_ext_background`] — P5：渐变与背景层（🔴 语法层）。
//!
//! 每个领域模块都实现同一条**扩展契约**（新增 `value_ext_<domain>.rs` 时照抄）：
//!
//! ```text
//! pub(crate) fn parse_<domain>(
//!     input: &mut cssparser::Parser,
//!     p: &mut ZstyleParser<'_>,
//!     line: u32,
//!     key: &'static PropertyKey,
//! ) -> Option<Result<PropertyValue, ()>>;
//! ```
//!
//! `None` = “这个 key 不归我”；`Some(Ok(..))` / `Some(Err(()))` = 已处理（错误已记入 `p`）。
//!
//! # 分派顺序（有语义，不可随意调整）
//!
//! 1. **`value_ext_filter` 必须最先**：它对 `FILTER` / `TEXT_SHADOW` 是完整接管，
//!    是旧解析器的**超集**（多出 `backdrop-blur` / `lens` / `pixel-offset` /
//!    `box-shadow` 糖 / `@token` 颜色）。放后面会先被旧模块认领，新语法永远走不到。
//! 2. **`value_ext_typography` 必须在 `value_text` 之前**：同样是超集，多了 CSS
//!    拼写（`line-through`、`on`/`off`、quoted OpenType tags）。
//! 3. `value_ext_transform` / `value_ext_layout` / `value_ext_background` 在
//!    `value_core` 兜底之前：它们各自先认领 key，未认领的落到通用标量分支。
//!
//! 所有函数列表 / 多 token 分支都必须在 `input.next()` **之前**认领 key，
//! 通用分支才会看到未消费的第一个 token。

// `value.rs` 是文件模块，子模块默认会在 `src/value/` 下找；用 `#[path]` 把新文件
// 固定在 `src/` 根目录。
#[path = "value_core.rs"]
pub(crate) mod value_core;
#[path = "value_filter.rs"]
mod value_filter;
#[path = "value_text.rs"]
mod value_text;

// ---- 六个领域扩展（Round 1 集成） ----
#[path = "value_ext_filter.rs"]
pub(crate) mod value_ext_filter;
#[path = "value_ext_typography.rs"]
pub(crate) mod value_ext_typography;
// P3: 值类型已按 manifest  relocated 到 zephyra-core。保留同名 re-export，
// 让 `layout_ext_tests`（`use super::layout_extra::*`）仍然解析到同一批类型。
#[cfg(test)]
pub(crate) use zephyra_core::layout_extra;
#[path = "value_ext_layout.rs"]
mod value_ext_layout;
#[path = "value_ext_transform.rs"]
pub(crate) mod value_ext_transform;
// P4: value types were relocated to core so the 🟢 sugar can be expanded by
// core getters; re-export under the old path for the parser and its tests.
pub(crate) use zephyra_core::transform_values;
#[path = "value_ext_background.rs"]
mod value_ext_background;

// 纯解析单元测试：它们用 `super::*` 访问上面这些兄弟模块，所以必须声明在这里。
#[cfg(test)]
#[path = "background_tests.rs"]
mod background_tests;
#[cfg(test)]
#[path = "filter_ext_tests.rs"]
mod filter_ext_tests;
#[cfg(test)]
#[path = "layout_ext_tests.rs"]
mod layout_ext_tests;
#[cfg(test)]
#[path = "transform_tests.rs"]
mod transform_tests;
#[cfg(test)]
#[path = "typography_tests.rs"]
mod typography_tests;

use cssparser::{Parser, Token};
use zephyra_core::property::{PropertyKey, PropertyValue};

use super::parse::ZstyleParser;

/// 解析一个值。出错时把原因记进 `p`，返回 `Err(())`。
///
/// # 为什么返回 `Err(())` 而不是 `Err<Error>`
///
/// 因为错误已经记进去了；再包一层只会让调用方多做一次转发。
pub fn parse(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &'static PropertyKey,
) -> Result<PropertyValue, ()> {
    // P0：完整接管 filter / text-shadow / blend-mode（旧解析器的超集）。
    if let Some(result) = value_ext_filter::parse_filter_ext(input, p, line, key) {
        return result;
    }
    // P2：完整接管排版键（旧 value_text 的超集，含 CSS 别名拼写）。
    if let Some(result) = value_ext_typography::parse_typography_ext(input, p, line, key) {
        return result;
    }
    // 旧的高级文字属性（未被 P2 认领的部分）。
    if let Some(result) = value_text::parse_text(input, p, line, key) {
        return result;
    }
    // 旧的 filter 家族：material-params / decoration / clip-rect / corner-shape。
    // FILTER / TEXT_SHADOW / BLEND_MODE 已被 P0 先行认领，不会再到这里。
    if let Some(result) = value_filter::parse_filter(input, p, line, key) {
        return result;
    }
    // P4 / P3 / P5：各模块只认领自己的 key，其余返回 None。
    if let Some(result) = value_ext_transform::parse_transform_ext(input, p, line, key) {
        return result;
    }
    if let Some(result) = value_ext_layout::parse_layout_ext(input, p, line, key) {
        return result;
    }
    if let Some(result) = value_ext_background::parse_background_ext(input, p, line, key) {
        return result;
    }
    // P1: zstyle 原生 motion 词汇（语法层校验 + 原样保存，驱动仍以 .enter-N 推进）。
    if let Some(result) = parse_motion(input, p, line, key) {
        return result;
    }
    // 通用标量 / 颜色 / 令牌 / 字符串。
    value_core::parse_scalar(input, p, line, key)
}

/// P1 的 `motion*` 声明：按 `selector_ext::apply_motion_declaration` 校验语法，
/// 再把原文保存为字符串属性。没有 getter 消费它们——这是刻意的，见文档附录。
fn parse_motion(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &'static PropertyKey,
) -> Option<Result<PropertyValue, ()>> {
    let name = match key.name() {
        "Motion" => "motion",
        "Motion.Step" => "motion-step",
        "Motion.Duration" => "motion-duration",
        "Motion.Delay" => "motion-delay",
        "Motion.Easing" => "motion-easing",
        "Motion.Iterations" => "motion-iterations",
        _ => return None,
    };
    let text = match input.next() {
        Ok(Token::Ident(w)) | Ok(Token::AtKeyword(w)) => w.to_string(),
        Ok(Token::Number { value, .. }) => value.to_string(),
        Ok(Token::Dimension { value, unit, .. }) => format!("{value}{unit}"),
        Ok(Token::Percentage { unit_value, .. }) => format!("{}%", unit_value * 100.0),
        _ => {
            p.errors.push(value_core::unexpected(
                p,
                line,
                &format!("invalid {name}."),
                &[
                    "motion: enter-3",
                    "motion-duration: 240ms",
                    "motion-iterations: infinite",
                ],
            ));
            return Some(Err(()));
        }
    };
    if name == "motion-step" {
        match text.parse::<u32>() {
            Ok(step) if (1..=8).contains(&step) => {
                return Some(Ok(PropertyValue::int(step as i32)))
            }
            _ => {
                p.errors.push(value_core::unexpected(
                    p,
                    line,
                    "motion-step must be an integer from 1 to 8.",
                    &["motion-step: 3"],
                ));
                return Some(Err(()));
            }
        }
    }
    let mut spec = zephyra_style::state::MotionSpec::default();
    if let Err(e) = crate::selector_ext::apply_motion_declaration(&mut spec, name, &text) {
        p.errors.push(value_core::unexpected(
            p,
            line,
            &format!("invalid {name}: {}.", e.message),
            &[
                "motion: enter",
                "motion-easing: ease-out",
                "motion-iterations: 2",
            ],
        ));
        return Some(Err(()));
    }
    Some(Ok(PropertyValue::Str(text.into())))
}
