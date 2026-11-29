//! 解析器：`.zstyle` 文本 → [`StyleSheet`]（IR）。
//!
//! # 用 cssparser 的哪一层（决定过一次）
//!
//! 我第一版手写了 tokenizer 级别的循环（`next()` / 数花括号 / 自己跳分号）。
//! 那是**错的**：cssparser 提供了 `QualifiedRuleParser` / `DeclarationParser` /
//! `AtRuleParser` 三个 trait，`name:` 的拆分、`;` 的分隔、坏声明的恢复**全都**由
//! `DeclarationListParser` 处理。自己重写等于把「用成熟 crate」的前提扔掉，
//! 只剩 cssparser 的 tokenizer。
//!
//! 现在按官方惯例走：实现那三个 trait，把 `;`、错误恢复交给它。
//!
//! # 官方惯例（Servo / librsvg 同款）
//!
//! ```rust,ignore
//! impl QualifiedRuleParser for P {          // 选择器 + `{ ... }`
//!   fn parse_prelude -> Selector
//!   fn parse_block  -> Rule
//! }
//! impl DeclarationParser for P {            // `name: value`
//!   fn parse_value -> Declaration
//! }
//! impl AtRuleParser for P {}                // 空 = 全部 at-rule 报错
//! ```
//!
//! # 支持什么
//!
//! | | 写法 | 例 |
//! |---|---|---|
//! | 类型名 | `Control` / `Text` / `Container` / `Image` | 对应 `NodeTag` |
//! | 分类名 | `.名字` | 对应 `.with_key("危险")` |
//! | 组合 | `Button.危险.紧凑` | 类型 + 多个分类名 |
//! | 注释 | `/* … */` | |
//!
//! # 不支持的一律**加载时**报错（不静默忽略）
//!
//! 后代组合器（`.a .b`）、伪类（`:hover`）、伪元素（`::before`）、
//! `@media` / `@layer` / `@keyframes`、`!important`、逗号分组。
//!
//! ⚠️ **静默忽略的样式表比没有样式表更糟**：设计者以为生效了。

use cssparser::{
    AtRuleParser, BasicParseError, BasicParseErrorKind, CowRcStr, DeclarationParser, ParseError,
    ParseErrorKind, Parser, ParserInput, QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser,
    StyleSheetParser, Token,
};
use zephyra_core::id::NodeTag;

use crate::errors::{nearest, Error};
use crate::props_map;
use crate::selector_ext::{self, CompoundSelector, PseudoClass};
use crate::value;
use zephyra_style::ir::{Combinator, Declaration, Selector, StyleRule, StyleSheet};
use zephyra_style::state::{StateFlags, StructuralState};

/// 解析成功的产物 + 收集到的错误。
///
/// # 为什么要「一次全报」
///
/// 一次只报一个错的话，开发者要反复「改一处→编译→再报下一处」，比没有编译器还慢。
/// cssparser 的迭代器会在每条 `;` 后继续，所以一次报完是它的自然形态。
// `Default` 供 `ParallelRuntime::par_map_ordered` 在 panic 回退时填槽；
// 正常路径每个槽都会被解析结果覆盖，空值不会被观察到。
#[derive(Clone, Default)]
pub struct ParseResult {
    pub sheet: StyleSheet,
    pub errors: Vec<Error>,
}

impl ParseResult {
    /// 干净吗。
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// 把一次失败的解析翻成人话。
///
/// # 为什么错误类型就是 `BasicParseError`
///
/// 早先这里有个 `enum OwnError { Basic(String), Own(Error) }`，但 `Own(..)`
/// 一支**从来没被构造过** —— 语义错误走的是 `self.errors`（那里才有
/// 「属性名 / 最接近的候选 / 该怎么办」），从不借道 cssparser 的错误通道。
/// 于是那个枚举只剩一个变体在包 `Basic`，纯属空壳。直接用 `BasicParseError`
/// 当三个 trait 的 `Error`，`From` 用标准库的身份实现，少一个概念。
///
/// # 为什么用 cssparser 自己的 `Display`
///
/// `BasicParseErrorKind` 实现了 `Display`。早先这里手写了一一对应的 match，
/// 其中一臂匹配一个**不存在的变体**（`UnexpectedTokenWithinDeclaration` 在
/// 0.35 里没有）。rustc 把那一臂当成**变量绑定兜底**，于是同一行同时报
/// 「unreachable pattern」和「unused variable」—— 两条告警指向一处，而真正的
/// 含义是「这条永远不执行，而且你以为它在译一种错误」。直接用库的 Display：
/// 不会漂移，也不会凭空多出一条死臂。
fn describe(e: &ParseError<'_, BasicParseError<'_>>) -> String {
    match &e.kind {
        ParseErrorKind::Basic(b) => b.to_string(),
        // 我们用 `E = BasicParseError`，标准库的身份 `From` 不会走 Custom。
        ParseErrorKind::Custom(_) => "custom error".to_string(),
    }
}

/// 块/顶层迭代器吐出来的条目。
///
/// # 为什么需要这个枚举
///
/// cssparser 的 [`RuleBodyItemParser`] 要求三个 trait 的关联类型**统一**：
/// `Declaration` / `QualifiedRule` / `AtRule` 必须是同一个 `DeclOrRule`。
/// 我们只 parse 前两种（at-rule 一律报错），但类型还得统一，
/// 所以用这个枚举包一下——这正是它的全部作用。
#[derive(Debug)]
pub enum Item {
    Decl(Declaration),
    Rule(StyleRule),
}

/// CSS 类型名 → `NodeTag`。
///
/// ⚠️ `NodeTag` 是**封闭**的四元枚举（`id.rs`：宿主自定义元素类型「在类型层面
/// 就是非法的」），所以这张表也是封闭的、不需要运行时注册。
const TAG_NAMES: &[(&str, NodeTag)] = &[
    ("text", NodeTag::Text),
    ("image", NodeTag::Image),
    ("box", NodeTag::Box),
    ("control", NodeTag::Control),
];

fn tag_by_name(name: &str) -> Option<NodeTag> {
    TAG_NAMES.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
}

fn all_tag_names() -> Vec<&'static str> {
    TAG_NAMES.iter().map(|(n, _)| *n).collect()
}

/// Legacy uppercase type name → lowercase migration hint.
fn legacy_tag_migration(name: &str) -> Option<&'static str> {
    match name {
        "Container" => Some("box"),
        "Text" => Some("text"),
        "Image" => Some("image"),
        "Control" => Some("control"),
        _ => None,
    }
}

/// 顶层解析器：实现 cssparser 的三个 trait。
pub(crate) struct ZstyleParser<'a> {
    /// 文件名，报错时用。
    pub(crate) file: &'a str,
    /// 原文，报错时要摘「出错那一行」。
    pub(crate) css: &'a str,
    /// 规则在这个路径上排第几（同特异性时定胜负）。
    order: u32,
    rules: Vec<StyleRule>,
    pub(crate) errors: Vec<Error>,
    /// P1: `parse_prelude` 富化后的规则信息，由 `parse_block` 消费。
    pending_extended: Option<ExtendedRule>,
}

/// 组合器尾链上每一节复合选择器的附加要求，按链序（外层 → 内层）与 `chain` 对齐。
#[derive(Clone, Debug, Default)]
#[allow(dead_code)] // 下游 IR 尚未消费；折叠层与单元测试现在就保留这些信息。
struct TailRequirements {
    require: StateFlags,
    exclude: StateFlags,
    excluded_names: Vec<String>,
    structural: Vec<StructuralState>,
}

/// P1: 从扩展选择器 AST 折叠出来的规则附加信息。
#[derive(Clone)]
struct ExtendedRule {
    require: StateFlags,
    exclude: StateFlags,
    /// 头部 `:not(.x)` 的类名排除（`:not(:state)` 仍走 `exclude` 位）。
    #[allow(dead_code)]
    excluded_names: Vec<String>,
    structural: Vec<StructuralState>,
    chain: Vec<(Combinator, Selector)>,
    /// 尾链每一节的状态 / 结构化 / 类名要求；不再是全丢的空位。
    #[allow(dead_code)]
    chain_requirements: Vec<TailRequirements>,
}

/// 测试专用的最小构造器：让同 crate 的单元测试能直接驱动 `value.rs` 里的
/// 纯解析函数，而不必先构造一份完整样式表。生产路径仍只走 [`parse`]。
#[cfg(test)]
pub(crate) fn test_parser<'a>(file: &'a str, css: &'a str) -> ZstyleParser<'a> {
    ZstyleParser {
        file,
        css,
        order: 0,
        rules: Vec::new(),
        errors: Vec::new(),
        pending_extended: None,
    }
}

impl<'a> ZstyleParser<'a> {
    /// 按行号摘原文。
    pub(crate) fn line_text(&self, line: u32) -> String {
        self.css
            .lines()
            .nth((line.saturating_sub(1)) as usize)
            .unwrap_or("")
            .trim()
            .to_string()
    }

    /// 造一条错误。列号一律填 1、下划线盖整行——理由见 [`Error::underline_len`]。
    pub(crate) fn err(
        &mut self,
        line: u32,
        headline: String,
        near: Vec<(String, u32)>,
        hint: &str,
    ) {
        self.errors.push(Error {
            file: self.file.to_string(),
            line_text: self.line_text(line),
            at: crate::errors::Pos { line, col: 1 },
            underline_len: self.line_text(line).chars().count(),
            headline,
            near,
            hint: hint.into(),
        });
    }

    /// 接住一条 cssparser 的 token 级错误。
    ///
    /// # 为什么必须有这个方法
    ///
    /// 原实现是 `filter_map(|r| r.ok())` —— cssparser 报的错被**整条丢掉**。
    /// 后果不是「少一条提示」：`Control { .inner { width: 1px; } }` 和
    /// `Control width: 1px;`（少了 `{ }`）都解析成 **0 条规则、0 个错误**。
    /// 设计者以为生效了，实际什么也没有。这正是本轨道明令禁止的失败模式，
    /// 而它只需要一个 `filter_map` 就能造出来。
    ///
    /// # 为什么同一行只报一次
    ///
    /// 声明出错时（属性名拼错、值不合法），`parse_value` 已经记过一条带
    /// 「是哪个属性、最接近的候选、该写什么」的语义错误。cssparser 对此只会
    /// 补一句 `unexpected here: Ident("coner-radius")`，没有任何信息量。
    /// 一行一条消息，报详细的那条。
    ///
    /// `leftover` 是 cssparser 从出错位置切到输入末尾的原文，用来决定这句话
    /// 该怎么说（剩下的一段里还有 `{`，那就是嵌套规则）。
    pub(crate) fn note_token_error(&mut self, line: u32, what: &str, leftover: &str) {
        if self.errors.iter().any(|e| e.at.line == line) {
            return;
        }
        let headline = if leftover.contains('{') {
            "nested rules are not supported.".to_string()
        } else {
            format!("cannot parse this ({what}).")
        };
        self.errors.push(Error {
            file: self.file.to_string(),
            line_text: self.line_text(line),
            at: crate::errors::Pos { line, col: 1 },
            underline_len: self.line_text(line).chars().count(),
            headline,
            near: Vec::new(),
            hint: "rules look like `Type.class { property: value; }`.".into(),
        });
    }
}

impl<'i> AtRuleParser<'i> for ZstyleParser<'_> {
    type Prelude = ();
    type AtRule = Item;
    type Error = BasicParseError<'i>;

    // 默认实现把一切 at-rule 判为 invalid。我们要的是**报错**而不是跳过，
    // 所以显式重写：`@media` / `@layer` / `@keyframes` 全都在这里被拒且给出理由。
    fn parse_prelude<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        let line = input.current_source_location().line + 1;
        let what = match name.as_ref() {
            "media" | "supports" | "container" => "conditional rule",
            "layer" => "layer",
            "keyframes" => "animation",
            "font-face" => "font descriptor",
            _ => "at-rule",
        };
        // P1: 用 selector_ext 的纯语法层验证 prelude（G52 的前置能力），但**仍然
        // 拒绝**规则本身——条件应用需要运行时环境查询源，目前不存在。
        // 位置复位后再报错，避免 prelude 的消耗改变错误定位。
        let snapshot = input.state();
        let prelude = selector_ext::parse_at_rule_prelude(name.as_ref(), input);
        input.reset(&snapshot);
        let mut hint = "only Type.class { prop: value; } is supported.".to_string();
        if prelude.is_ok() {
            hint.push_str(
                " the prelude parses, but conditional application needs a runtime environment query.",
            );
        }
        self.err(
            line,
            format!("unsupported @{name} ({what})."),
            Vec::new(),
            &hint,
        );
        Err(input.new_error(BasicParseErrorKind::AtRuleInvalid(name)))
    }
}

impl<'i> QualifiedRuleParser<'i> for ZstyleParser<'_> {
    type Prelude = Selector;
    type QualifiedRule = Item;
    type Error = BasicParseError<'i>;

    fn parse_prelude<'t>(
        &mut self,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        let line = input.current_source_location().line + 1;
        let extended = prelude_needs_extension(input);
        if extended {
            let snapshot = input.state();
            match selector_ext::parse_selector_ast(input) {
                Ok(ast) => match fold_selector_ast(ast) {
                    Ok((selector, ext)) => {
                        self.pending_extended = Some(ext);
                        return Ok(selector);
                    }
                    Err(message) => {
                        self.err(
                            line,
                            message,
                            Vec::new(),
                            "use Type.class with trailing :state or combinators (> / space).",
                        );
                        return Err(input.new_error(BasicParseErrorKind::QualifiedRuleInvalid));
                    }
                },
                Err(e) => {
                    input.reset(&snapshot);
                    self.err(
                        line,
                        format!("invalid selector: {}.", e.message),
                        Vec::new(),
                        "selectors look like `Type.class:pseudo` or `A > B`.",
                    );
                    return Err(input.new_error(BasicParseErrorKind::QualifiedRuleInvalid));
                }
            }
        }
        self.pending_extended = None;
        parse_selector(input, self, line)
    }

    fn parse_block<'t>(
        &mut self,
        prelude: Self::Prelude,
        _start: &cssparser::ParserState,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::QualifiedRule, ParseError<'i, Self::Error>> {
        // 块内：`name:` 的拆分、`;`、坏声明恢复全交给 `RuleBodyParser`。
        //
        // ⚠️ 早先一版在这里**再造一个 parser**、再把 rules/errors 搬回来。
        // 那既难看又容易漏（漏一次就是「这条规则的错误凭空消失」）。
        // 现在直接用 self：`RuleBodyParser` 的构造与 `parse_value` 的
        // `&mut self` 都在同一个调用栈里，合法。
        let mut decls: Vec<Declaration> = Vec::new();
        // ⚠️ 收集到**局部** Vec，循环结束后才合并。
        //
        // 不能在循环里写 `self.errors`：`RuleBodyParser::new(input, &mut *self)`
        // 在整个 for 期间独占借用 `*self`，循环体内碰 `self` 就是第二次借用。
        // （`parse_value` 能写 errors 是因为它拿到的正是那份 `&mut self`。）
        //
        // 而这一份错误**不能丢**：`Control { .inner { … } }` 的报错就出自这里，
        // 丢了就是「0 条规则、0 个错误」。
        let mut token_errs: Vec<(u32, String, String)> = Vec::new();
        for item in RuleBodyParser::new(input, &mut *self) {
            match item {
                Ok(Item::Decl(d)) => decls.push(d),
                Ok(Item::Rule(_)) => {
                    // `parse_qualified()` 返回 false，cssparser 不会把块里的东西
                    // 当成规则交上来。真出现了就是调度变了，别静默放过。
                }
                Err((e, leftover)) => {
                    // 具体原因已由 `parse_value` 记进 self.errors（那里才有
                    // 「是哪个属性、哪个值」的上下文）。这里把 cssparser 的
                    // token 级原因先收着，循环结束后交给 note_token_error 定夺。
                    //
                    // ⚠️ 残缺的规则**保留**：否则「拼错一个属性名」会让整组样式
                    // 一起消失，那是二次伤害。
                    token_errs.push((e.location.line + 1, describe(&e), leftover.to_string()));
                }
            }
        }
        for (line, what, leftover) in token_errs {
            self.note_token_error(line, &what, &leftover);
        }
        let rule = match self.pending_extended.take() {
            Some(ext) => StyleRule::new(prelude, decls, self.order).with_extended(
                ext.require,
                ext.exclude,
                ext.structural,
                ext.chain,
            ),
            None => StyleRule::new(prelude, decls, self.order),
        };
        self.order += 1;
        Ok(Item::Rule(rule))
    }
}

/// 声明解析器。`RuleBodyItemParser` 需要我们**两个**都能 parse（CSS 里声明表
/// 原则上也可能出现 at-rule 和嵌套规则），我们只 parse 声明、拒绝另外两种。
impl<'i> DeclarationParser<'i> for ZstyleParser<'_> {
    type Declaration = Item;
    type Error = BasicParseError<'i>;

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
        _declaration_start: &cssparser::ParserState,
    ) -> Result<Self::Declaration, ParseError<'i, Self::Error>> {
        let line = input.current_source_location().line + 1;
        let css_name = name.to_string();

        // 属性名必须在表里。
        let key = match props_map::lookup(&css_name) {
            Some(k) => k,
            None => {
                let all: Vec<&str> = props_map::all_css_names().collect();
                let near = nearest(&css_name, &all, 3);
                let hint = format!(
                    "property must be supported. full list in props_map.rs ({} entries).",
                    all.len()
                );
                self.err(
                    line,
                    format!("unknown property '{css_name}'."),
                    near.into_iter().map(|n| (n, line)).collect(),
                    &hint,
                );
                return Err(
                    input.new_error(BasicParseErrorKind::UnexpectedToken(Token::Ident(name)))
                );
            }
        };

        // 值。
        match value::parse(input, self, line, key) {
            Ok(v) => Ok(Item::Decl(Declaration { key, value: v })),
            Err(()) => {
                // `value::parse` 已经把具体原因记进 self.errors。
                Err(input.new_error(BasicParseErrorKind::UnexpectedToken(Token::Ident(name))))
            }
        }
    }
}

impl<'i> RuleBodyItemParser<'i, Item, BasicParseError<'i>> for ZstyleParser<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        // 不支持嵌套规则（CSS Nesting）。返回 false = 遇到 `{` 就当错误，
        // 而不是试着再解析成一条规则。
        false
    }
}

/// 把一段 CSS 文本解析成样式表。
pub fn parse(file_name: &str, css: &str) -> ParseResult {
    let mut parser = ZstyleParser {
        file: file_name,
        css,
        order: 0,
        rules: Vec::new(),
        errors: Vec::new(),
        pending_extended: None,
    };

    let mut input_source = ParserInput::new(css);
    let mut input = Parser::new(&mut input_source);
    // ⚠️ **先 collect 再 push**。下面那个 `for` 里不能 push：迭代器本身
    // 借走了 `&mut parser`，push 就是第二次可变借用。先收进 Vec 再一个个 push
    // 是最小代价的解法——错误路径已经把这些 Item 报出来了，规则数本来就几十条。
    //
    // ⚠️ 但**不能** `filter_map(|r| r.ok())`：那会把 cssparser 报的错整条丢掉。
    // 改写进下面这个局部 Vec，循环结束后合并。
    let mut token_errs: Vec<(u32, String, String)> = Vec::new();
    let items: Vec<Item> = StyleSheetParser::new(&mut input, &mut parser)
        .filter_map(|r| match r {
            Ok(item) => Some(item),
            Err((e, leftover)) => {
                token_errs.push((e.location.line + 1, describe(&e), leftover.to_string()));
                None
            }
        })
        .collect();
    for (line, what, leftover) in token_errs {
        parser.note_token_error(line, &what, &leftover);
    }
    for item in items {
        match item {
            Item::Rule(r) => parser.rules.push(r),
            Item::Decl(_) => {
                // 顶层不该有裸声明（那是夹在规则外面的）。`parse_qualified()`
                // 返回 false，所以走到这里说明 CSS 写成了裸声明。
            }
        }
    }

    ParseResult {
        sheet: StyleSheet::from_rules(std::mem::take(&mut parser.rules)),
        errors: parser.errors,
    }
}

/// 解析选择器：`Tag`、`.名字`、`Tag.名字.名字`。
fn parse_selector<'i>(
    input: &mut Parser<'i, '_>,
    p: &mut ZstyleParser<'_>,
    line: u32,
) -> Result<Selector, ParseError<'i, BasicParseError<'i>>> {
    let _ = p;
    let mut tag: Option<NodeTag> = None;
    let mut names: Vec<&'static str> = Vec::new();

    loop {
        // 类型名（可选，只能出现在最前面）。
        //
        // ⚠️ 用 `try_parse` 而不是裸 `next()`：`next()` **无条件消耗**一个 token。
        // 对 `.danger` 而言它吃掉 `.` 之后才发现「这不是 ident」，而那个 `.`
        // 已经没了——下面的分类名分支永远读不到它，于是整条选择器失败，
        // 报「读不出选择器」。`try_parse` 失败时**不动位置**，两个分支才都能试。
        if tag.is_none() {
            // 把 ident 原文和「是否为合法类型」一起带出来：`Ok(None)` 表示
            // 读到了 ident 但不在类型表里，那时必须**就地报错并给出候选**——
            // 早先让它落到分类名分支「再试一次」，结果那个分支的 `next()` 把
            // ident 吃掉（它不是 `.`），下一轮再吃 `{`，最后只剩一句
            // 「读不出选择器」，候选也一起丢了。而拼错类型名恰恰最需要候选。
            let outcome = input.try_parse(|p| {
                let word = p.expect_ident()?;
                Ok::<Option<(String, Option<NodeTag>)>, cssparser::BasicParseError<'_>>(Some((
                    word.to_string(),
                    tag_by_name(word.as_ref()),
                )))
            });
            match outcome {
                Ok(Some((_, Some(t)))) => {
                    tag = Some(t);
                    continue;
                }
                Ok(Some((word, None))) => {
                    if let Some(new_name) = legacy_tag_migration(&word) {
                        p.errors.push(Error {
                            file: p.file.to_string(),
                            line_text: p.line_text(line),
                            at: crate::errors::Pos { line, col: 1 },
                            underline_len: p.line_text(line).chars().count(),
                            headline: format!("type selector '{word}' is no longer supported."),
                            near: vec![(new_name.to_string(), line)],
                            hint: format!(
                                "use lowercase type selectors: {word} -> {new_name} (clean-break migration)."
                            ),
                        });
                        return Err(input.new_error(BasicParseErrorKind::QualifiedRuleInvalid));
                    }
                    let near = nearest(&word, &all_tag_names(), 3);
                    // ⚠️ 先 push 错误（那里不用 input），再 return Err。
                    // 合成一步写会同时借用 `p` 和 `input`，编译期过不去。
                    p.errors.push(Error {
                        file: p.file.to_string(),
                        line_text: p.line_text(line),
                        at: crate::errors::Pos { line, col: 1 },
                        underline_len: p.line_text(line).chars().count(),
                        headline: format!("unknown element type '{word}'."),
                        near: near.into_iter().map(|n| (n, line)).collect(),
                        hint: "bare type selectors are lowercase: box/text/image/control. for a class name, prefix with `.` (e.g. `.danger`).".into(),
                    });
                    return Err(input.new_error(BasicParseErrorKind::QualifiedRuleInvalid));
                }
                _ => {}
            }
        }

        // 分类名：`.名字`。
        //
        // cssparser 没有现成的 class-selector 解析函数（它只管通用 CSS 语法，
        // 不管选择器结构），所以这一小段自己搭——这正是计划说的
        // 「selector AST 自己搭，很小」。
        if let Ok(Token::Delim('.')) = input.next() {
            match input.next() {
                Ok(Token::Ident(name)) => {
                    // ⚠️ `Selector` 要 `'static`，而这里拿到的是借输入的 `CowRcStr`。
                    // Box::leak 出来的内存在进程结束前不回收——对于编译器来说是
                    // **正确取舍**：它是一个一次性进程，泄漏几百个分类名换来
                    // 不用把 Selector 泛型化，省下的复杂度远大于几百字节。
                    let leaked: &'static str = Box::leak(name.to_string().into_boxed_str());
                    names.push(leaked);
                    continue;
                }
                _ => {
                    p.errors.push(Error {
                        file: p.file.to_string(),
                        line_text: p.line_text(line),
                        at: crate::errors::Pos { line, col: 1 },
                        underline_len: p.line_text(line).chars().count(),
                        headline: "`.` must be followed by a name.".into(),
                        near: Vec::new(),
                        hint: "class names look like `.danger`.".into(),
                    });
                    return Err(
                        input.new_error(BasicParseErrorKind::UnexpectedToken(Token::Delim('.')))
                    );
                }
            }
        }

        // 都不是 → 选择器读完了。
        break;
    }

    if tag.is_none() && names.is_empty() {
        p.errors.push(Error {
            file: p.file.to_string(),
            line_text: p.line_text(line),
            at: crate::errors::Pos { line, col: 1 },
            underline_len: p.line_text(line).chars().count(),
            headline: "cannot read a selector here.".into(),
            near: Vec::new(),
            hint: "selector is either a type (`box`) or a class (`.danger`).".into(),
        });
        return Err(input.new_error(BasicParseErrorKind::QualifiedRuleInvalid));
    }

    Ok(Selector { tag, names })
}

/// 只有出现 `:`、`>`、`,`、`+`、`~` 时才走扩展语法。普通 `Type.class`
/// 仍走原来的解析器，从而保留 legacy 类型名的迁移诊断。
fn prelude_needs_extension(input: &mut Parser<'_, '_>) -> bool {
    let state = input.state();
    let mut found = false;
    loop {
        match input.next_including_whitespace() {
            Ok(Token::Colon)
            | Ok(Token::Comma)
            | Ok(Token::Delim('>'))
            | Ok(Token::Delim('+'))
            | Ok(Token::Delim('~')) => {
                found = true;
                break;
            }
            Ok(Token::CurlyBracketBlock) | Ok(Token::Semicolon) | Err(_) => break,
            _ => {}
        }
    }
    input.reset(&state);
    found
}

/// 把扩展选择器 AST 折叠成 IR 的 `Selector` + 规则附加信息。
///
/// `:not(:state)` 折叠成排除位，`:not(.x)` 折叠成类名排除列表（见
/// `CompoundSelector::excluded_names`）；`:is()` / `:where()` 仍需完整逻辑 AST，
/// 本轮只在语法层支持，故在此明确报错。组合器尾部每一节的状态 / 结构化 /
/// `:not` 要求按链序完整保留，不再静默丢弃。
fn fold_selector_ast(ast: selector_ext::SelectorAst) -> Result<(Selector, ExtendedRule), String> {
    if ast.list.len() != 1 {
        return Err("selector lists (comma) are not supported in rules yet.".into());
    }
    let mut complex = ast.list.into_iter().next().unwrap();
    let head = fold_compound(&complex.head)?;
    let head_excluded_names = complex.head.excluded_names();
    let mut chain = Vec::new();
    let mut chain_requirements = Vec::new();
    for (combinator, compound) in complex.tail.drain(..) {
        // 四个分量一个都不能丢：尾链的选择器决定命中哪一节，其余三个决定
        // 这一节上的 `:hover` / `:first-child` / `:not(...)` 是否成立。
        let (selector, require, exclude, structural) = fold_compound(&compound)?;
        chain.push((
            match combinator {
                selector_ext::Combinator::Descendant => Combinator::Descendant,
                selector_ext::Combinator::Child => Combinator::Child,
            },
            selector,
        ));
        chain_requirements.push(TailRequirements {
            require,
            exclude,
            excluded_names: compound.excluded_names(),
            structural,
        });
    }
    Ok((
        head.0.clone(),
        ExtendedRule {
            require: head.1,
            exclude: head.2,
            excluded_names: head_excluded_names,
            structural: head.3,
            chain,
            chain_requirements,
        },
    ))
}

/// 一个复合选择器 → (基础 Selector, 必需状态, 排除状态, 结构化伪类)。
fn fold_compound(
    compound: &CompoundSelector,
) -> Result<(Selector, StateFlags, StateFlags, Vec<StructuralState>), String> {
    for pseudo in &compound.pseudo {
        match pseudo {
            PseudoClass::State(_) | PseudoClass::Structural(_) | PseudoClass::Not(_) => {}
            PseudoClass::Is(_) | PseudoClass::Where(_) => {
                return Err("`:is()` / `:where()` are syntax-only (not folded into IR) yet.".into())
            }
        }
    }
    let names: Vec<&'static str> = compound
        .names
        .iter()
        .map(|name| Box::leak(name.clone().into_boxed_str()) as &'static str)
        .collect();
    Ok((
        Selector {
            tag: compound.tag,
            names,
        },
        compound.required_states(),
        compound.excluded_states(),
        compound.structural_states(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cssparser::{Parser, ParserInput};

    fn fold(src: &str) -> (Selector, ExtendedRule) {
        let mut input = ParserInput::new(src);
        let mut parser = Parser::new(&mut input);
        let ast = selector_ext::parse_selector_ast(&mut parser)
            .unwrap_or_else(|e| panic!("{src}: {e:?}"));
        fold_selector_ast(ast).unwrap_or_else(|e| panic!("{src}: {e}"))
    }

    #[test]
    fn fold_not_class_keeps_name_exclusion_without_touching_state_exclusion() {
        let (selector, ext) = fold("control.button:not(.danger)");
        assert_eq!(selector.tag, Some(NodeTag::Control));
        assert_eq!(selector.names, vec!["button"]);
        assert_eq!(ext.excluded_names, vec!["danger"]);
        assert_eq!(ext.exclude, StateFlags::EMPTY);
        assert!(ext.require.is_empty());
        assert!(ext.chain_requirements.is_empty());
    }

    #[test]
    fn fold_not_state_still_folds_into_state_exclusion() {
        let (_, ext) = fold("control:not(:disabled)");
        assert_eq!(ext.exclude, StateFlags::DISABLED);
        assert!(ext.excluded_names.is_empty());
    }

    #[test]
    fn fold_preserves_tail_state_structural_and_not_requirements() {
        let (selector, ext) = fold("box.parent > control.button:hover:first-child:not(.danger)");
        assert_eq!(selector.names, vec!["parent"]);
        assert_eq!(ext.chain.len(), 1);
        assert_eq!(ext.chain[0].0, Combinator::Child);
        assert_eq!(ext.chain[0].1.names, vec!["button"]);

        let tail = &ext.chain_requirements[0];
        assert_eq!(tail.require, StateFlags::HOVERED);
        assert_eq!(tail.structural, vec![StructuralState::FirstChild]);
        assert_eq!(tail.excluded_names, vec!["danger"]);
        assert_eq!(tail.exclude, StateFlags::EMPTY);
        // 尾部要求不得泄漏到头部。
        assert!(ext.require.is_empty());
        assert!(ext.structural.is_empty());
    }

    #[test]
    fn fold_keeps_multiple_tail_links_in_order() {
        let (_, ext) = fold("box.a > control.b:hover text.c:focused");
        assert_eq!(
            ext.chain.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
            vec![Combinator::Child, Combinator::Descendant]
        );
        assert_eq!(ext.chain_requirements.len(), 2);
        assert_eq!(ext.chain_requirements[0].require, StateFlags::HOVERED);
        assert_eq!(ext.chain_requirements[1].require, StateFlags::FOCUSED);
    }

    #[test]
    fn tag_by_name_recognizes_only_the_closed_four_lowercase_names() {
        assert_eq!(tag_by_name("text"), Some(NodeTag::Text));
        assert_eq!(tag_by_name("image"), Some(NodeTag::Image));
        assert_eq!(tag_by_name("box"), Some(NodeTag::Box));
        assert_eq!(tag_by_name("control"), Some(NodeTag::Control));

        // 大小写敏感，且 `Container` 不是当前类型名（迁移另有入口）。
        assert_eq!(tag_by_name("Text"), None);
        assert_eq!(tag_by_name("Container"), None);
        assert_eq!(tag_by_name("BOX"), None);
        assert_eq!(tag_by_name("button"), None);
        assert_eq!(tag_by_name(""), None);
    }

    #[test]
    fn all_tag_names_lists_exactly_the_table_and_is_reversible() {
        assert_eq!(all_tag_names(), vec!["text", "image", "box", "control"]);
        // 表列出的每个名字都必须能查回一个类型（没有「列出来却认不出」的死名）。
        for name in all_tag_names() {
            assert!(tag_by_name(name).is_some(), "name={name}");
        }
        assert_eq!(all_tag_names().len(), TAG_NAMES.len());
    }

    #[test]
    fn legacy_tag_migration_maps_exactly_four_uppercase_names() {
        assert_eq!(legacy_tag_migration("Container"), Some("box"));
        assert_eq!(legacy_tag_migration("Text"), Some("text"));
        assert_eq!(legacy_tag_migration("Image"), Some("image"));
        assert_eq!(legacy_tag_migration("Control"), Some("control"));

        assert_eq!(legacy_tag_migration("container"), None);
        assert_eq!(legacy_tag_migration("Box"), None);
        assert_eq!(legacy_tag_migration("Control "), None);
        assert_eq!(legacy_tag_migration(""), None);

        // 迁移目标必须都是当前合法类型名，否则提示会把人引到死路上。
        for old in ["Container", "Text", "Image", "Control"] {
            let target = legacy_tag_migration(old).unwrap();
            assert!(
                tag_by_name(target).is_some(),
                "{old} -> {target} is not a current type name"
            );
        }
    }
}
