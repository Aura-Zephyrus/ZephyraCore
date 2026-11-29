//! 后端能力声明与能力决策记录。
//!
//! 决策记录的状态枚举借鉴 Chromium `config/gpu_feature_info.h:26-76`，规则判定借鉴
//! `config/gpu_control_list.h:25-95`，合并语义对齐 `config/gpu_driver_bug_workarounds.h:30-33`；
//! 性能档位与缓存预算参考 `config/device_perf_info.h:41-69` 与 `config/skia_limits.h:14-24`。
//! 这里只做纯决策：不引入平台探测、JSON 控制表、磁盘缓存或任何后端依赖。
//!
//! 既有的 6 个布尔字段保留为兼容视图（`BackendCapabilities::from_report` 由决策记录生成），
//! 现有调用方不需要修改；新调用方可以直接使用 `BackendFeatureReport`。

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// 6 个既有能力的有序全集，供兼容视图转换与测试遍历使用。
pub const ALL_CAPABILITIES: [Capability; 6] = [
    Capability::CustomBasic,
    Capability::CustomOffscreen,
    Capability::AttachmentSwitch,
    Capability::Readback,
    Capability::DeviceRebuild,
    Capability::Screenshot,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Capability {
    CustomBasic,
    CustomOffscreen,
    AttachmentSwitch,
    Readback,
    DeviceRebuild,
    Screenshot,
}

impl Capability {
    /// 返回稳定的 kebab-case 能力名；它同时是决策记录的键与 `Display` 的输出。
    pub fn as_str(self) -> &'static str {
        match self {
            Capability::CustomBasic => "custom-basic",
            Capability::CustomOffscreen => "custom-offscreen",
            Capability::AttachmentSwitch => "attachment-switch",
            Capability::Readback => "readback",
            Capability::DeviceRebuild => "device-rebuild",
            Capability::Screenshot => "screenshot",
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 单项能力的决策状态。优先级为 Blocklisted > Software > Disabled > Enabled，
/// Unknown 是「没有探测结果」的合并幺元（只与自身合并时仍为 Unknown）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FeatureStatus {
    Enabled,
    Disabled,
    Blocklisted,
    Software,
    Unknown,
}

impl FeatureStatus {
    /// 返回稳定的 kebab-case 状态名，供诊断列表与日志使用。
    pub fn as_str(self) -> &'static str {
        match self {
            FeatureStatus::Enabled => "enabled",
            FeatureStatus::Disabled => "disabled",
            FeatureStatus::Blocklisted => "blocklisted",
            FeatureStatus::Software => "software",
            FeatureStatus::Unknown => "unknown",
        }
    }

    /// 合并优先级；数值越大越优先。Unknown 为 0，因此与任何实际状态合并都取后者。
    fn rank(self) -> u8 {
        match self {
            FeatureStatus::Unknown => 0,
            FeatureStatus::Enabled => 1,
            FeatureStatus::Disabled => 2,
            FeatureStatus::Software => 3,
            FeatureStatus::Blocklisted => 4,
        }
    }
}

impl fmt::Display for FeatureStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 单项能力的决策记录：状态、判定原因与探测来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureDecision {
    pub status: FeatureStatus,
    pub reason: String,
    pub source: String,
}

impl FeatureDecision {
    /// 构造一条显式决策。
    pub fn new(
        status: FeatureStatus,
        reason: impl Into<String>,
        source: impl Into<String>,
    ) -> Self {
        Self {
            status,
            reason: reason.into(),
            source: source.into(),
        }
    }

    /// 构造「未收到探测结果」的决策；它永远不会被视为可用。
    pub fn unprobed(source: impl Into<String>) -> Self {
        Self::new(FeatureStatus::Unknown, "no probe result", source)
    }

    /// 与 Chromium `GpuFeatureInfo::IsFeatureEnabled` 一致：Software 仍算可用，
    /// 只是走软件回退；Blocklisted / Disabled / Unknown 均不可用。
    pub fn is_enabled(&self) -> bool {
        matches!(
            self.status,
            FeatureStatus::Enabled | FeatureStatus::Software
        )
    }
}

fn merge_decision(current: &FeatureDecision, extra: &FeatureDecision) -> FeatureDecision {
    match extra.status.rank().cmp(&current.status.rank()) {
        Ordering::Greater => extra.clone(),
        Ordering::Less => current.clone(),
        Ordering::Equal => {
            // 同优先级时按 (reason, source) 字典序较小者择胜，保证与合并顺序无关。
            let current_key = (current.reason.as_str(), current.source.as_str());
            let extra_key = (extra.reason.as_str(), extra.source.as_str());
            if extra_key < current_key {
                extra.clone()
            } else {
                current.clone()
            }
        }
    }
}

/// 驱动 workaround 集合，合并语义对齐 `GpuDriverBugWorkarounds::Append`：
/// 布尔标记取 OR，整数上限在两侧非零时取 min、一侧为零时取另一侧（0 表示沿用驱动限制）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriverWorkarounds {
    flags: BTreeSet<&'static str>,
    caps: BTreeMap<&'static str, u32>,
}

impl DriverWorkarounds {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_flag(&mut self, name: &'static str) -> &mut Self {
        self.flags.insert(name);
        self
    }

    pub fn has_flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }

    pub fn flags(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.flags.iter().copied()
    }

    /// 设置整数上限；0 表示「未设置，沿用驱动限制」。
    pub fn set_cap(&mut self, name: &'static str, value: u32) -> &mut Self {
        self.caps.insert(name, value);
        self
    }

    pub fn cap(&self, name: &str) -> u32 {
        self.caps.get(name).copied().unwrap_or(0)
    }

    pub fn caps(&self) -> impl Iterator<Item = (&'static str, u32)> + '_ {
        self.caps.iter().map(|(&name, &value)| (name, value))
    }

    /// 返回合并后的新集合，不改入参。
    pub fn merge(&self, extra: &Self) -> Self {
        let mut merged = self.clone();
        merged.append(extra);
        merged
    }

    /// 就地追加，遵循布尔 OR / 非零取 min 的规则。
    pub fn append(&mut self, extra: &Self) -> &mut Self {
        for &flag in &extra.flags {
            self.flags.insert(flag);
        }
        for (&name, &value) in &extra.caps {
            let slot = self.caps.entry(name).or_insert(0);
            *slot = merge_cap(*slot, value);
        }
        self
    }
}

fn merge_cap(current: u32, extra: u32) -> u32 {
    match (current, extra) {
        (0, value) | (value, 0) => value,
        (left, right) => left.min(right),
    }
}

/// 一个诊断条目，按能力名排序，供宿主输出「为什么某个能力不可用」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureDiagnostic {
    pub feature: &'static str,
    pub status: FeatureStatus,
    pub reason: String,
    pub source: String,
}

/// 后端能力决策记录：按能力名保存决策，并附带驱动 workaround 约束。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackendFeatureReport {
    decisions: BTreeMap<&'static str, FeatureDecision>,
    workarounds: DriverWorkarounds,
}

impl BackendFeatureReport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, feature: &'static str, decision: FeatureDecision) -> &mut Self {
        self.decisions.insert(feature, decision);
        self
    }

    pub fn with_decision(mut self, feature: &'static str, decision: FeatureDecision) -> Self {
        self.set(feature, decision);
        self
    }

    pub fn get(&self, feature: &str) -> Option<&FeatureDecision> {
        self.decisions.get(feature)
    }

    /// 缺失的探针返回 Unknown 决策，绝不隐式启用能力。
    pub fn decision_or_unknown(&self, feature: &'static str) -> FeatureDecision {
        self.get(feature)
            .cloned()
            .unwrap_or_else(|| FeatureDecision::unprobed("missing-probe"))
    }

    pub fn status(&self, feature: &str) -> FeatureStatus {
        self.get(feature)
            .map_or(FeatureStatus::Unknown, |decision| decision.status)
    }

    pub fn enabled(&self, feature: &str) -> bool {
        self.get(feature).is_some_and(FeatureDecision::is_enabled)
    }

    pub fn decisions(&self) -> impl Iterator<Item = (&'static str, &FeatureDecision)> + '_ {
        self.decisions
            .iter()
            .map(|(&name, decision)| (name, decision))
    }

    pub fn workarounds(&self) -> &DriverWorkarounds {
        &self.workarounds
    }

    pub fn workarounds_mut(&mut self) -> &mut DriverWorkarounds {
        &mut self.workarounds
    }

    /// 确定性合并：状态按优先级择胜，同优先级按 (reason, source) 字典序择胜；
    /// workaround 按 OR / min 合并。结果与入参顺序无关。
    pub fn merge(&self, extra: &Self) -> Self {
        let mut merged = self.clone();
        merged.merge_into(extra);
        merged
    }

    pub fn merge_into(&mut self, extra: &Self) -> &mut Self {
        for (&name, decision) in &extra.decisions {
            match self.decisions.get_mut(name) {
                Some(current) => *current = merge_decision(current, decision),
                None => {
                    self.decisions.insert(name, decision.clone());
                }
            }
        }
        self.workarounds.append(&extra.workarounds);
        self
    }

    /// 按能力名排序的诊断列表，包含不可用能力的原因与来源。
    pub fn diagnostics(&self) -> Vec<FeatureDiagnostic> {
        self.decisions
            .iter()
            .map(|(&feature, decision)| FeatureDiagnostic {
                feature,
                status: decision.status,
                reason: decision.reason.clone(),
                source: decision.source.clone(),
            })
            .collect()
    }

    /// 从既有布尔视图构造决策记录；true → Enabled，false → Disabled。
    pub fn from_capabilities(caps: &BackendCapabilities) -> Self {
        let mut report = Self::new();
        for capability in ALL_CAPABILITIES {
            let (status, reason) = if caps.has(capability) {
                (FeatureStatus::Enabled, "legacy flag enabled")
            } else {
                (FeatureStatus::Disabled, "legacy flag disabled")
            };
            report.set(
                capability.as_str(),
                FeatureDecision::new(status, reason, "legacy-backend-capabilities"),
            );
        }
        report
    }

    /// 依据决策内容对性能档位做确定性降级：任何 Blocklisted 决策压到 Low，
    /// 任何 Software 决策不允许 High（软件回退不该拿到最大缓存预算）。
    pub fn degrade_tier(&self, tier: PerfTier) -> PerfTier {
        let has_blocklisted = self
            .decisions
            .values()
            .any(|decision| decision.status == FeatureStatus::Blocklisted);
        let has_software = self
            .decisions
            .values()
            .any(|decision| decision.status == FeatureStatus::Software);
        if has_blocklisted {
            PerfTier::Low
        } else if has_software && tier == PerfTier::High {
            PerfTier::Medium
        } else {
            tier
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackendCapabilities {
    pub custom_basic: bool,
    pub custom_offscreen: bool,
    pub attachment_switch: bool,
    pub readback: bool,
    pub device_rebuild: bool,
    pub screenshot: bool,
}

impl BackendCapabilities {
    pub fn none() -> Self {
        Self::default()
    }
    pub fn all() -> Self {
        Self {
            custom_basic: true,
            custom_offscreen: true,
            attachment_switch: true,
            readback: true,
            device_rebuild: true,
            screenshot: true,
        }
    }
    pub fn has(&self, cap: Capability) -> bool {
        match cap {
            Capability::CustomBasic => self.custom_basic,
            Capability::CustomOffscreen => self.custom_offscreen,
            Capability::AttachmentSwitch => self.attachment_switch,
            Capability::Readback => self.readback,
            Capability::DeviceRebuild => self.device_rebuild,
            Capability::Screenshot => self.screenshot,
        }
    }
    pub fn with(mut self, cap: Capability, value: bool) -> Self {
        match cap {
            Capability::CustomBasic => self.custom_basic = value,
            Capability::CustomOffscreen => self.custom_offscreen = value,
            Capability::AttachmentSwitch => self.attachment_switch = value,
            Capability::Readback => self.readback = value,
            Capability::DeviceRebuild => self.device_rebuild = value,
            Capability::Screenshot => self.screenshot = value,
        }
        self
    }
    pub fn enabled_list(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.custom_basic {
            v.push("custom-basic");
        }
        if self.custom_offscreen {
            v.push("custom-offscreen");
        }
        if self.attachment_switch {
            v.push("attachment-switch");
        }
        if self.readback {
            v.push("readback");
        }
        if self.device_rebuild {
            v.push("device-rebuild");
        }
        if self.screenshot {
            v.push("screenshot");
        }
        v
    }
    pub fn disabled_list(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if !self.custom_basic {
            v.push("custom-basic");
        }
        if !self.custom_offscreen {
            v.push("custom-offscreen");
        }
        if !self.attachment_switch {
            v.push("attachment-switch");
        }
        if !self.readback {
            v.push("readback");
        }
        if !self.device_rebuild {
            v.push("device-rebuild");
        }
        if !self.screenshot {
            v.push("screenshot");
        }
        v
    }

    /// 由决策记录生成兼容视图：只有 Enabled / Software 的决策置位。
    pub fn from_report(report: &BackendFeatureReport) -> Self {
        let mut caps = Self::none();
        for capability in ALL_CAPABILITIES {
            caps = caps.with(capability, report.enabled(capability.as_str()));
        }
        caps
    }

    /// 供既有调用方迁移到新决策 API 的转换入口。
    pub fn to_report(&self) -> BackendFeatureReport {
        BackendFeatureReport::from_capabilities(self)
    }
}

pub trait CapabilityProvider {
    fn capabilities(&self) -> BackendCapabilities;
}

/// 是否存在独立显卡的三态输入，对应 Chrome 的 `HasDiscreteGpu`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiscreteGpu {
    No,
    Yes,
    #[default]
    Unknown,
}

/// 性能档位的纯输入；字段对应 Chrome `DevicePerfInfo` 中可移植的部分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PerfInputs {
    pub total_physical_memory_mb: u32,
    pub hardware_concurrency: u32,
    pub discrete_gpu: DiscreteGpu,
    pub software_rendering: bool,
}

impl PerfInputs {
    pub fn new(
        total_physical_memory_mb: u32,
        hardware_concurrency: u32,
        discrete_gpu: DiscreteGpu,
        software_rendering: bool,
    ) -> Self {
        Self {
            total_physical_memory_mb,
            hardware_concurrency,
            discrete_gpu,
            software_rendering,
        }
    }
}

/// 性能档位；默认 Medium 与当前固定的 2048 图集边长保持一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PerfTier {
    Low,
    Medium,
    High,
}

impl PerfTier {
    /// 根据纯输入确定档位；软件渲染强制 Low，独立显卡 + 16 GiB 内存 + 8 核才是 High。
    pub fn from_inputs(inputs: &PerfInputs) -> Self {
        if inputs.software_rendering {
            return Self::Low;
        }
        let high = inputs.total_physical_memory_mb >= 16 * 1024
            && inputs.hardware_concurrency >= 8
            && inputs.discrete_gpu == DiscreteGpu::Yes;
        if high {
            Self::High
        } else if inputs.total_physical_memory_mb >= 4 * 1024 && inputs.hardware_concurrency >= 4 {
            Self::Medium
        } else {
            Self::Low
        }
    }

    /// 返回该档位建议的缓存预算；每个字段都严格随档位递增。
    pub fn cache_budget(self) -> CacheBudget {
        match self {
            PerfTier::Low => CacheBudget {
                atlas_side_px: 1024,
                pso_cache_entries: 32,
                descriptor_count: 128,
                resource_cache_bytes: 16 * 1024 * 1024,
                glyph_cache_bytes: 4 * 1024 * 1024,
            },
            PerfTier::Medium => CacheBudget {
                atlas_side_px: 2048,
                pso_cache_entries: 128,
                descriptor_count: 512,
                resource_cache_bytes: 64 * 1024 * 1024,
                glyph_cache_bytes: 16 * 1024 * 1024,
            },
            PerfTier::High => CacheBudget {
                atlas_side_px: 4096,
                pso_cache_entries: 512,
                descriptor_count: 2048,
                resource_cache_bytes: 256 * 1024 * 1024,
                glyph_cache_bytes: 64 * 1024 * 1024,
            },
        }
    }
}

/// 缓存预算建议值。图集边长与 PSO / 描述符数量供后端采纳；
/// 字节预算对应 Chrome `skia_limits.h:18-20` 的两种缓存上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheBudget {
    pub atlas_side_px: u32,
    pub pso_cache_entries: u32,
    pub descriptor_count: u32,
    pub resource_cache_bytes: u64,
    pub glyph_cache_bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_display() {
        assert_eq!(Capability::CustomBasic.to_string(), "custom-basic");
        assert_eq!(Capability::Screenshot.to_string(), "screenshot");
    }
    #[test]
    fn capabilities_builder() {
        let caps = BackendCapabilities::none()
            .with(Capability::CustomBasic, true)
            .with(Capability::Readback, true);
        assert!(caps.has(Capability::CustomBasic));
        assert!(caps.has(Capability::Readback));
        assert!(!caps.has(Capability::CustomOffscreen));
        assert_eq!(caps.enabled_list(), vec!["custom-basic", "readback"]);
        assert_eq!(caps.disabled_list().len(), 4);
    }
    #[test]
    fn capabilities_all_none() {
        let all = BackendCapabilities::all();
        let none = BackendCapabilities::none();
        for cap in [
            Capability::CustomBasic,
            Capability::CustomOffscreen,
            Capability::AttachmentSwitch,
            Capability::Readback,
            Capability::DeviceRebuild,
            Capability::Screenshot,
        ] {
            assert!(all.has(cap));
            assert!(!none.has(cap));
        }
    }

    #[test]
    fn capability_provider_contract() {
        struct P;
        impl CapabilityProvider for P {
            fn capabilities(&self) -> BackendCapabilities {
                BackendCapabilities::none().with(Capability::CustomBasic, true)
            }
        }
        assert!(P.capabilities().has(Capability::CustomBasic));
    }

    #[test]
    fn capability_display_covers_every_variant() {
        assert_eq!(Capability::CustomBasic.to_string(), "custom-basic");
        assert_eq!(Capability::CustomOffscreen.to_string(), "custom-offscreen");
        assert_eq!(
            Capability::AttachmentSwitch.to_string(),
            "attachment-switch"
        );
        assert_eq!(Capability::Readback.to_string(), "readback");
        assert_eq!(Capability::DeviceRebuild.to_string(), "device-rebuild");
        assert_eq!(Capability::Screenshot.to_string(), "screenshot");
    }

    #[test]
    fn capabilities_with_toggles_every_flag() {
        for cap in [
            Capability::CustomBasic,
            Capability::CustomOffscreen,
            Capability::AttachmentSwitch,
            Capability::Readback,
            Capability::DeviceRebuild,
            Capability::Screenshot,
        ] {
            let on = BackendCapabilities::none().with(cap, true);
            assert!(on.has(cap), "with({cap:?}, true) must enable it");
            let off = BackendCapabilities::all().with(cap, false);
            assert!(!off.has(cap), "with({cap:?}, false) must disable it");
        }
    }

    #[test]
    fn capabilities_lists_reflect_each_flag() {
        let all = BackendCapabilities::all();
        assert_eq!(
            all.enabled_list(),
            vec![
                "custom-basic",
                "custom-offscreen",
                "attachment-switch",
                "readback",
                "device-rebuild",
                "screenshot",
            ]
        );
        assert!(all.disabled_list().is_empty());
        let none = BackendCapabilities::none();
        assert!(none.enabled_list().is_empty());
        assert_eq!(
            none.disabled_list(),
            vec![
                "custom-basic",
                "custom-offscreen",
                "attachment-switch",
                "readback",
                "device-rebuild",
                "screenshot",
            ]
        );
    }

    fn decision(status: FeatureStatus, reason: &'static str) -> FeatureDecision {
        FeatureDecision::new(status, reason, "test-probe")
    }

    fn single(status: FeatureStatus, reason: &'static str) -> BackendFeatureReport {
        BackendFeatureReport::new().with_decision("probe", decision(status, reason))
    }

    fn deterministic_orders() -> Vec<Vec<usize>> {
        let mut seed = 0x1234_5678_u32;
        let mut orders = Vec::new();
        for _ in 0..20 {
            let mut order = [0usize, 1, 2, 3, 4];
            for i in (1..order.len()).rev() {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let j = (seed as usize) % (i + 1);
                order.swap(i, j);
            }
            orders.push(order.to_vec());
        }
        orders
    }

    #[test]
    fn status_precedence_is_deterministic() {
        let reports = [
            single(FeatureStatus::Enabled, "a-enabled"),
            single(FeatureStatus::Disabled, "b-disabled"),
            single(FeatureStatus::Software, "c-software"),
            single(FeatureStatus::Blocklisted, "d-blocklisted"),
            single(FeatureStatus::Unknown, "e-unknown"),
        ];
        let canonical = reports[0]
            .merge(&reports[1])
            .merge(&reports[2])
            .merge(&reports[3])
            .merge(&reports[4]);
        assert_eq!(canonical.status("probe"), FeatureStatus::Blocklisted);
        assert!(!canonical.enabled("probe"));

        let orders = deterministic_orders();
        assert_eq!(orders.len(), 20);
        for order in orders {
            let mut merged = BackendFeatureReport::new();
            for index in order {
                merged.merge_into(&reports[index]);
            }
            assert_eq!(merged, canonical);
        }

        for (lower, higher) in [
            (FeatureStatus::Enabled, FeatureStatus::Disabled),
            (FeatureStatus::Disabled, FeatureStatus::Software),
            (FeatureStatus::Software, FeatureStatus::Blocklisted),
        ] {
            let left = single(lower, "left").merge(&single(higher, "right"));
            let right = single(higher, "right").merge(&single(lower, "left"));
            assert_eq!(left, right);
            assert_eq!(left.status("probe"), higher);
        }
        assert_eq!(
            single(FeatureStatus::Enabled, "probe-ok")
                .merge(&single(FeatureStatus::Unknown, "none"))
                .status("probe"),
            FeatureStatus::Enabled
        );
    }

    #[test]
    fn workaround_merge_uses_or_and_min() {
        let mut left = DriverWorkarounds::new();
        left.set_flag("left-only")
            .set_flag("shared")
            .set_cap("texture_size", 4096)
            .set_cap("array_size", 0)
            .set_cap("both_zero", 0)
            .set_cap("shared_cap", 100);
        let mut right = DriverWorkarounds::new();
        right
            .set_flag("right-only")
            .set_flag("shared")
            .set_cap("texture_size", 2048)
            .set_cap("array_size", 512)
            .set_cap("both_zero", 0)
            .set_cap("shared_cap", 300);

        let merged = left.merge(&right);
        assert!(merged.has_flag("left-only"));
        assert!(merged.has_flag("right-only"));
        assert!(merged.has_flag("shared"));
        assert_eq!(merged.flags().count(), 3);
        assert_eq!(merged.cap("texture_size"), 2048);
        assert_eq!(merged.cap("array_size"), 512);
        assert_eq!(merged.cap("both_zero"), 0);
        assert_eq!(merged.cap("shared_cap"), 100);
        assert_eq!(left.merge(&right), right.merge(&left));
        assert_eq!(merged.cap("missing"), 0);

        let mut accumulated = left.clone();
        accumulated.append(&right);
        accumulated.append(&right);
        assert_eq!(accumulated, merged);
    }

    #[test]
    fn perf_tier_selects_cache_budget() {
        let low = PerfTier::Low.cache_budget();
        let medium = PerfTier::Medium.cache_budget();
        let high = PerfTier::High.cache_budget();
        assert!(low.atlas_side_px < medium.atlas_side_px);
        assert!(medium.atlas_side_px < high.atlas_side_px);
        assert!(low.pso_cache_entries < medium.pso_cache_entries);
        assert!(medium.pso_cache_entries < high.pso_cache_entries);
        assert!(low.descriptor_count < medium.descriptor_count);
        assert!(medium.descriptor_count < high.descriptor_count);
        assert!(low.resource_cache_bytes < medium.resource_cache_bytes);
        assert!(medium.resource_cache_bytes < high.resource_cache_bytes);
        assert!(low.glyph_cache_bytes < medium.glyph_cache_bytes);
        assert!(medium.glyph_cache_bytes < high.glyph_cache_bytes);
        assert_eq!(medium.atlas_side_px, 2048);
    }

    #[test]
    fn perf_tier_from_inputs_is_deterministic() {
        assert_eq!(
            PerfTier::from_inputs(&PerfInputs::new(1024, 2, DiscreteGpu::No, false)),
            PerfTier::Low
        );
        assert_eq!(
            PerfTier::from_inputs(&PerfInputs::new(16 * 1024, 8, DiscreteGpu::No, false)),
            PerfTier::Medium
        );
        assert_eq!(
            PerfTier::from_inputs(&PerfInputs::new(16 * 1024, 8, DiscreteGpu::Yes, false)),
            PerfTier::High
        );
        assert_eq!(
            PerfTier::from_inputs(&PerfInputs::new(32 * 1024, 16, DiscreteGpu::Yes, true)),
            PerfTier::Low
        );
        assert_eq!(PerfTier::from_inputs(&PerfInputs::default()), PerfTier::Low);
    }

    #[test]
    fn report_degrades_tier_from_decisions() {
        let software = single(FeatureStatus::Software, "software-fallback");
        assert_eq!(software.degrade_tier(PerfTier::High), PerfTier::Medium);
        assert_eq!(software.degrade_tier(PerfTier::Medium), PerfTier::Medium);
        let blocklisted = single(FeatureStatus::Blocklisted, "driver-blocklist");
        assert_eq!(blocklisted.degrade_tier(PerfTier::High), PerfTier::Low);
        assert_eq!(
            single(FeatureStatus::Enabled, "probe-ok").degrade_tier(PerfTier::High),
            PerfTier::High
        );
    }

    #[test]
    fn legacy_booleans_match_report() {
        for capability in ALL_CAPABILITIES {
            let caps = BackendCapabilities::all().with(capability, false);
            let report = caps.to_report();
            assert_eq!(report.status(capability.as_str()), FeatureStatus::Disabled);
            let derived_view = report.decision_or_unknown(capability.as_str()).is_enabled();
            assert_eq!(caps.has(capability), derived_view);
            assert_eq!(
                BackendCapabilities::from_report(&report).has(capability),
                derived_view
            );
        }
        let all = BackendCapabilities::all();
        assert_eq!(BackendCapabilities::from_report(&all.to_report()), all);
        assert_eq!(
            BackendCapabilities::from_report(&BackendCapabilities::none().to_report()),
            BackendCapabilities::none()
        );
        let mixed = BackendCapabilities::none()
            .with(Capability::Readback, true)
            .with(Capability::Screenshot, true);
        let mixed_report = BackendFeatureReport::new()
            .with_decision(
                "readback",
                decision(FeatureStatus::Software, "software-fallback"),
            )
            .with_decision("screenshot", decision(FeatureStatus::Enabled, "probe-ok"));
        assert_eq!(BackendCapabilities::from_report(&mixed_report), mixed);
    }

    #[test]
    fn unknown_never_enables() {
        let empty = BackendFeatureReport::new();
        assert_eq!(empty.status("custom-basic"), FeatureStatus::Unknown);
        assert!(!empty.enabled("custom-basic"));
        let missing = empty.decision_or_unknown("custom-basic");
        assert_eq!(missing.status, FeatureStatus::Unknown);
        assert!(!missing.is_enabled());
        assert!(!BackendCapabilities::from_report(&empty).has(Capability::CustomBasic));

        let enabled = single(FeatureStatus::Enabled, "probe-ok");
        assert!(empty.merge(&enabled).enabled("probe"));
        assert_eq!(empty.merge(&enabled), enabled.merge(&empty));
        assert!(!decision(FeatureStatus::Disabled, "driver-off").is_enabled());
        assert!(!decision(FeatureStatus::Blocklisted, "blocklist").is_enabled());
        assert!(decision(FeatureStatus::Software, "software-fallback").is_enabled());
    }

    #[test]
    fn merge_is_commutative_and_associative() {
        let mut a = single(FeatureStatus::Enabled, "a-enabled");
        a.set("other", decision(FeatureStatus::Disabled, "a-other"));
        a.workarounds_mut().set_flag("a-flag").set_cap("cap", 64);
        let mut b = single(FeatureStatus::Software, "b-software");
        b.set("other", decision(FeatureStatus::Blocklisted, "b-other"));
        b.workarounds_mut().set_flag("b-flag").set_cap("cap", 32);
        let mut c = BackendFeatureReport::new();
        c.set("other", decision(FeatureStatus::Unknown, "c-other"));
        c.workarounds_mut().set_flag("c-flag").set_cap("cap", 0);

        let left = a.merge(&b).merge(&c);
        let right = c.merge(&b).merge(&a);
        assert_eq!(left, right);
        assert_eq!(left.status("probe"), FeatureStatus::Software);
        assert_eq!(left.status("other"), FeatureStatus::Blocklisted);
        assert_eq!(left.workarounds().cap("cap"), 32);
        assert_eq!(left.workarounds().flags().count(), 3);
    }

    #[test]
    fn equal_status_ties_break_lexicographically() {
        let alpha = single(FeatureStatus::Enabled, "alpha");
        let beta = single(FeatureStatus::Enabled, "beta");
        assert_eq!(alpha.merge(&beta), beta.merge(&alpha));
        assert_eq!(alpha.merge(&beta).get("probe").unwrap().reason, "alpha");
    }

    #[test]
    fn diagnostics_are_sorted_with_reasons() {
        let report = single(FeatureStatus::Software, "software-fallback")
            .with_decision(
                "readback",
                decision(FeatureStatus::Blocklisted, "driver-bug"),
            )
            .with_decision(
                "attachment-switch",
                decision(FeatureStatus::Enabled, "probe-ok"),
            );
        let diagnostics = report.diagnostics();
        let names: Vec<_> = diagnostics.iter().map(|entry| entry.feature).collect();
        assert_eq!(names, vec!["attachment-switch", "probe", "readback"]);
        assert_eq!(diagnostics[0].status, FeatureStatus::Enabled);
        assert_eq!(diagnostics[1].reason, "software-fallback");
        assert_eq!(diagnostics[2].source, "test-probe");
    }

    #[test]
    fn capability_as_str_matches_display() {
        for capability in ALL_CAPABILITIES {
            assert_eq!(capability.as_str(), capability.to_string());
        }
        assert_eq!(FeatureStatus::Blocklisted.to_string(), "blocklisted");
    }
}
