//! 样式表的中间表示（IR）。
//!
//! # 这一层只做「声明」的三件事
//!
//! 1. **一条声明**写给谁（[`Selector`]）
//! 2. 声明**什么属性**是什么值（[`Declaration`]）
//! 3. 多条声明同时命中时**谁赢**（由 [`Selector::specificity`] + 出现顺序决定）
//!
//! # 为什么单独拆一层
//!
//! 因为**两种模式要共用同一份**：dev 模式由 CSS 文本解析出这份 IR，
//! release 模式从二进制反序列化出同一份。两者产出同一个 [`StyleSheet`] 类型，
//! 之后 `apply` 只有一份实现。
//!
//! ⚠️ **这是本设计唯一的命门**：二进制里装的必须就是这份 IR，
//! 不能是「另一种更省的表示」（比如烘焙成 style block）。一旦走上独立路径，
//! `apply` 就得写两遍，而两套规则会漂移——
//! 症状是「dev 里对、release 里错」，而这种错极难定位。
//!
//! # 键的身份
//!
//! [`Declaration`] 存的是 `&'static PropertyKey`——`PropertyStore` 的 `id_of`
//! 把 `static` 地址当唯一 id，所以**不需要哈希、不需要 Eq**，一个指针就是身份。

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use zephyra_core::id::NodeTag;
use zephyra_core::property::codec::{StringTable, ValueReader};
use zephyra_core::property::{PropertyKey, PropertyValue};

use crate::state::{StateFlags, StructuralState};

/// How two compound selectors are joined (G50).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
}

/// 一条声明：改哪个属性、改成什么。
#[derive(Debug, Clone)]
pub struct Declaration {
    /// 改哪个属性。键必须来自 `zephyra_core::props`——**它的地址就是身份**。
    pub key: &'static PropertyKey,
    /// 改成的值。
    pub value: PropertyValue,
}

/// 选择器：这条声明写给**哪一类**节点。
///
/// # 只有两种，没有别的
///
/// | 变体 | CSS 等价 | 匹配什么 |
/// |---|---|---|
/// | `Selector::Tag` | `Button { }` | 按元素类型 |
/// | `Selector::Named` | `.危险 { }` | 按源码给的分类名 |
///
/// 形状必须是 `Tag + Named + …` 这样的列表，语义上等价于 Chrome 的
/// `Tag.Named` 组合：**同一个元素带多个分类名时，全都匹配上才命中**。
///
/// # 为什么没有后代组合器 / 伪元素 / `@media`
///
/// 一律在加载时报错，不静默忽略——静默忽略的样式表比没有样式表更糟
/// （设计者以为生效了）。见 `parse` 模块。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    /// 元素类型。`None` 表示「不限类型」。
    pub tag: Option<NodeTag>,
    /// 分类名，**可以为多个**。
    pub names: Vec<&'static str>,
}

impl Selector {
    /// 只按类型选。
    pub fn tag(tag: NodeTag) -> Self {
        Self {
            tag: Some(tag),
            names: Vec::new(),
        }
    }

    /// 只按分类名选（不限类型）。
    pub fn named(name: &'static str) -> Self {
        Self {
            tag: None,
            names: vec![name],
        }
    }

    /// 是否匹配这个节点。
    ///
    /// ⚠️ 纯函数、无分配——`apply` 每帧对整棵树跑一遍，这里不能有隐藏成本。
    pub fn matches(&self, tag: NodeTag, names: &[&str]) -> bool {
        if let Some(want) = self.tag {
            if want != tag {
                return false;
            }
        }
        // 空 names = 不限分类名。
        if self.names.is_empty() {
            return true;
        }
        // ⚠️ 全部命中才算匹配（语义同 `Tag.A.B`）。少一个都不算——
        // 「只命中一半」会让规则在错误的元素上生效，而那种错看起来像样式表写错了。
        self.names
            .iter()
            .all(|want| names.iter().any(|got| got == want))
    }

    /// 特异性（Chrome 语义）：**只看分类名数量**，类型不算权重。
    ///
    /// # 为什么这么定
    ///
    /// 我们的选择器最多是 `Tag.A.B` 两种成分，而 Chrome 的权重里
    /// 「分类名」远重于「类型」。实际上我们只按**分类名数量**排就够了：
    ///
    /// - `Button` vs `Button.危险` → 后者赢（1 > 0）
    /// - `Button.危险` vs `Button.危险.紧凑` → 后者赢（2 > 1）
    /// - `.危险` vs `Button.危险` → **同级**，按出现顺序（后写的赢）
    ///
    /// ⚠️ 特异**同级**是常见情况，不是异常。判定顺序见 [`StyleSheet`]。
    pub fn specificity(&self) -> u32 {
        self.names.len() as u32
    }
}

/// 组合器链上**每一节**的附加要求，与 [`StyleRule::chain`] 按下标一一对应
/// （`chain[i]` 的选择器由 `chain_requirements[i]` 附加限制）。
///
/// A1 在 `zstyle-compile` 的折叠层已经把 `box.parent > control.button:hover`
/// 这类选择器的头部/尾部要求都保存下来；这里提供运行时 IR 的落点，使
/// `apply` 不再把尾部伪类静默丢弃。字段语义与头部的四件套完全一致。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TailRequirements {
    /// 这一节上必须**全部**激活的伪状态位。
    pub require: StateFlags,
    /// 这一节上必须**全部**未激活的伪状态位。
    pub exclude: StateFlags,
    /// 这一节上由 `:not(.name)` 排除的分类名；出现任意一个即不命中。
    pub excluded_names: Vec<&'static str>,
    /// 这一节上必须**全部**成立的结构化伪类（用这一节自己的兄弟上下文求值）。
    pub structural: Vec<StructuralState>,
}

/// 一条规则：选择器 + 它声明的属性。
///
/// ⚠️ 带一个 `order` 字段：**它在样式表里排第几**。
/// 特异性同级时靠这个定胜负（后写的赢），所以它必须活到排序那一刻；
/// 排完就没用了，但留着不占多少地方，且省掉一次「排完再剥离」的遍历。
#[derive(Debug, Clone)]
pub struct StyleRule {
    /// 写给谁（最内层/最深的那个复合选择器）。
    pub selector: Selector,
    /// 声明什么。
    pub declarations: Vec<Declaration>,
    /// 在样式表里的原始次序（0 起）。
    order: u32,
    /// P1: 必须全部激活的伪状态位（`:hover`、`:focused` …）。
    pub require: StateFlags,
    /// P1: 必须全部**不**激活的伪状态位（`:not(:disabled)`）。
    pub exclude: StateFlags,
    /// P1: 结构化伪类（`:first-child`、`:nth-child(2n)` …）。
    pub structural: Vec<StructuralState>,
    /// P1: 从外层到内层的组合器链；`apply` 从当前节点向祖先回溯匹配。
    pub chain: Vec<(Combinator, Selector)>,
    /// 头部 `:not(.name)` 排除的分类名（`:not(:state)` 仍走 `exclude` 位）。
    pub excluded_names: Vec<&'static str>,
    /// 链上每一节的附加要求，长度与顺序都对齐 `chain`。
    pub chain_requirements: Vec<TailRequirements>,
}

impl StyleRule {
    /// 造一条规则，`order` 由调用方给（就是它在样式表里排第几）。
    ///
    /// ⚠️ 由调用方给而不是从 0 自动编：解析器是**分批**造规则的
    /// （先造这一批再造下一批），那时自动编号会和样式表里的真实次序不一致。
    pub fn new(selector: Selector, declarations: Vec<Declaration>, order: u32) -> Self {
        Self {
            selector,
            declarations,
            order,
            require: StateFlags::EMPTY,
            exclude: StateFlags::EMPTY,
            structural: Vec::new(),
            chain: Vec::new(),
            excluded_names: Vec::new(),
            chain_requirements: Vec::new(),
        }
    }

    /// P1: 给规则附加伪状态与组合器链（解析器调用；普通规则不受影响）。
    ///
    /// ⚠️ 原有四参数签名**保持不变**：ZST1 v1 / 既有调用方继续走这条路，得到的
    /// 新字段为空，匹配语义与改动前逐字节一致。需要 `:not(.class)` / 尾部伪类时
    /// 用 [`Self::with_extended_selector`]（或下面两个增量 setter）。
    pub fn with_extended(
        self,
        require: StateFlags,
        exclude: StateFlags,
        structural: Vec<StructuralState>,
        chain: Vec<(Combinator, Selector)>,
    ) -> Self {
        self.with_extended_selector(require, exclude, Vec::new(), structural, chain, Vec::new())
    }

    /// 折叠层的完整输出：头部四件套 + `:not(.class)` 排除 + 每一条链节的附
    /// 加要求。新参数都是增量信息；传空时与 [`Self::with_extended`] 等价。
    pub fn with_extended_selector(
        mut self,
        require: StateFlags,
        exclude: StateFlags,
        excluded_names: Vec<&'static str>,
        structural: Vec<StructuralState>,
        chain: Vec<(Combinator, Selector)>,
        chain_requirements: Vec<TailRequirements>,
    ) -> Self {
        self.require = require;
        self.exclude = exclude;
        self.excluded_names = excluded_names;
        self.structural = structural;
        self.chain = chain;
        self.chain_requirements = chain_requirements;
        self
    }

    /// 只追加头部 `:not(.name)` 排除（组合器链等其它字段不动）。
    pub fn with_excluded_names(mut self, excluded_names: Vec<&'static str>) -> Self {
        self.excluded_names = excluded_names;
        self
    }

    /// 只追加组合器链每一节的要求（链本身必须已经由 `with_extended` 设置）。
    pub fn with_chain_requirements(mut self, chain_requirements: Vec<TailRequirements>) -> Self {
        self.chain_requirements = chain_requirements;
        self
    }

    /// 含伪状态/结构化伪类的特异性。类型选择器仍不算权重。
    ///
    /// CSS 里 `:not(.x)` / `:hover` 都按分类名权重计；这里对新增的排除名与
    /// 链节要求同样计一份，空列表时结果与原实现完全相同。
    pub fn specificity(&self) -> u32 {
        self.selector.specificity()
            + self.require.count()
            + self.exclude.count()
            + self.excluded_names.len() as u32
            + self.structural.len() as u32
            + self.chain.iter().map(|(_, s)| s.specificity()).sum::<u32>()
            + self
                .chain_requirements
                .iter()
                .map(|r| {
                    r.require.count()
                        + r.exclude.count()
                        + r.excluded_names.len() as u32
                        + r.structural.len() as u32
                })
                .sum::<u32>()
    }

    /// 为空（没有实际设置任何属性）的规则**不参与**优先级竞争。
    ///
    /// ⚠️ 这条与 Chrome 一致，且必须实现：`Button.危险 { }` 什么都不写，
    /// 如果它还占一个位置，就会**挡住后面所有规则**，而开发者完全看不出为什么
    /// ——症状是「我写了覆盖，但它不生效」。
    /// 原始次序（ZST1 序列化/对拍用；与 `from_rules` 的排序键一致）。
    pub fn order(&self) -> u32 {
        self.order
    }

    pub fn is_empty(&self) -> bool {
        self.declarations.is_empty()
    }
}

/// 一条规则的倒排候选索引（P1 / §4.1、R2 / §9.6）。
///
/// # 设计依据（中文方案原文，§4.1）
///
/// > 每条规则按 `(tag, 全部必需分类名)` 建倒排 postings；查询 `(tag, names)` 时，
/// > 因 `Selector::matches` 要求**全部命中**，任一必需名都能作为候选来源，故取所有
/// > 必需名 postings 的**并集**，再加 tag-only / 通配桶 → **无漏报**。
/// > 候选按下标升序去重后跑精确过滤（`StateSelector::matches` + `chain_matches`），
/// > 声明 upsert 顺序与现在一致 → 层叠结果逐字节等价。
///
/// 索引里存的是 [`StyleSheet::rules`] 的**下标**（不是第二份规则数据）：
/// 规则本身仍只有一份 IR，`apply` 也只有一份实现。下标天然按 `(specificity, order)`
/// 升序，候选并集排序后直接遍历即可复现原来的层叠胜负。
///
/// # 无漏报的证明与边界
///
/// `Selector::matches` 的语义是「tag 相等（若有）+ **全部** names 都命中」。
/// 因此一条规则要命中节点，它的每一个必需名都必然出现在节点的 `style_names()` 里
/// （或者它根本没有必需名，落在 tag-only / 通配桶）。把所有必需名的 postings 并起来
/// 就包含了所有可能命中的规则；再用精确匹配剔除假阳性，结果集与原全表扫描**相同**。
///
/// ⚠️ **OR caveat**：若将来选择器引入「任一分类名命中即可」（OR），上面的前提
/// 就不再成立——这类规则可能不带任何出现在节点上的正向名字，必须为正名字补
/// OR 桶，否则会静默漏报。当前 zstyle 语法只有 `Tag.A.B` 全匹配，故安全。
///
/// `:not(.x)` 不需要「排除桶」：它只会**减少**命中，不会制造新的命中。头部带
/// 正向名字的规则仍在原桶里；纯排除规则（`button:not(.x)`）落在 `by_tag` /
/// `any` 桶，依然会被候选查询取到，再由精确匹配剔除带 `.x` 的节点。
///
/// 组合器链里的选择器**不进索引**：链只在基础选择器命中后由 `chain_matches`
/// 精确过滤，不参与候选生成，因此不会造成漏报。
#[derive(Debug, Clone)]
pub struct RuleIndex {
    /// 有明确 tag 且带必需分类名：`(tag, name)` → 规则下标。
    by_tag_name: HashMap<(NodeTag, &'static str), Vec<u32>>,
    /// 通配 tag 且带必需分类名：`name` → 规则下标。
    by_name: HashMap<&'static str, Vec<u32>>,
    /// 有明确 tag、无分类名（tag-only）：`tag` → 规则下标。
    by_tag: HashMap<NodeTag, Vec<u32>>,
    /// 既无 tag 又无分类名（全通配）：规则下标。
    any: Vec<u32>,
}

impl RuleIndex {
    /// 从已排序的规则序列建索引（加载期一次，不进热路径）。
    pub(crate) fn from_rules(rules: &[StyleRule]) -> Self {
        let mut index = Self {
            by_tag_name: HashMap::new(),
            by_name: HashMap::new(),
            by_tag: HashMap::new(),
            any: Vec::new(),
        };
        for (i, rule) in rules.iter().enumerate() {
            let i = i as u32;
            match rule.selector.tag {
                Some(tag) if rule.selector.names.is_empty() => {
                    index.by_tag.entry(tag).or_default().push(i);
                }
                Some(tag) => {
                    for &name in &rule.selector.names {
                        index.by_tag_name.entry((tag, name)).or_default().push(i);
                    }
                }
                None if rule.selector.names.is_empty() => index.any.push(i),
                None => {
                    for &name in &rule.selector.names {
                        index.by_name.entry(name).or_default().push(i);
                    }
                }
            }
        }
        index
    }

    /// 把可能命中的规则下标写入 `out`：**升序、无重复**。
    ///
    /// `out` 是调用方复用的暂存缓冲（进入前会被清空），热路径零分配。
    pub fn candidates(&self, tag: NodeTag, names: &[&'static str], out: &mut Vec<u32>) {
        out.clear();
        out.extend_from_slice(&self.any);
        if let Some(v) = self.by_tag.get(&tag) {
            out.extend_from_slice(v);
        }
        for &name in names {
            if let Some(v) = self.by_name.get(name) {
                out.extend_from_slice(v);
            }
            if let Some(v) = self.by_tag_name.get(&(tag, name)) {
                out.extend_from_slice(v);
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    /// postings 条目总数（调试与门禁用，反映索引规模）。
    pub fn posting_count(&self) -> usize {
        let mut n = self.any.len() + self.by_tag.len();
        for v in self.by_name.values() {
            n += v.len();
        }
        for v in self.by_tag_name.values() {
            n += v.len();
        }
        n
    }

    /// `(tag, name)` postings, in wire order (tag ascending, name by string table).
    pub fn tag_name_postings(&self) -> &HashMap<(NodeTag, &'static str), Vec<u32>> {
        &self.by_tag_name
    }

    /// Wildcard-tag, required-name postings.
    pub fn name_postings(&self) -> &HashMap<&'static str, Vec<u32>> {
        &self.by_name
    }

    /// Tag-only postings.
    pub fn tag_postings(&self) -> &HashMap<NodeTag, Vec<u32>> {
        &self.by_tag
    }

    /// Rules with neither tag nor name constraints.
    pub fn any_postings(&self) -> &[u32] {
        &self.any
    }
}

/// 样式表能力摘要（§4.1）：影响匹配结果的 selector 特性是否**可能出现**。
///
/// `apply` 用它精确缩短缓存键：没有状态规则就不必把 `states` 放进键，没有结构化
/// 伪类就不必放 `index/count`，没有组合器链就不必带祖先链。缩短只会让更多节点
/// 共享同一条命中结果，而由于对应特性根本不可能影响结果，**不会**造成假命中。
// `PropertyKey` 的地址即身份，核心没有给它实现 PartialEq/Eq，因此这里不派生
// 两者；摘要只用于读取，不做值比较。
#[derive(Debug, Clone)]
pub struct SheetCapabilities {
    /// 有效规则条数（空规则已在 `from_rules` 剔除）。
    pub rule_count: usize,
    /// 出现过的 tag 位掩码（bit = `NodeTag as u8`）。
    pub tags: u8,
    /// 全部规则 `require | exclude` 的并集；为空则匹配与伪状态无关。
    pub states: StateFlags,
    /// 是否存在结构化伪类规则。
    pub structural: bool,
    /// 是否存在组合器链规则。
    pub chains: bool,
    /// 是否至少有一条规则带分类名。
    pub names: bool,
    /// 出现过的属性键（按地址去重并排序；`&'static PropertyKey` 的地址即身份）。
    pub properties: Vec<&'static PropertyKey>,
}

impl SheetCapabilities {
    fn from_rules(rules: &[StyleRule]) -> Self {
        let mut tags = 0u8;
        let mut states = StateFlags::EMPTY;
        let mut structural = false;
        let mut chains = false;
        let mut names = false;
        let mut properties: Vec<&'static PropertyKey> = Vec::new();
        for rule in rules {
            if let Some(tag) = rule.selector.tag {
                tags |= 1u8 << (tag as u8);
            }
            names |= !rule.selector.names.is_empty();
            states = states.union(rule.require).union(rule.exclude);
            structural |= !rule.structural.is_empty();
            chains |= !rule.chain.is_empty();
            // 尾链的状态/结构化要求也要进能力摘要：`apply` 可能据此把当前
            // 节点的 states / index / count 归一化掉，而尾部要求正是靠祖先
            // 携带的这些维度求值的。（祖先维度本身始终在 ancestors 键里。）
            for tail in &rule.chain_requirements {
                states = states.union(tail.require).union(tail.exclude);
                structural |= !tail.structural.is_empty();
            }
            properties.extend(rule.declarations.iter().map(|d| d.key));
        }
        properties.sort_unstable_by_key(|k| *k as *const PropertyKey as usize);
        properties.dedup_by_key(|k| *k as *const PropertyKey as usize);
        Self {
            rule_count: rules.len(),
            tags,
            states,
            structural,
            chains,
            names,
            properties,
        }
    }

    /// 该表是否完全不含状态/结构化/组合器/分类名约束（纯 tag 通配表）。
    pub fn is_unconstrained(&self) -> bool {
        self.states.is_empty() && !self.structural && !self.chains && !self.names
    }
}

/// R2 lazy rule store (WP-F): a ZST1 blob whose declarations are decoded on
/// first match rather than at load time.
///
/// The blob was already fully validated by `zephyra_style::decode::decode`
/// before this store was built, so `declarations` cannot fail on a valid store;
/// a corrupt blob would have been rejected with `Err` at load time. `OnceLock`
/// keeps `StyleSheet` `Sync` (it is held in `Arc` by `SheetStyler`).
#[derive(Debug, Clone)]
pub struct LazyRuleBlob {
    pub(crate) bytes: Vec<u8>,
    pub(crate) strings: StringTable,
    /// `(offset, length)` of each rule's declaration blob, in sorted rule order.
    pub(crate) ranges: Vec<(usize, usize)>,
    cache: Vec<OnceLock<Vec<Declaration>>>,
}

impl LazyRuleBlob {
    pub fn new(bytes: Vec<u8>, strings: StringTable, ranges: Vec<(usize, usize)>) -> Self {
        let cache = (0..ranges.len()).map(|_| OnceLock::new()).collect();
        Self {
            bytes,
            strings,
            ranges,
            cache,
        }
    }

    /// Decode (once) the declarations of rule `i`.
    pub fn declarations(&self, i: usize) -> &[Declaration] {
        self.cache[i]
            .get_or_init(|| {
                let (off, len) = self.ranges[i];
                let slice = &self.bytes[off..off + len];
                let mut r = ValueReader::new(slice, &self.strings);
                let n = r.u32().expect("ZST1 declaration count") as usize;
                let mut out = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    let name = r.string().expect("ZST1 property name");
                    let key = zephyra_core::props::by_name(name)
                        .unwrap_or_else(|| panic!("unknown property key in ZST1 blob: {name}"));
                    let value = r.value().expect("ZST1 property value");
                    out.push(Declaration { key, value });
                }
                assert_eq!(r.remaining(), 0, "trailing bytes in ZST1 declaration blob");
                out
            })
            .as_slice()
    }
}

/// 整份样式表。**加载时已按优先级排好序**。
///
/// # 优先级怎么排
///
/// 与 Chrome 的层叠顺序一致（我们没有 `@layer`、没有来源分层）：
///
/// 1. **特异性高的赢**（分类名多的赢）
/// 2. 特异性**同级**时**后写的赢**
///
/// ⚠️ 这个排序在**加载时做一次**，`apply` 直接按序往下写。
/// 如果 `apply` 时还排序，就从 O(规则数) 变成 O(规则数²)——差一个数量级。
#[derive(Clone)]
pub struct StyleSheet {
    rules: Vec<StyleRule>,
    /// 加载期从 `rules` 派生；**不是第二种规则表示**，索引里只有下标。
    index: RuleIndex,
    /// 加载期从 `rules` 派生；`apply` 用它缩短缓存键。
    caps: SheetCapabilities,
    /// 样式代次：每次（重新）从规则构造时取新值，`clone` 共享。
    /// 热重载换表 ⇒ 代次不同 ⇒ 节点上旧匹配结果被拒。
    generation: u64,
    /// R2: 可选的 lazy 规则声明存储。派生数据，刻意不进 `Debug`。
    lazy: Option<LazyRuleBlob>,
}

/// 全局代次分配器。只保证「不同构造互不相同」，不参与任何序列化/哈希，
/// 因此不会破坏 fixture 的确定性。
static NEXT_SHEET_GENERATION: AtomicU64 = AtomicU64::new(1);

/// `Debug` 输出保持与原实现完全一致（只有 `rules`）：索引/代次是派生数据，
/// 不能让任何基于 `Debug` 字节的对拍因为多了几个字段而漂移。
impl fmt::Debug for StyleSheet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StyleSheet")
            .field("rules", &self.rules)
            .finish()
    }
}

impl Default for StyleSheet {
    fn default() -> Self {
        Self::build(Vec::new())
    }
}

impl StyleSheet {
    /// 空样式表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 唯一的构造出口：排序后的规则 → IR + 派生索引/能力/代次。
    fn build(rules: Vec<StyleRule>) -> Self {
        let index = RuleIndex::from_rules(&rules);
        let caps = SheetCapabilities::from_rules(&rules);
        let generation = NEXT_SHEET_GENERATION.fetch_add(1, Ordering::Relaxed);
        Self {
            rules,
            index,
            caps,
            generation,
            lazy: None,
        }
    }

    /// 装入规则，并**就地排好优先级**。
    ///
    /// ⚠️ 空规则会被剔掉——它们不参与竞争，留着只会让排序结果变脏
    /// （见 [`StyleRule::is_empty`]）。
    pub fn from_rules(rules: Vec<StyleRule>) -> Self {
        Self::from_rules_with_map(rules).0
    }

    /// Same drop-empty + sort as [`Self::from_rules`], but also returns the
    /// **source index** of every surviving rule, in final rule order.
    ///
    /// ZST1 stores one lazy declaration range per rule in **blob order**, while
    /// the sheet reorders rules here. The decoder uses this map to permute the
    /// ranges into final rule order before handing them to [`LazyRuleBlob`];
    /// `apply` then indexes both tables with the same sorted index `i`.
    /// Empty rules are dropped from the sheet and never emitted into the map,
    /// so their ranges disappear too and the two tables stay aligned.
    pub(crate) fn from_rules_with_map(rules: Vec<StyleRule>) -> (Self, Vec<usize>) {
        let mut numbered: Vec<(StyleRule, usize)> =
            rules.into_iter().enumerate().map(|(i, r)| (r, i)).collect();
        // ✅ **空规则必须在这里剔除**。`StyleRule::is_empty()` 只是个布尔，
        // 没人调就什么用都没有——而留着空规则的后果是它挡在排序结果里，
        // 让「同特异性时后写的赢」的依据变脏。
        //
        // ⚠️ 这行被 `git checkout -- ir.rs` 抹掉过一次（当时在隔壁文件做变异
        // 验证，顺手把整个文件回滚了）。教训：**有未提交改动时绝不对该文件
        // 用 `git checkout --`**。那次的表现是 `Control { }` 留下 1 条空规则，
        // 而空规则会让后面的规则看起来「没生效」。
        numbered.retain(|(r, _)| !r.is_empty());
        // 「特异性高的赢；同级时后写的赢」= 按 (特异性, order) 升序排。
        //
        // ⚠️ `order` 是规则**自己**带的原始次序，不是 enumerate 的下标——
        // 因为调用方（解析器）可能分批造规则，那时下标就不等于样式表里的次序了。
        // 携带的 enumerate 下标只用于还原 lazy 声明范围，不参与排序键。
        //
        // Rust 的 `sort_by_key` 是稳定排序，而这里排序键已完全确定
        // （特异性 + order 合起来唯一），稳定与否都不影响结果。
        numbered.sort_by_key(|(r, _)| (r.specificity(), r.order));
        let (rules, map): (Vec<_>, Vec<_>) = numbered.into_iter().unzip();
        (Self::build(rules), map)
    }

    /// 全部规则（已排好序）。
    pub fn rules(&self) -> &[StyleRule] {
        &self.rules
    }

    /// 能力摘要：调用方可据此跳过不可能出现的匹配维度。
    pub fn capabilities(&self) -> &SheetCapabilities {
        &self.caps
    }

    /// 只读的倒排索引（调试/门禁用；生产匹配走 `apply` 的内部路径）。
    pub fn index(&self) -> &RuleIndex {
        &self.index
    }

    /// 样式代次。节点上的 `MatchCache` 只在代次相同时才允许命中。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 附上 R2 lazy 声明存储（只由 `zephyra_style::decode` 调用）。
    pub fn with_lazy(mut self, lazy: LazyRuleBlob) -> Self {
        self.lazy = Some(lazy);
        self
    }

    /// 是否带 R2 lazy 规则存储。
    pub fn has_lazy_rules(&self) -> bool {
        self.lazy.is_some()
    }

    /// 规则 `i` 的声明：优先走 lazy blob，dev 路径回落到 IR。
    pub fn lazy_decls(&self, i: usize) -> Option<&[Declaration]> {
        self.lazy.as_ref().map(|l| l.declarations(i))
    }

    /// 把另一份样式表的规则并进来，`order` **接着往下编**。
    ///
    /// # 为什么必须接着编
    ///
    /// `order` 是同特异性时「后写的赢」的**唯一**依据。两份各自从 0 开始的话，
    /// 跨文件的同特异性规则谁赢就不确定了 —— 症状是「改了另一个文件里的规则
    /// 却没反应」，而那看起来像选择器写错了，极难定位。
    ///
    /// ⚠️ 也因此这个方法必须在 ir 模块内：`order` 是私有字段，
    /// 外面拿不到旧值，就接不上。
    pub fn merge(mut self, other: StyleSheet) -> Self {
        let next = self
            .rules
            .iter()
            .map(|r| r.order)
            .max()
            .map(|m| m + 1)
            .unwrap_or(0);
        for (i, r) in other.rules.into_iter().enumerate() {
            // 直接按字段搬运：P1 的伪状态/组合器字段必须一起过去，否则合并后
            // 扩展规则会退化成普通规则。
            self.rules.push(StyleRule {
                order: next + i as u32,
                ..r
            });
        }
        // 并进来的规则可能比原有的更具体，所以整体重排一次。
        // 加载期只做一次，`apply` 不负这个代价。
        Self::from_rules(self.rules)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zephyra_core::core::Color;
    use zephyra_core::props;

    const RED: Color = Color::rgb(1.0, 0.0, 0.0);
    const BLUE: Color = Color::rgb(0.0, 0.0, 1.0);
    const GREEN: Color = Color::rgb(0.0, 1.0, 0.0);

    fn rule(selector: Selector, color: Color, order: u32) -> StyleRule {
        StyleRule::new(
            selector,
            vec![Declaration {
                key: &props::BACKGROUND,
                value: PropertyValue::color(color),
            }],
            order,
        )
    }

    fn bg_of(rule: &StyleRule) -> Option<Color> {
        rule.declarations[0].value.get::<Color>()
    }

    #[test]
    fn selector_matches_covers_every_branch() {
        let tag = Selector::tag(NodeTag::Control);
        assert!(tag.matches(NodeTag::Control, &["anything"]));
        assert!(!tag.matches(NodeTag::Box, &[]), "类型不符直接失败");

        let named = Selector::named("danger");
        assert!(named.matches(NodeTag::Box, &["danger"]));
        assert!(!named.matches(NodeTag::Box, &[]), "空节点不带分类名");
        assert!(!named.matches(NodeTag::Box, &["safe"]));

        let both = Selector {
            tag: Some(NodeTag::Control),
            names: vec!["danger", "compact"],
        };
        assert!(both.matches(NodeTag::Control, &["compact", "danger"]));
        assert!(
            !both.matches(NodeTag::Control, &["danger"]),
            "少一个分类名就不算命中"
        );
        assert!(!both.matches(NodeTag::Box, &["danger", "compact"]));
    }

    #[test]
    fn specificity_counts_only_names_and_empty_rule_is_detected() {
        assert_eq!(Selector::tag(NodeTag::Control).specificity(), 0);
        assert_eq!(Selector::named("a").specificity(), 1);
        assert_eq!(
            Selector {
                tag: Some(NodeTag::Box),
                names: vec!["a", "b", "c"],
            }
            .specificity(),
            3
        );

        let empty = StyleRule::new(Selector::named("a"), Vec::new(), 0);
        assert!(empty.is_empty());
        assert!(!rule(Selector::named("a"), RED, 0).is_empty());
    }

    #[test]
    fn extended_selector_fields_survive_builders_merge_and_feed_specificity() {
        let plain = rule(Selector::named("a"), RED, 0);
        assert!(plain.excluded_names.is_empty());
        assert!(plain.chain_requirements.is_empty());
        assert_eq!(plain.specificity(), 1);

        let extended = rule(Selector::named("a"), RED, 0).with_extended_selector(
            StateFlags::HOVERED,
            StateFlags::DISABLED,
            vec!["danger"],
            vec![StructuralState::FirstChild],
            vec![(Combinator::Child, Selector::named("b"))],
            vec![TailRequirements {
                require: StateFlags::FOCUSED,
                excluded_names: vec!["muted"],
                ..Default::default()
            }],
        );
        assert_eq!(extended.excluded_names, vec!["danger"]);
        assert_eq!(extended.chain.len(), extended.chain_requirements.len());
        // 1 base + 1 require + 1 exclude + 1 not-name + 1 structural
        // + 1 chain name + 1 tail require + 1 tail not-name
        assert_eq!(extended.specificity(), 8);

        // `merge` 用 struct update 搬运字段，新增字段同样不能丢。
        let merged = StyleSheet::new().merge(StyleSheet::from_rules(vec![extended.clone()]));
        assert_eq!(merged.rules()[0].excluded_names, vec!["danger"]);
        assert_eq!(
            merged.rules()[0].chain_requirements,
            extended.chain_requirements
        );

        // 旧四参数入口不带新字段，特异性也与原实现一致。
        let legacy = rule(Selector::named("a"), RED, 0).with_extended(
            StateFlags::EMPTY,
            StateFlags::EMPTY,
            Vec::new(),
            Vec::new(),
        );
        assert!(legacy.excluded_names.is_empty() && legacy.chain_requirements.is_empty());
        assert_eq!(legacy.specificity(), 1);
    }

    #[test]
    fn from_rules_drops_empty_rules_and_sorts_by_specificity_then_order() {
        assert!(StyleSheet::new().rules().is_empty());

        let sheet = StyleSheet::from_rules(vec![
            rule(Selector::named("a"), RED, 0),
            StyleRule::new(Selector::named("b"), Vec::new(), 1), // 空规则要被剔除
            rule(Selector::named("a"), BLUE, 2),
            rule(Selector::tag(NodeTag::Control), GREEN, 3), // 特异性 0
        ]);
        assert_eq!(sheet.rules().len(), 3, "空规则不参与竞争");

        let orders: Vec<u32> = sheet.rules().iter().map(|r| r.order).collect();
        assert_eq!(orders, vec![3, 0, 2]);
        let colors: Vec<Option<Color>> = sheet.rules().iter().map(bg_of).collect();
        assert_eq!(
            colors,
            vec![Some(GREEN), Some(RED), Some(BLUE)],
            "特异性低的排前面；同特异性按原始次序"
        );
    }

    #[test]
    fn merge_renumbers_other_rules_and_resorts() {
        let a = StyleSheet::from_rules(vec![rule(Selector::named("x"), RED, 5)]);
        let b = StyleSheet::from_rules(vec![
            rule(Selector::named("x"), BLUE, 0),
            StyleRule::new(
                Selector {
                    tag: Some(NodeTag::Control),
                    names: vec!["x"],
                },
                vec![Declaration {
                    key: &props::BACKGROUND,
                    value: PropertyValue::color(GREEN),
                }],
                1,
            ),
        ]);

        let merged = a.clone().merge(b);
        assert_eq!(merged.rules().len(), 3);
        let orders: Vec<u32> = merged.rules().iter().map(|r| r.order).collect();
        assert_eq!(orders, vec![5, 6, 7], "other 的 order 要从 6 接着编");
        let colors: Vec<Option<Color>> = merged.rules().iter().map(bg_of).collect();
        assert_eq!(colors, vec![Some(RED), Some(BLUE), Some(GREEN)]);

        // 空表合并：对方规则从 0 开始编号；空 other 不改变原表。
        let from_empty = StyleSheet::new().merge(a.clone());
        assert_eq!(from_empty.rules()[0].order, 0);
        let unchanged = a.clone().merge(StyleSheet::new());
        assert_eq!(unchanged.rules().len(), 1);
        assert_eq!(unchanged.rules()[0].order, 5);
    }
}
