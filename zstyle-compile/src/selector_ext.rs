//! Extended selector grammar: pseudo-states, combinators, `:not(...)`, at-rules,
//! and the zstyle-native `motion:` vocabulary.
//!
//! # Scope
//!
//! `parse.rs` owns the *flat* `Type.class` grammar. This module is the
//! structured prelude parser the integrator calls from
//! `QualifiedRuleParser::parse_prelude` when the flat grammar is insufficient:
//!
//! - `control.button:focused { … }` / `:hover` / `:disabled` / `:selected` /
//!   `:checked` / `:active` — trailing pseudo-state qualifiers (G46–G48).
//! - `box.card > text.title { … }` (child) and `box.card text { … }`
//!   (descendant) — a chain of compound selectors (G50).
//! - `control:not(:disabled)` / `:is(.a,.b)` / `:where(...)` (G51).
//! - `@media (min-width: 600px) { … }` at-rule prelude (G52).
//! - `motion: enter-3`, `motion-duration: 240ms`, `motion-easing: ease-out`,
//!   `motion-delay`, `motion-iterations` (G53/G54) — mapped onto the
//!   class-quantized animation model in `zephyra_style::anim`, **not** copied
//!   CSS `@keyframes` / `transition` syntax.
//!
//! Everything here is a pure syntax layer: it produces an AST plus structured
//! errors; the integrator wires the AST into `zephyra-style::ir` and the errors
//! into `zstyle-compile::check`. No shared file is edited here.

use cssparser::{BasicParseError, CowRcStr, ParseError, ParseErrorKind, Parser, Token};
use zephyra_core::id::NodeTag;
use zephyra_style::anim::STEPS;
use zephyra_style::state::{
    state_from_name, structural_from_name, EasingName, MotionIterations, MotionPreset, MotionSpec,
    Nth, StateFlags, StructuralState, TreeContext,
};

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why a selector / at-rule / motion declaration failed to parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectorErrorKind {
    /// Bare type selector is not one of the closed four.
    UnknownTag(String),
    /// `:` followed by a name this version does not know.
    UnknownPseudoClass(String),
    /// `::before`, `::after`, … — synthetic nodes are explicitly deferred (G49).
    PseudoElementNotSupported(String),
    /// A function-form pseudo (`not`, `is`, `nth-child`, …) we do not support.
    UnknownPseudoFunction(String),
    /// `.` not followed by a class name.
    BadClassName(String),
    /// Two compound selectors with no combinator between them.
    MissingCombinator,
    /// Nothing to parse (empty selector or empty `:not()`).
    EmptySelector,
    /// Sibling (`+`) / general sibling (`~`) combinators are not in scope.
    UnsupportedCombinator(char),
    /// `:nth-child(...)` argument is not an `An+B` expression.
    BadNthExpression(String),
    /// Unknown `@media` feature or unsupported at-rule content.
    UnknownMediaFeature(String),
    UnsupportedAtRuleContent(String),
    /// Unknown motion preset / step / duration / easing / iteration keyword.
    UnknownMotionPreset(String),
    BadMotionStep(String),
    BadTimeValue(String),
    UnknownEasing(String),
    BadIterationCount(String),
    /// Generic token-level failure (unexpected token, EOF, …).
    TokenError(String),
}

/// A structured parse error the integrator can turn into a `check::Error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorError {
    pub kind: SelectorErrorKind,
    pub message: String,
}

impl SelectorError {
    pub fn new(kind: SelectorErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl<'i> From<BasicParseError<'i>> for SelectorError {
    fn from(e: BasicParseError<'i>) -> Self {
        // `BasicParseError` itself does not implement Display in cssparser 0.35,
        // but its `kind` does (same approach parse.rs uses).
        Self::new(
            SelectorErrorKind::TokenError(e.kind.to_string()),
            e.kind.to_string(),
        )
    }
}

impl<'i> From<ParseError<'i, SelectorError>> for SelectorError {
    fn from(e: ParseError<'i, SelectorError>) -> Self {
        match e.kind {
            ParseErrorKind::Custom(c) => c,
            ParseErrorKind::Basic(b) => {
                Self::new(SelectorErrorKind::TokenError(b.to_string()), b.to_string())
            }
        }
    }
}

/// Helper used by nested-block closures: turn our error into cssparser's
/// `ParseError<'i, SelectorError>` so `parse_nested_block` can be used.
fn custom<'i>(p: &Parser<'i, '_>, e: SelectorError) -> ParseError<'i, SelectorError> {
    p.new_custom_error(e)
}

// ---------------------------------------------------------------------------
// Selector AST
// ---------------------------------------------------------------------------

/// One pseudo-class on a compound selector.
#[derive(Debug, Clone, PartialEq)]
pub enum PseudoClass {
    /// A state bit (`:focused`, `:disabled`, `:hover`, …).
    State(StateFlags),
    /// A tree-position pseudo (`:first-child`, `:nth-child(2n)`, …).
    Structural(StructuralState),
    /// `:not(...)` — none of the listed alternatives may match.
    Not(SelectorAst),
    /// `:is(...)` — any listed alternative may match.
    Is(SelectorAst),
    /// `:where(...)` — like `:is`, zero specificity weight.
    Where(SelectorAst),
}

/// `Type.class.class:pseudo:pseudo` with no combinator.
#[derive(Debug, Clone, PartialEq)]
pub struct CompoundSelector {
    /// Element type, if a type selector was written.
    pub tag: Option<NodeTag>,
    /// Class names (without the leading `.`).
    pub names: Vec<String>,
    /// Pseudo-class qualifiers.
    pub pseudo: Vec<PseudoClass>,
}

impl CompoundSelector {
    /// Collect the state bits asserted by this compound.
    pub fn required_states(&self) -> StateFlags {
        self.pseudo
            .iter()
            .fold(StateFlags::EMPTY, |acc, p| match p {
                PseudoClass::State(f) => acc.union(*f),
                _ => acc,
            })
    }

    /// Collect structural pseudo-classes asserted by this compound.
    pub fn structural_states(&self) -> Vec<StructuralState> {
        self.pseudo
            .iter()
            .filter_map(|p| match p {
                PseudoClass::Structural(s) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    /// Extract `:not(...)` state bits that reduce to a bitmask.
    ///
    /// Only a bare `:not(:state)` alternative is folded; a type- or
    /// class-qualified alternative is left to [`compound_matches`], which reads
    /// the full AST. Both projections here are deliberately conservative: an
    /// alternative mixing names and states (`:not(.danger:hover)`) is *not*
    /// split into two independent exclusions, since that would over-exclude.
    pub fn excluded_states(&self) -> StateFlags {
        let mut out = StateFlags::EMPTY;
        for alt in self.simple_not_alts() {
            if alt.names.is_empty() && alt.tag.is_none() {
                out = out.union(alt.required_states());
            }
        }
        out
    }

    /// Extract class names excluded by bare `:not(.name)` alternatives.
    ///
    /// The class-name counterpart of [`Self::excluded_states`]. Together the
    /// two methods are the flat-exclusion projection of the same `:not(...)`
    /// AST for IRs that can only carry a bitmask plus a name list. An
    /// alternative with a type, a tail or nested pseudos keeps its full AST
    /// form and is evaluated by [`compound_matches`] instead.
    pub fn excluded_names(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for alt in self.simple_not_alts() {
            if alt.tag.is_none() && alt.pseudo.is_empty() {
                for name in &alt.names {
                    if !out.contains(name) {
                        out.push(name.clone());
                    }
                }
            }
        }
        out
    }

    /// `:not(...)` alternatives that are a single compound with no combinator
    /// tail and no nested `:is()` / `:where()` / `:not()` function.
    fn simple_not_alts(&self) -> impl Iterator<Item = &CompoundSelector> {
        self.pseudo
            .iter()
            .filter_map(|p| match p {
                PseudoClass::Not(ast) => Some(ast.list.iter()),
                _ => None,
            })
            .flatten()
            .filter(|alt| {
                alt.tail.is_empty()
                    && !alt.head.pseudo.iter().any(|p| {
                        matches!(
                            p,
                            PseudoClass::Not(_) | PseudoClass::Is(_) | PseudoClass::Where(_)
                        )
                    })
            })
            .map(|alt| &alt.head)
    }
}

/// How two compounds are joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    /// Whitespace: `box.card text`.
    Descendant,
    /// `>`: `box.card > text`.
    Child,
}

/// A chain `A > B C`: a head plus zero or more `(combinator, compound)` pairs.
#[derive(Debug, Clone, PartialEq)]
pub struct ComplexSelector {
    pub head: CompoundSelector,
    pub tail: Vec<(Combinator, CompoundSelector)>,
}

/// A comma-separated selector list (top level or inside `:is()`/`:not()`).
#[derive(Debug, Clone, PartialEq)]
pub struct SelectorAst {
    pub list: Vec<ComplexSelector>,
}

// ---------------------------------------------------------------------------
// Matching over the extended AST
// ---------------------------------------------------------------------------

/// One node as seen by the extended matcher.
///
/// The runtime's `AncestorRef` only carries a tag plus class names; the extended
/// matcher also needs the active state bits and tree context so a tail compound
/// such as `control.button:hover` can be evaluated on the ancestor it selects.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // 尚未接入 apply 热路径；先由折叠层与单元测试消费。
pub struct MatchNode<'a> {
    pub tag: NodeTag,
    pub names: &'a [&'a str],
    pub active: StateFlags,
    pub ctx: TreeContext,
}

/// Match a whole `head tail1 tail2 …` selector against `node`.
///
/// `ancestors` is ordered nearest-first (same convention as the runtime's
/// combinator matcher); each tail compound is evaluated against the ancestor
/// its combinator selects, with that ancestor's own state bits.
#[allow(dead_code)]
pub fn complex_matches(
    complex: &ComplexSelector,
    node: MatchNode<'_>,
    ancestors: &[MatchNode<'_>],
) -> bool {
    if !compound_matches(&complex.head, node, ancestors) {
        return false;
    }
    let mut at = ancestors.len();
    for (combinator, compound) in complex.tail.iter().rev() {
        match combinator {
            Combinator::Child => {
                if at == 0 {
                    return false;
                }
                at -= 1;
                if !compound_matches(compound, ancestors[at], &ancestors[..at]) {
                    return false;
                }
            }
            Combinator::Descendant => {
                let found = (0..at)
                    .rev()
                    .find(|&j| compound_matches(compound, ancestors[j], &ancestors[..j]));
                match found {
                    Some(j) => at = j,
                    None => return false,
                }
            }
        }
    }
    true
}

/// Match one compound: positive tag/class, required states and structural
/// pseudos, plus a *real* `:not(...)` exclusion on class names / states.
///
/// `:is()` / `:where()` are still rejected when folding a rule into the IR,
/// but they are honoured here so the AST matcher agrees with the grammar.
#[allow(dead_code)]
pub fn compound_matches(
    compound: &CompoundSelector,
    node: MatchNode<'_>,
    ancestors: &[MatchNode<'_>],
) -> bool {
    let MatchNode {
        tag,
        names,
        active,
        ctx,
    } = node;
    if let Some(want) = compound.tag {
        if want != tag {
            return false;
        }
    }
    if !compound
        .names
        .iter()
        .all(|want| names.iter().any(|got| got == want))
    {
        return false;
    }
    if !active.contains(compound.required_states()) {
        return false;
    }
    if !compound
        .structural_states()
        .iter()
        .all(|s| ctx.matches_structural(s))
    {
        return false;
    }
    for p in &compound.pseudo {
        match p {
            PseudoClass::State(_) | PseudoClass::Structural(_) => {}
            PseudoClass::Not(ast) => {
                for alt in &ast.list {
                    if complex_matches(alt, node, ancestors) {
                        return false;
                    }
                }
            }
            PseudoClass::Is(ast) | PseudoClass::Where(ast) => {
                if !ast
                    .list
                    .iter()
                    .any(|alt| complex_matches(alt, node, ancestors))
                {
                    return false;
                }
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Selector parsing
// ---------------------------------------------------------------------------

/// The closed type-selector table (mirrors `parse.rs::TAG_NAMES`; the
/// integrator should point both at one shared table).
const TAG_NAMES: &[(&str, NodeTag)] = &[
    ("text", NodeTag::Text),
    ("image", NodeTag::Image),
    ("box", NodeTag::Box),
    ("control", NodeTag::Control),
];

fn tag_from_name(name: &str) -> Option<NodeTag> {
    TAG_NAMES.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
}

/// Peek the next non-comment token (including whitespace) without consuming.
fn peek_token<'i, 't>(input: &mut Parser<'i, 't>) -> Option<Token<'i>> {
    let state = input.state();
    let tok = input.next_including_whitespace().ok().cloned();
    input.reset(&state);
    tok
}

/// Consume leading whitespace; report whether any was seen.
fn consume_whitespace(input: &mut Parser<'_, '_>) -> bool {
    let mut saw = false;
    loop {
        let state = input.state();
        match input.next_including_whitespace() {
            Ok(Token::WhiteSpace(_)) => saw = true,
            _ => {
                input.reset(&state);
                return saw;
            }
        }
    }
}

/// Parse a full comma-separated selector list up to the opening `{`.
pub fn parse_selector_ast<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<SelectorAst, SelectorError> {
    let mut list = Vec::new();
    loop {
        list.push(parse_complex(input)?);
        consume_whitespace(input);
        match peek_token(input) {
            Some(Token::Comma) => {
                let _ = input.next();
                continue;
            }
            // The sibling combinators are recognized so we can give a precise
            // error instead of a generic "unexpected token".
            Some(Token::Delim('+')) => {
                return Err(SelectorError::new(
                    SelectorErrorKind::UnsupportedCombinator('+'),
                    "sibling combinator '+' is not supported.",
                ))
            }
            Some(Token::Delim('~')) => {
                return Err(SelectorError::new(
                    SelectorErrorKind::UnsupportedCombinator('~'),
                    "general sibling combinator '~' is not supported.",
                ))
            }
            _ => break,
        }
    }
    Ok(SelectorAst { list })
}

fn parse_complex<'i, 't>(input: &mut Parser<'i, 't>) -> Result<ComplexSelector, SelectorError> {
    let head = parse_compound(input)?;
    let mut tail = Vec::new();
    loop {
        let had_ws = consume_whitespace(input);
        match peek_token(input) {
            Some(Token::Delim('>')) => {
                let _ = input.next();
                let rhs = parse_compound(input)?;
                tail.push((Combinator::Child, rhs));
            }
            Some(Token::Ident(_)) | Some(Token::Delim('.')) | Some(Token::Colon) => {
                if !had_ws {
                    return Err(SelectorError::new(
                        SelectorErrorKind::MissingCombinator,
                        "two compound selectors need a combinator (' ' or '>') between them.",
                    ));
                }
                let rhs = parse_compound(input)?;
                tail.push((Combinator::Descendant, rhs));
            }
            _ => break,
        }
    }
    Ok(ComplexSelector { head, tail })
}

fn parse_compound<'i, 't>(input: &mut Parser<'i, 't>) -> Result<CompoundSelector, SelectorError> {
    // Whitespace before a compound is legal after a child combinator (`> text`)
    // and after a comma in a selector list.
    consume_whitespace(input);
    let mut tag = None;
    let mut names = Vec::new();
    let mut pseudo = Vec::new();

    loop {
        match peek_token(input) {
            Some(Token::Ident(word)) if tag.is_none() && names.is_empty() && pseudo.is_empty() => {
                let word = word.to_string();
                let _ = input.next();
                let t = tag_from_name(&word).ok_or_else(|| {
                    SelectorError::new(
                        SelectorErrorKind::UnknownTag(word.clone()),
                        format!("unknown element type '{word}'."),
                    )
                })?;
                tag = Some(t);
            }
            Some(Token::Delim('.')) => {
                let _ = input.next();
                let name = match input.next()? {
                    Token::Ident(n) => n.to_string(),
                    other => {
                        return Err(SelectorError::new(
                            SelectorErrorKind::BadClassName(format!("{other:?}")),
                            "`.` must be followed by a class name.",
                        ))
                    }
                };
                names.push(name);
            }
            Some(Token::Colon) => {
                let _ = input.next();
                pseudo.push(parse_pseudo(input)?);
            }
            _ => break,
        }
    }

    if tag.is_none() && names.is_empty() && pseudo.is_empty() {
        return Err(SelectorError::new(
            SelectorErrorKind::EmptySelector,
            "a compound selector needs a type, a class, or a pseudo-class.",
        ));
    }
    Ok(CompoundSelector { tag, names, pseudo })
}

fn parse_pseudo<'i, 't>(input: &mut Parser<'i, 't>) -> Result<PseudoClass, SelectorError> {
    // `::before` is a pseudo-element: the second ':' is still unconsumed.
    if matches!(peek_token(input), Some(Token::Colon)) {
        let _ = input.next();
        let name = match input.next()? {
            Token::Ident(n) => n.to_string(),
            other => {
                return Err(SelectorError::new(
                    SelectorErrorKind::PseudoElementNotSupported(format!("{other:?}")),
                    "`::` must be followed by a pseudo-element name.",
                ))
            }
        };
        return Err(SelectorError::new(
            SelectorErrorKind::PseudoElementNotSupported(name.clone()),
            format!("pseudo-element '::{name}' is not supported (synthetic nodes are deferred)."),
        ));
    }

    match input.next()? {
        Token::Ident(name) => {
            let name = name.to_string();
            if let Some(flags) = state_from_name(&name) {
                return Ok(PseudoClass::State(flags));
            }
            if let Some(s) = structural_from_name(&name) {
                return Ok(PseudoClass::Structural(s));
            }
            Err(SelectorError::new(
                SelectorErrorKind::UnknownPseudoClass(name.clone()),
                format!("unknown pseudo-class ':{name}'."),
            ))
        }
        Token::Function(name) => {
            let name = name.to_string();
            match name.as_str() {
                "not" | "is" | "where" => {
                    let inner = input
                        .parse_nested_block(|p| parse_selector_ast(p).map_err(|e| custom(p, e)))?;
                    Ok(match name.as_str() {
                        "not" => PseudoClass::Not(inner),
                        "is" => PseudoClass::Is(inner),
                        _ => PseudoClass::Where(inner),
                    })
                }
                "nth-child" | "nth-last-child" => {
                    let nth =
                        input.parse_nested_block(|p| parse_nth(p).map_err(|e| custom(p, e)))?;
                    Ok(PseudoClass::Structural(if name == "nth-child" {
                        StructuralState::NthChild(nth)
                    } else {
                        StructuralState::NthLastChild(nth)
                    }))
                }
                _ => Err(SelectorError::new(
                    SelectorErrorKind::UnknownPseudoFunction(name.clone()),
                    format!("unsupported pseudo-function ':{name}()'."),
                )),
            }
        }
        other => Err(SelectorError::new(
            SelectorErrorKind::BadClassName(format!("{other:?}")),
            "`:` must be followed by a pseudo-class name or function.",
        )),
    }
}

/// Parse the `An+B` micro syntax used by `:nth-child(...)`.
fn parse_nth<'i, 't>(input: &mut Parser<'i, 't>) -> Result<Nth, SelectorError> {
    let mut text = String::new();
    loop {
        match peek_token(input) {
            None => break,
            Some(t) => {
                let _ = input.next();
                match t {
                    Token::Ident(ref w) => text.push_str(w),
                    Token::Number {
                        value, has_sign, ..
                    } => {
                        if has_sign && value >= 0.0 {
                            text.push('+');
                        }
                        if value.fract() == 0.0 {
                            text.push_str(&(value as i64).to_string());
                        } else {
                            text.push_str(&value.to_string());
                        }
                    }
                    // `2n` is a single <dimension-token> whose unit is `n`.
                    Token::Dimension {
                        value, ref unit, ..
                    } => {
                        if value.fract() == 0.0 {
                            text.push_str(&(value as i64).to_string());
                        } else {
                            text.push_str(&value.to_string());
                        }
                        text.push_str(unit);
                    }
                    Token::Delim(c @ ('+' | '-')) => text.push(c),
                    Token::WhiteSpace(_) => {}
                    other => {
                        return Err(SelectorError::new(
                            SelectorErrorKind::BadNthExpression(format!("{other:?}")),
                            "`:nth-child()` expects `odd`, `even`, a number, or an `An+B` form.",
                        ))
                    }
                }
            }
        }
    }
    parse_nth_str(&text)
}

/// Pure string form of the `An+B` parser (kept separate for direct testing).
pub fn parse_nth_str(text: &str) -> Result<Nth, SelectorError> {
    let t = text.trim();
    match t {
        "odd" => return Ok(Nth::Odd),
        "even" => return Ok(Nth::Even),
        "" => {
            return Err(SelectorError::new(
                SelectorErrorKind::BadNthExpression(t.to_string()),
                "empty `:nth-child()` argument.",
            ))
        }
        _ => {}
    }
    if let Some(pos) = t.find('n') {
        let a_part = &t[..pos];
        let b_part = t[pos + 1..].trim();
        let a = match a_part {
            "" | "+" => 1,
            "-" => -1,
            other => other.parse::<i32>().map_err(|_| {
                SelectorError::new(
                    SelectorErrorKind::BadNthExpression(t.to_string()),
                    "invalid coefficient in `An+B`.",
                )
            })?,
        };
        let b = if b_part.is_empty() {
            0
        } else {
            b_part.parse::<i32>().map_err(|_| {
                SelectorError::new(
                    SelectorErrorKind::BadNthExpression(t.to_string()),
                    "invalid constant in `An+B`.",
                )
            })?
        };
        Ok(Nth::AnPlusB(a, b))
    } else {
        let n = t.parse::<u32>().map_err(|_| {
            SelectorError::new(
                SelectorErrorKind::BadNthExpression(t.to_string()),
                "invalid literal position in `:nth-child()`.",
            )
        })?;
        Ok(Nth::Index(n))
    }
}

// ---------------------------------------------------------------------------
// At-rule prelude (`@media`)
// ---------------------------------------------------------------------------

/// A `@media` feature keyword.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaFeature {
    MinWidth,
    MaxWidth,
    Width,
    MinHeight,
    MaxHeight,
    Height,
    Orientation,
}

impl MediaFeature {
    /// Accept kebab-case CSS feature names.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "min-width" => Self::MinWidth,
            "max-width" => Self::MaxWidth,
            "width" => Self::Width,
            "min-height" => Self::MinHeight,
            "max-height" => Self::MaxHeight,
            "height" => Self::Height,
            "orientation" => Self::Orientation,
            _ => return None,
        })
    }
}

/// A feature value: a DIP length or a keyword such as `portrait`.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaValue {
    /// `<number>px` (unit consumed and discarded, like other zstyle lengths).
    Length(f32),
    /// e.g. `portrait` / `landscape`.
    Keyword(String),
}

/// One `(feature: value)` condition.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaCondition {
    pub feature: MediaFeature,
    pub value: MediaValue,
}

/// A parsed `@media` prelude.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaQuery {
    /// `screen` / `print` / `all`, if written.
    pub media_type: Option<String>,
    /// The `and`-joined conditions.
    pub conditions: Vec<MediaCondition>,
}

/// A structured at-rule prelude.
#[derive(Debug, Clone, PartialEq)]
pub enum AtRulePrelude {
    /// `@media …`.
    Media(MediaQuery),
    /// Any other at-rule: the integrator keeps rejecting these (G52 runtime
    /// work is out of scope here), but we consume the prelude so diagnostics
    /// stay precise.
    Other(String),
}

/// Parse an at-rule prelude. `name` is the at-rule keyword without `@`.
pub fn parse_at_rule_prelude<'i, 't>(
    name: &str,
    input: &mut Parser<'i, 't>,
) -> Result<AtRulePrelude, SelectorError> {
    if !name.eq_ignore_ascii_case("media") {
        // Consume the prelude so cssparser's `parse_entirely` is satisfied.
        while input.next_including_whitespace().is_ok() {}
        return Ok(AtRulePrelude::Other(name.to_string()));
    }

    let mut media_type = None;
    let mut conditions = Vec::new();
    loop {
        consume_whitespace(input);
        match peek_token(input) {
            None => break,
            Some(Token::ParenthesisBlock) => {
                let _ = input.next();
                let cond = input
                    .parse_nested_block(|p| parse_media_condition(p).map_err(|e| custom(p, e)))?;
                conditions.push(cond);
            }
            Some(Token::Ident(ref w)) if w.eq_ignore_ascii_case("and") => {
                let _ = input.next();
            }
            Some(Token::Ident(ref w)) if media_type.is_none() && conditions.is_empty() => {
                media_type = Some(w.to_string());
                let _ = input.next();
            }
            Some(other) => {
                return Err(SelectorError::new(
                    SelectorErrorKind::UnsupportedAtRuleContent(format!("{other:?}")),
                    "only `@media (feature: value) [and (…)]` preludes are parsed here.",
                ))
            }
        }
    }
    Ok(AtRulePrelude::Media(MediaQuery {
        media_type,
        conditions,
    }))
}

fn parse_media_condition<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<MediaCondition, SelectorError> {
    let name = input.expect_ident()?.to_string();
    let feature = MediaFeature::from_name(&name).ok_or_else(|| {
        SelectorError::new(
            SelectorErrorKind::UnknownMediaFeature(name.clone()),
            format!("unknown @media feature '{name}'."),
        )
    })?;
    input.expect_colon()?;
    let value = match input.next()? {
        Token::Dimension { value, unit, .. } if unit.eq_ignore_ascii_case("px") => {
            MediaValue::Length(*value)
        }
        Token::Number { value, .. } => MediaValue::Length(*value),
        Token::Ident(word) => MediaValue::Keyword(word.to_string()),
        other => {
            return Err(SelectorError::new(
                SelectorErrorKind::UnsupportedAtRuleContent(format!("{other:?}")),
                "a @media value must be a length or a keyword.",
            ))
        }
    };
    Ok(MediaCondition { feature, value })
}

// ---------------------------------------------------------------------------
// Native motion declarations (G53 / G54)
// ---------------------------------------------------------------------------

/// Parse `motion: enter` / `enter-3` / `exit` / `exit-2` from a string.
pub fn parse_motion_preset_str(s: &str) -> Result<MotionSpec, SelectorError> {
    let (word, step) = match s.rsplit_once('-') {
        Some((w, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => (w, Some(n)),
        _ => (s, None),
    };
    let preset = MotionPreset::from_name(word).ok_or_else(|| {
        SelectorError::new(
            SelectorErrorKind::UnknownMotionPreset(s.to_string()),
            format!("unknown motion preset '{s}' (expected `enter` or `exit`)."),
        )
    })?;
    let step = match step {
        None => None,
        Some(n) => {
            let n = n.parse::<u32>().map_err(|_| {
                SelectorError::new(
                    SelectorErrorKind::BadMotionStep(s.to_string()),
                    format!("motion step in '{s}' is not a number."),
                )
            })?;
            if n == 0 || n > STEPS {
                return Err(SelectorError::new(
                    SelectorErrorKind::BadMotionStep(s.to_string()),
                    format!("motion step must be 1..={STEPS}."),
                ));
            }
            Some(n)
        }
    };
    Ok(MotionSpec {
        preset: Some(preset),
        step,
        ..MotionSpec::default()
    })
}

/// Parse a CSS-style time (`240ms`, `1.5s`) into milliseconds.
pub fn parse_duration_str(s: &str) -> Result<f32, SelectorError> {
    let s = s.trim();
    let (number, scale) = if let Some(n) = s.strip_suffix("ms") {
        (n, 1.0)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1000.0)
    } else {
        return Err(SelectorError::new(
            SelectorErrorKind::BadTimeValue(s.to_string()),
            "duration needs an explicit `ms` or `s` unit.",
        ));
    };
    let value = number.parse::<f32>().map_err(|_| {
        SelectorError::new(
            SelectorErrorKind::BadTimeValue(s.to_string()),
            format!("'{s}' is not a number."),
        )
    })?;
    if !value.is_finite() || value < 0.0 {
        return Err(SelectorError::new(
            SelectorErrorKind::BadTimeValue(s.to_string()),
            "duration must be a finite, non-negative number.",
        ));
    }
    Ok(value * scale)
}

/// Parse `motion-easing:` keywords.
pub fn parse_easing_str(s: &str) -> Result<EasingName, SelectorError> {
    EasingName::from_name(s.trim()).ok_or_else(|| {
        SelectorError::new(
            SelectorErrorKind::UnknownEasing(s.to_string()),
            format!(
                "unknown easing '{s}'; accepted: {}.",
                EasingName::ALL.join(", ")
            ),
        )
    })
}

/// Parse `motion-iterations:` keywords.
pub fn parse_iterations_str(s: &str) -> Result<MotionIterations, SelectorError> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("infinite") {
        return Ok(MotionIterations::Infinite);
    }
    let n = s.parse::<u32>().map_err(|_| {
        SelectorError::new(
            SelectorErrorKind::BadIterationCount(s.to_string()),
            "iterations must be `infinite` or a positive integer.",
        )
    })?;
    if n == 0 {
        return Err(SelectorError::new(
            SelectorErrorKind::BadIterationCount(s.to_string()),
            "iteration count must be at least 1.",
        ));
    }
    Ok(MotionIterations::Count(n))
}

/// Fold a single `motion*` declaration into a spec.
///
/// The integrator calls this from the value parser, passing the declaration
/// name and the single value token it read from `cssparser::Parser`.
pub fn apply_motion_declaration(
    spec: &mut MotionSpec,
    name: &str,
    value: &str,
) -> Result<(), SelectorError> {
    match name {
        "motion" => {
            let parsed = parse_motion_preset_str(value)?;
            spec.preset = parsed.preset;
            spec.step = parsed.step;
        }
        "motion-duration" => spec.duration_ms = Some(parse_duration_str(value)?),
        "motion-delay" => spec.delay_ms = Some(parse_duration_str(value)?),
        "motion-easing" => spec.easing = Some(parse_easing_str(value)?),
        "motion-iterations" => spec.iterations = parse_iterations_str(value)?,
        other => {
            return Err(SelectorError::new(
                SelectorErrorKind::UnknownMotionPreset(other.to_string()),
                format!("'{other}' is not a motion declaration."),
            ))
        }
    }
    Ok(())
}

/// cssparser entry point for `motion:` (consumes one ident).
///
/// Renderer-pending (syntax-only 🔴): `motion` values are carried in
/// `PropertyValue::custom` and checked by `state_selector_tests.rs`; the
/// animation/transition renderer will consume this entry point once
/// implemented.
#[allow(dead_code)]
pub fn parse_motion_preset<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<MotionSpec, SelectorError> {
    let word: CowRcStr<'i> = input.expect_ident_cloned()?;
    parse_motion_preset_str(word.as_ref())
}

#[cfg(test)]
mod matching_tests {
    use super::*;
    use cssparser::{Parser, ParserInput};

    fn ast(src: &str) -> SelectorAst {
        let mut input = ParserInput::new(src);
        let mut parser = Parser::new(&mut input);
        parse_selector_ast(&mut parser).unwrap_or_else(|e| panic!("{src}: {e:?}"))
    }

    fn node<'a>(tag: NodeTag, names: &'a [&'a str], active: StateFlags) -> MatchNode<'a> {
        MatchNode {
            tag,
            names,
            active,
            ctx: TreeContext::NONE,
        }
    }

    #[test]
    fn not_class_excludes_the_named_class_and_matches_everything_else() {
        let selector = ast("control.button:not(.danger)");
        let compound = &selector.list[0].head;

        assert_eq!(compound.excluded_names(), vec!["danger"]);
        assert_eq!(compound.excluded_states(), StateFlags::EMPTY);

        assert!(complex_matches(
            &selector.list[0],
            node(NodeTag::Control, &["button"], StateFlags::EMPTY),
            &[]
        ));
        assert!(!complex_matches(
            &selector.list[0],
            node(NodeTag::Control, &["button", "danger"], StateFlags::EMPTY),
            &[]
        ));
        // `.danger` alone is not enough: the positive `.button` must still hold.
        assert!(!complex_matches(
            &selector.list[0],
            node(NodeTag::Control, &["danger"], StateFlags::EMPTY),
            &[]
        ));
    }

    #[test]
    fn not_state_keeps_its_state_exclusion_and_no_name_exclusion() {
        let selector = ast("control:not(:disabled)");
        let compound = &selector.list[0].head;

        assert_eq!(compound.excluded_states(), StateFlags::DISABLED);
        assert!(compound.excluded_names().is_empty());

        assert!(complex_matches(
            &selector.list[0],
            node(NodeTag::Control, &[], StateFlags::EMPTY),
            &[]
        ));
        assert!(!complex_matches(
            &selector.list[0],
            node(NodeTag::Control, &[], StateFlags::DISABLED),
            &[]
        ));
    }

    #[test]
    fn child_tail_state_is_checked_on_the_tail_ancestor() {
        let selector = ast("box.parent > control.button:hover");
        let parent = node(NodeTag::Box, &["parent"], StateFlags::EMPTY);

        let hovered = node(NodeTag::Control, &["button"], StateFlags::HOVERED);
        assert!(complex_matches(&selector.list[0], parent, &[hovered]));

        let idle = node(NodeTag::Control, &["button"], StateFlags::EMPTY);
        assert!(!complex_matches(&selector.list[0], parent, &[idle]));

        let wrong_class = node(NodeTag::Control, &["other"], StateFlags::HOVERED);
        assert!(!complex_matches(&selector.list[0], parent, &[wrong_class]));
    }

    #[test]
    fn compound_exclusion_and_tail_requirements_combine() {
        let selector = ast("box.parent:not(.muted) > control.button:hover:not(.danger)");
        let hovered = node(NodeTag::Control, &["button"], StateFlags::HOVERED);

        let clean = node(NodeTag::Box, &["parent"], StateFlags::EMPTY);
        assert!(complex_matches(&selector.list[0], clean, &[hovered]));

        let muted = node(NodeTag::Box, &["parent", "muted"], StateFlags::EMPTY);
        assert!(!complex_matches(&selector.list[0], muted, &[hovered]));

        let dangerous = node(NodeTag::Control, &["button", "danger"], StateFlags::HOVERED);
        assert!(!complex_matches(&selector.list[0], clean, &[dangerous]));
    }

    #[test]
    fn descendant_tail_state_matches_the_right_ancestor_in_order() {
        let selector = ast("box.parent control.child:first-child");
        // The current node is the head of the selector (`box.parent`), not a leaf.
        let head = node(NodeTag::Box, &["parent"], StateFlags::EMPTY);
        let other = node(NodeTag::Box, &["uncle"], StateFlags::EMPTY);

        // ancestors are nearest-first; the descendant tail searches them in
        // reverse and must find the `:first-child` one.
        let first_child = MatchNode {
            tag: NodeTag::Control,
            names: &["child"],
            active: StateFlags::EMPTY,
            ctx: TreeContext { index: 0, count: 2 },
        };
        assert!(complex_matches(
            &selector.list[0],
            head,
            &[first_child, other]
        ));

        let second_child = MatchNode {
            tag: NodeTag::Control,
            names: &["child"],
            active: StateFlags::EMPTY,
            ctx: TreeContext { index: 1, count: 2 },
        };
        assert!(!complex_matches(
            &selector.list[0],
            head,
            &[second_child, other]
        ));
    }
}
