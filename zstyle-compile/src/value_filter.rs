//! 滤镜 / 材质 / 装饰 / 裁剪 / 圆角形状的解析。
//!
//! 这些属性的共同点是**值不是单个 token**：`filter` 是函数链，`material-params`
//! 与 `clip-rect` 是数值列表，`corner-shape` 可能是函数名。因此它们必须在
//! `input.next()` 之前由 [`parse_filter`] 认领 key，不能让通用分支吃掉第一个 token。

use cssparser::{Parser, Token};
use zephyra_core::property::{PropertyKey, PropertyValue};

use super::value_core::{parse_hex_color, unexpected};
use crate::parse::ZstyleParser;

/// 扩展契约实现：`None` = 这个 key 不归 filter 域。
///
/// ⚠ 所有分支都只检查 `key`，**绝不**提前调用 `input.next()`；函数 / 列表值必须
/// 从尚未推进的 `input` 上解析。
pub(crate) fn parse_filter(
    input: &mut cssparser::Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &'static PropertyKey,
) -> Option<Result<PropertyValue, ()>> {
    // `filter` 是**函数列表**而不是单个 token，必须在取 token 之前分流：
    // `Token::Function` 之后要递归进它的参数解析器，而通用分支只看表层。
    if std::ptr::eq(key, &zephyra_core::props::FILTER) {
        return Some(parse_filter_chain(input, p, line));
    }
    // `material-params` 是**空格/逗号分隔的数值列表**（最多 4 个），也要在
    // `input.next()` 之前分流：通用分支只取一个 token。
    if std::ptr::eq(key, &zephyra_core::props::MATERIAL_PARAMS) {
        return Some(parse_material_params(input, p, line));
    }
    // `decoration` 是**关键字**（`none` / `glass` / `control`），不走通用分支的
    // 关键字表 —— 那批关键字是枚举词汇（`column` / `center` …），与这里不是一套。
    if std::ptr::eq(key, &zephyra_core::props::DECORATIONS) {
        return Some(parse_decorations(input, p, line));
    }
    // `clip-rect` 是**四个数值列表**（`x y w h`），与 `material-params` 一样在
    // `input.next()` 之前分流：通用分支只取一个 token。
    if std::ptr::eq(key, &zephyra_core::props::CLIP_RECT) {
        return Some(parse_clip_rect(input, p, line));
    }
    // `corner-shape`：CSS 关键字（`round`/`squircle`/…）或函数 `superellipse(K)`。
    if std::ptr::eq(key, &zephyra_core::props::CORNER_SHAPE) {
        return Some(parse_corner_shape(input, p, line));
    }
    None
}

/// 解析 `filter:` 的值：逗号分隔的滤镜函数列表。
///
/// # 支持的写法
///
/// ```text
/// filter: none
/// filter: blur(4px)
/// filter: blur(4px, 6px)
/// filter: refraction(16px, 0.3)
/// filter: blur(3px) refraction(12px, 0.25)
/// filter: drop-shadow(0px 4px 6px #000000a0)
/// ```
///
/// # 为什么用 CSS 的函数语法而不是自定义写法
///
/// `blur(...)` / `drop-shadow(...)` 是 **CSS 原生**的 filter 语法。本仓既然
/// 已经有 `filter` 这个属性名，用同一个语法可以让样式表在别的 CSS 引擎里
/// 大致也能读 —— 而自定义语法只会让"迁移一份样式表"这件事变成逐行重写。
///
/// # `refraction` 是本仓**扩展**，不是 CSS 标准
///
/// 它没有 CSS 对应物，因为主流 CSS 里还没有这一档效果。放在这里而不是另起
/// 一套语法，是为了让它能和 `blur` 混在同一条链里（玻璃面板通常两者都要）。
///
/// # 为什么 `dispersion` 可省
///
/// 只写 `refraction(16px)` 时色散为 0 —— 单通道位移。多数场景够用，且参数
/// 越少越不容易写出"看不出差别"的样式。
fn parse_filter_chain(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    use zephyra_core::filter::{Filter, FilterChain};

    let mut filters: Vec<Filter> = Vec::new();
    loop {
        // ⚠ token 必须先落进一个**独立变量**再 match。
        //
        // 直接 `match input.next() { ... }` 时，scrutinee 的临时值活到整个
        // match 结束，于是分支里再调 `input.parse_nested_block(...)` 就是
        // 「可变借用 + 不可变借用」⇒ E0499。
        let token = input.next();
        let function_name: Option<String> = match token {
            Ok(Token::Ident(w)) if w.eq_ignore_ascii_case("none") => {
                // `none` 清空已收集的。`filter: blur(2px) none` 按 CSS 是无效的，
                // 这里宽松处理 —— 报错只会让设计者困惑而不会让他改对。
                filters.clear();
                continue;
            }
            // 函数名取**自有**副本：`token` 在下一轮就被丢掉了，而
            // `parse_nested_block` 的闭包还要用它。
            Ok(Token::Function(name)) => Some(name.as_ref().to_ascii_lowercase()),
            // 逗号分隔符本身跳过。
            Ok(Token::Comma) => continue,
            // A8：空白不是 token（cssparser 默认跳过）。任何其它 token 都是
            // 函数链后面的垃圾 —— 静默吞掉会让未注册的 motion-*/state-selector
            // 写法「语法过了但没人消费」，必须当场报错。
            Ok(_) => {
                p.errors.push(unexpected(
                    p,
                    line,
                    "unexpected trailing token in filter; unregistered syntax is rejected.",
                    &[
                        "blur(4px)",
                        "refraction(24px, 20px, 0.3, 1.5)",
                        "drop-shadow(0px 4px 6px #000000a0)",
                        "none",
                    ],
                ));
                return Err(());
            }
            // EOF = 列表结束。
            Err(_) => break,
        };
        let Some(lower) = function_name else {
            p.errors.push(unexpected(
                p,
                line,
                "expected a filter function here.",
                &[
                    "blur(4px)",
                    "refraction(24px, 20px, 0.3, 1.5)",
                    "drop-shadow(0px 4px 6px #000000a0)",
                    "none",
                ],
            ));
            return Err(());
        };
        // ⚠ `parse_nested_block` 是**解析器**上的方法，不是函数名上的 ——
        // 它负责把「已经进入 `(` 之后」这个状态传给闭包，并吃掉闭括号。
        // 直接在 `input.next()` 上读参数会立刻拿到 `Err`，于是所有函数都被
        // 判成「参数缺失」—— 症状是每一条 filter 规则都报错，而函数名明明对。
        let got = input.parse_nested_block(|args| {
            // 闭包返回 `ParseError<()>`（而不是 `Result<_, ()>`）—— cssparser
            // 的 HRTB 要求错误类型与它自己的类型一致。这里从不用它报错：
            // 解析失败一律回 `None`，由调用方统一生成**带提示**的那条错误。
            Ok::<_, cssparser::ParseError<()>>(filter_by_name(&lower, args))
        });
        match got {
            Ok(Some(f)) => filters.push(f),
            _ => {
                p.errors.push(unexpected(
                    p,
                    line,
                    &format!("unknown or malformed filter '{lower}(...)'."),
                    &[
                        "blur(4px)",
                        "blur(4px, 6px)",
                        "refraction(16px, 0.3)",
                        "drop-shadow(0px 4px 6px #000000a0)",
                        "none",
                    ],
                ));
                return Err(());
            }
        }
    }
    // A8 gate：链解析完必须吃干净整段输入。漏掉这一句时 trailing garbage
    // 会被上面的 break 悄悄吞掉，未注册语法因此永远不会被拒绝。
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

/// 解析 `material-params:` 的值：**空格 / 逗号分隔的数值列表**（最多 4 个）。
///
/// # 支持的写法
///
/// ```text
/// material-params: 12            /* 磨砂 σ = 12 */
/// material-params: 24 20 0.3 1.5 /* 液态玻璃：厚度 24 / 倒角 20 / 色散 0.3 / IOR 1.5 */
/// material-params: 24, 20, 0.3, 1.5
/// ```
///
/// 顺序固定：`<amount> <bezel> <dispersion> <ior>`。少写的项保持 `None`（用种类
/// 默认值）。单位（`px`）被忽略 —— 与其它数值属性一致（`12px` 等价 `12`）。
///
/// # 为什么不用函数语法
///
/// `filter:` 用 `refraction(24px, ...)` 是因为那是 CSS 原生 filter 语法。材质参数
/// 是本仓扩展，没有 CSS 对应物；写成裸数值列表最简单，也不必再编一个函数名。
fn parse_material_params(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let mut nums: Vec<f32> = Vec::new();
    loop {
        match input.next() {
            Ok(Token::Number { value, .. }) => nums.push(*value as f64 as f32),
            Ok(Token::Dimension { value, .. }) => nums.push(*value as f64 as f32),
            Ok(Token::Comma) => continue,
            // 空白不是 token（cssparser 默认跳过）；其余（含闭括号）= 结束。
            Ok(_) | Err(_) => break,
        }
    }
    if nums.is_empty() {
        p.errors.push(unexpected(
            p,
            line,
            "expected at least one number here.",
            &["12", "24 20 0.3 1.5", "24, 20, 0.3, 1.5"],
        ));
        return Err(());
    }
    Ok(PropertyValue::material_params(
        zephyra_core::filter::MaterialParams::from_numbers(&nums),
    ))
}

/// 解析 `clip-rect:` 的值：**四个数值**（`x y w h`，空格或逗号分隔）。
///
/// # 支持的写法
///
/// ```text
/// clip-rect: 0 0 200 200;
/// clip-rect: 10px, 10px, 100px, 100px;
/// ```
fn parse_clip_rect(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    let mut nums: Vec<f32> = Vec::new();
    loop {
        match input.next() {
            Ok(Token::Number { value, .. }) => nums.push(*value as f64 as f32),
            Ok(Token::Dimension { value, .. }) => nums.push(*value as f64 as f32),
            Ok(Token::Comma) => continue,
            // 空白不是 token（cssparser 默认跳过）；其余（含闭括号）= 结束。
            Ok(_) | Err(_) => break,
        }
    }
    if nums.len() != 4 {
        p.errors.push(unexpected(
            p,
            line,
            "expected exactly four numbers (x y w h).",
            &["0 0 200 200", "10 10 100 100"],
        ));
        return Err(());
    }
    Ok(PropertyValue::rect(zephyra_core::core::Rect::new(
        nums[0], nums[1], nums[2], nums[3],
    )))
}

/// 解析 `decoration:` 的值：一个**关键字**，选一整套玻璃装饰。
///
/// # 支持的写法
///
/// ```text
/// decoration: none;    /* 不装饰（默认） */
/// decoration: glass;   /* 大块玻璃：Directional 高光 + 24px 投影 + 24px 内阴影 */
/// decoration: control; /* 小控件：Ambient 高光（宽度 /1.5）+ 4px 投影 + 4px 内阴影 */
/// ```
///
/// # 为什么只有三档关键字
///
/// 三档之一一对应原版 `AndroidLiquidGlass` 的两个用法（`drawBackdrop` 的默认四件套
/// 与 `LiquidToggle` / `LiquidSlider` 的小控件四件套）外加"不装饰"。**参数不进来**：
/// 它们是物理量（半径 / 偏移 / 强度），既没有 `@令牌` 对应物，也不随主题变化 ——
/// 与 `filter:` 的 `refraction(...)` 同一条理由，参数由宿主在 Rust 侧按需调
/// （材质的档位调节面板即为一例）。
///
/// 层序（外投影在内容**之下**、高光与内阴影在内容**之上**）是契约，由
/// `zephyra_core::decoration` 定义，样式表无权改 —— 所以本属性没有"分层"语法。
fn parse_decorations(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    use zephyra_core::decoration::Decorations;

    let token = input.next().map_err(|_: cssparser::BasicParseError| ())?;
    let word = match token {
        Token::Ident(w) => w.as_ref().to_ascii_lowercase(),
        _ => String::new(),
    };
    let d = match word.as_str() {
        "none" => Decorations::none(),
        "glass" => Decorations::glass(),
        "control" => Decorations::control(),
        _ => {
            p.errors.push(unexpected(
                p,
                line,
                &format!("unknown decoration '{word}'."),
                &["none", "glass", "control"],
            ));
            return Err(());
        }
    };
    Ok(PropertyValue::decorations(d))
}

/// 折射倒角带的默认宽度（像素）。
///
/// 20px 的选择不是一个美术值，而是“能看见弯曲、但不超过圆角半径”的上限：
/// 倒角带超过圆角半径时，圆角区也会被拉入算出，视觉上就变成了“整块玻璃”
/// 而不是“倒角”。这个值的上限在着色器里又用 `min(radius, half_size)` 取了一次。
const DEFAULT_BEZEL_PX: f32 = 20.0;

/// 默认折射率（普通冠牌玻璃约 1.5）。
const DEFAULT_IOR: f32 = 1.5;

/// 按函数名解析一个滤镜的参数（`args` 已在函数体内）。
fn filter_by_name(name: &str, args: &mut Parser) -> Option<zephyra_core::filter::Filter> {
    use zephyra_core::core::{Color, Point};
    use zephyra_core::filter::Filter;

    let mut nums: Vec<f32> = Vec::new();
    let mut col: Option<Color> = None;
    loop {
        match args.next() {
            // `12` 与 `12px` 都收 —— 本仓 1 布局单位 = 1 DIP，px 即 DIP。
            Ok(Token::Number { value, .. }) => nums.push(*value),
            Ok(Token::Dimension { value, .. }) => nums.push(*value),
            Ok(Token::Percentage { unit_value, .. }) => nums.push(*unit_value),
            Ok(Token::IDHash(h) | Token::Hash(h)) => col = parse_hex_color(h),
            Ok(Token::Comma) => {}
            // 闭括号 / 出错 / 任何别的东西都停。
            _ => break,
        }
    }
    let dim = |i: usize| nums.get(i).copied();
    match name {
        // 一个数 = 各向同性；两个 = x / y 分别。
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
        // `refraction(厚度, 倒角宽?, 色散?, 折射率?)`
        //
        // 三个可选参数**都有默认值**，而不是只允许省略。原因是它们形成一个
        // **完整的算法**（见 `zephyra.hlsl` 的 `PSRefraction`）：厚度与倒角宽合起来决定面凸度，
        // 折射率决定光线偏转的角度。只给一个数就起不了算式。
        //
        // 默认值选的是普通皃封款直角几何形状：倒角宽 = 深度 20px、折射率 1.5。
        "refraction" => dim(0).map(|strength| Filter::Refraction {
            strength,
            bezel: dim(1).unwrap_or(DEFAULT_BEZEL_PX),
            dispersion: dim(2).unwrap_or(0.0),
            ior: dim(3).unwrap_or(DEFAULT_IOR),
        }),
        // CSS 顺序是 `offset-x offset-y blur-radius color`。
        // 至少要两个数（偏移），颜色缺省给一个能看见的。
        "drop-shadow" if nums.len() >= 2 => Some(Filter::DropShadow {
            color: col.unwrap_or(Color::rgba(0.0, 0.0, 0.0, 0.4)),
            offset: Point::new(nums[0], nums[1]),
            sigma: dim(2).unwrap_or(0.0),
        }),
        _ => None,
    }
}

/// 解析 `corner-shape:`（CSS Borders Level 4 / `corner-shape`）。
///
/// 支持：`round` | `squircle` | `bevel` | `scoop` | `square` | `notch` | `superellipse(K)`
/// 其中 `squircle` = `superellipse(2)`，`round` = `superellipse(1)`。
fn parse_corner_shape(
    input: &mut Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<PropertyValue, ()> {
    use zephyra_core::core::CornerShape;

    let token = input
        .next()
        .map_err(|_: cssparser::BasicParseError| ())?
        .clone();
    match token {
        Token::Ident(w) => {
            let s = w.as_ref();
            let eq = |t: &str| s.eq_ignore_ascii_case(t);
            let shape = if eq("round") {
                CornerShape::ROUND
            } else if eq("squircle") {
                CornerShape::SQUIRCLE
            } else if eq("bevel") {
                CornerShape::BEVEL
            } else if eq("scoop") {
                CornerShape::SCOOP
            } else if eq("square") {
                CornerShape::SQUARE
            } else if eq("notch") {
                CornerShape::NOTCH
            } else {
                p.errors.push(unexpected(
                    p,
                    line,
                    &format!("unknown corner-shape '{s}'."),
                    &[
                        "round",
                        "squircle",
                        "bevel",
                        "scoop",
                        "square",
                        "notch",
                        "superellipse(2)",
                    ],
                ));
                return Err(());
            };
            Ok(PropertyValue::corner_shape(shape))
        }
        Token::Function(name) if name.as_ref().eq_ignore_ascii_case("superellipse") => {
            let k = input
                .parse_nested_block(|args| {
                    // 读一个数值参数 K（CSS `superellipse(K)`）
                    let mut v: Option<f32> = None;
                    loop {
                        match args.next() {
                            Ok(Token::Number { value, .. }) => {
                                v = Some(*value as f64 as f32);
                                break;
                            }
                            Ok(Token::Comma) => continue,
                            Ok(_) | Err(_) => break,
                        }
                    }
                    while args.next().is_ok() {}
                    Ok::<_, cssparser::ParseError<()>>(v)
                })
                .map_err(|_| ())?;
            let Some(k) = k else {
                p.errors.push(unexpected(
                    p,
                    line,
                    "superellipse(...) expects a number, e.g. superellipse(2).",
                    &["superellipse(2)", "round", "squircle"],
                ));
                return Err(());
            };
            Ok(PropertyValue::corner_shape(CornerShape::superellipse(k)))
        }
        _ => {
            p.errors.push(unexpected(
                p,
                line,
                "expected a corner-shape value here.",
                &["round", "squircle", "superellipse(2)"],
            ));
            Err(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::Error;
    use cssparser::ParserInput;
    use zephyra_core::core::{Color, CornerShape, Point};
    use zephyra_core::filter::Filter;

    fn filter(name: &str, args: &str) -> Option<Filter> {
        let mut input = ParserInput::new(args);
        let mut parser = Parser::new(&mut input);
        filter_by_name(name, &mut parser)
    }

    fn shape(input: &str) -> Result<PropertyValue, ()> {
        let mut p = crate::parse::test_parser("t.zstyle", input);
        let mut input_source = ParserInput::new(input);
        let mut parser = Parser::new(&mut input_source);
        parse_corner_shape(&mut parser, &mut p, 1)
    }

    fn shape_with_errors(input: &str) -> (Result<PropertyValue, ()>, Vec<Error>) {
        let mut p = crate::parse::test_parser("t.zstyle", input);
        let mut input_source = ParserInput::new(input);
        let mut parser = Parser::new(&mut input_source);
        let out = parse_corner_shape(&mut parser, &mut p, 1);
        (out, std::mem::take(&mut p.errors))
    }

    fn chain_with_errors(input: &str) -> (Result<PropertyValue, ()>, Vec<Error>) {
        let mut p = crate::parse::test_parser("t.zstyle", input);
        let mut input_source = ParserInput::new(input);
        let mut parser = Parser::new(&mut input_source);
        let out = parse_filter_chain(&mut parser, &mut p, 1);
        (out, std::mem::take(&mut p.errors))
    }

    /// A8：链尾垃圾不能再被 `break` 吞掉，未注册语法必须当场报错。
    #[test]
    fn filter_chain_rejects_trailing_garbage() {
        for bad in [
            "blur(4px) motion-enter",
            "blur(4px) state-selector",
            "motion-enter",
        ] {
            let (out, errors) = chain_with_errors(bad);
            assert!(out.is_err(), "bad={bad}");
            assert_eq!(errors.len(), 1, "bad={bad} must report exactly one error");
        }
        let (out, errors) = chain_with_errors("blur(4px) drop-shadow(0 4px 6px #00000080)");
        assert!(out.is_ok());
        assert!(errors.is_empty(), "合法链不该报错");
    }

    #[test]
    fn filter_by_name_parses_blur_with_one_or_two_numbers() {
        assert_eq!(
            filter("blur", "4px"),
            Some(Filter::Blur {
                sigma_x: 4.0,
                sigma_y: 4.0
            })
        );
        assert_eq!(
            filter("blur", "3px, 6px"),
            Some(Filter::Blur {
                sigma_x: 3.0,
                sigma_y: 6.0
            })
        );
        // cssparser 的 `unit_value` 是 0..1（50% → 0.5），这里照单全收。
        assert_eq!(
            filter("blur", "50%"),
            Some(Filter::Blur {
                sigma_x: 0.5,
                sigma_y: 0.5
            })
        );
        assert_eq!(filter("blur", ""), None, "没有参数不能猜一个 σ");
    }

    #[test]
    fn filter_by_name_parses_refraction_defaults_and_explicit_arguments() {
        assert_eq!(
            filter("refraction", "16px"),
            Some(Filter::Refraction {
                strength: 16.0,
                bezel: 20.0,
                dispersion: 0.0,
                ior: 1.5,
            })
        );
        assert_eq!(
            filter("refraction", "24px, 20px, 0.3, 1.5"),
            Some(Filter::Refraction {
                strength: 24.0,
                bezel: 20.0,
                dispersion: 0.3,
                ior: 1.5,
            })
        );
        assert_eq!(
            filter("refraction", "10px, 4px"),
            Some(Filter::Refraction {
                strength: 10.0,
                bezel: 4.0,
                dispersion: 0.0,
                ior: 1.5,
            })
        );
        assert_eq!(filter("refraction", ""), None);
    }

    #[test]
    fn filter_by_name_parses_drop_shadow_offset_blur_and_color() {
        assert_eq!(
            filter("drop-shadow", "0px 4px"),
            Some(Filter::DropShadow {
                color: Color::rgba(0.0, 0.0, 0.0, 0.4),
                offset: Point::new(0.0, 4.0),
                sigma: 0.0,
            })
        );
        assert_eq!(
            filter("drop-shadow", "1px 2px 3px #00000080"),
            Some(Filter::DropShadow {
                color: Color::rgba(0.0, 0.0, 0.0, 128.0 / 255.0),
                offset: Point::new(1.0, 2.0),
                sigma: 3.0,
            })
        );
        assert_eq!(filter("drop-shadow", "4px"), None, "只有一个数不够成偏移");
        assert_eq!(filter("drop-shadow", ""), None);
    }

    #[test]
    fn filter_by_name_rejects_unknown_names() {
        assert_eq!(filter("bogus", "1px"), None);
        assert_eq!(filter("", "1px"), None);
        assert_eq!(filter("BLUR", "1px"), None, "函数名不在这里做大小写归一");
    }

    #[test]
    fn parse_corner_shape_maps_every_keyword() {
        for (word, want) in [
            ("round", CornerShape::ROUND),
            ("squircle", CornerShape::SQUIRCLE),
            ("bevel", CornerShape::BEVEL),
            ("scoop", CornerShape::SCOOP),
            ("square", CornerShape::SQUARE),
            ("notch", CornerShape::NOTCH),
        ] {
            let value = shape(word).unwrap_or_else(|_| panic!("{word} should parse"));
            assert_eq!(value.get::<CornerShape>(), Some(want), "word={word}");
        }
        let value = shape("SQUIRCLE").unwrap();
        assert_eq!(value.get::<CornerShape>(), Some(CornerShape::SQUIRCLE));
    }

    #[test]
    fn parse_corner_shape_parses_superellipse_and_reports_bad_input() {
        let value = shape("superellipse(2)").unwrap();
        assert_eq!(
            value.get::<CornerShape>(),
            Some(CornerShape::superellipse(2.0))
        );
        let value = shape("superellipse(-1)").unwrap();
        assert_eq!(
            value.get::<CornerShape>(),
            Some(CornerShape::superellipse(-1.0))
        );

        for bad in ["not-a-shape", "superellipse()", "12px", "#fff"] {
            let (out, errors) = shape_with_errors(bad);
            assert!(out.is_err(), "bad={bad}");
            assert_eq!(errors.len(), 1, "bad={bad} must report exactly one error");
        }
        let (out, errors) = shape_with_errors("superellipse(2)");
        assert!(out.is_ok());
        assert!(errors.is_empty(), "合法写法不该记错误");
    }
}
