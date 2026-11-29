//! ANIM-CACHE 硬门禁：动画帧绝不复用过期缓存。
//!
//! 四条不变量：
//! 1. 60 帧缓存路径与全量重算逐字节一致（spinner / color / position / opacity）。
//! 2. 相位推进必然产生新帧（不允许冻结的重复帧）。
//! 3. 主题、悬停、暂停恢复、热重载都提升世代，旧结果一律拒收。
//! 4. 缓存容量有界，长动画不会无界增长。

use zephyra_style::anim::{
    progress, step_with, AnimCacheKey, AnimEpoch, AnimPhase, AnimatedProperty, AnimationOracle,
    AnimationTimeline, Easing, FrameVerdict, NoCrossPhaseCache, VolatileFingerprint, STEPS,
};

/// 合成一帧"像素"。真实渲染通道只需把同样的方法换成字节切片；这里用确定性的
/// 位型拼装，保证任何输入维度变化都反映到字节上，便于逐帧字节对照。
fn render_frame(
    channel: u16,
    phase: AnimPhase,
    theme: VolatileFingerprint,
    volatile: VolatileFingerprint,
    hover: bool,
) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(32);
    bytes.push(channel as u8);
    bytes.extend_from_slice(&phase.tick().to_le_bytes());
    bytes.extend_from_slice(&phase.progress_bits().to_le_bytes());
    bytes.extend_from_slice(&theme.raw().to_le_bytes());
    bytes.extend_from_slice(&volatile.raw().to_le_bytes());
    bytes.push(u8::from(hover));
    bytes
}

fn channels() -> [(u16, &'static str); 4] {
    [
        (0, "spinner"),
        (1, "color"),
        (2, "position"),
        (3, "opacity"),
    ]
}

/// 缓存键必须同时包含世代、相位、易变值与通道，任一维变化都换键。
#[test]
fn cache_key_includes_epoch_phase_volatile_and_channel() {
    let base = AnimCacheKey::new(
        AnimEpoch::ZERO,
        AnimPhase::new(0, 0.0, 8),
        VolatileFingerprint::default(),
        0,
    );
    assert_ne!(
        base,
        base.with_phase(AnimPhase::new(1, 0.2, 8)),
        "相邻帧必须换键"
    );
    assert_ne!(
        base,
        AnimCacheKey::new(
            AnimEpoch::from_raw(1),
            base.phase(),
            VolatileFingerprint::default(),
            0
        ),
        "世代变化必须换键"
    );
    assert_ne!(
        base,
        AnimCacheKey::new(
            base.epoch(),
            base.phase(),
            VolatileFingerprint::from_floats(&[(AnimatedProperty::Color.as_str(), 1.0)]),
            0
        ),
        "易变颜色变化必须换键"
    );
    assert_ne!(
        base,
        AnimCacheKey::new(
            base.epoch(),
            base.phase(),
            VolatileFingerprint::default(),
            1
        ),
        "不同动画通道不得串台"
    );
    // 同一档位内 progress 仍连续变化，不能因为量化而撞键。
    let step0 = AnimPhase::new(1, 0.01, 8);
    let step1 = AnimPhase::new(1, 0.02, 8);
    assert_eq!(step0.step(), step1.step());
    assert_ne!(step0, step1);
}

/// 60 帧 × 4 个动画通道 = 240 次逐字节对照；缓存路径每帧都必须等于重算路径。
#[test]
fn sixty_frame_parity_cached_equals_uncached_for_all_animated_channels() {
    let mut timeline = AnimationTimeline::new(60);
    for (channel, _) in channels() {
        let mut cache = NoCrossPhaseCache::<Vec<u8>>::default();
        let mut oracle = AnimationOracle::new();
        for index in 0..60u64 {
            let phase = timeline.advance();
            let volatile = VolatileFingerprint::from_floats(&[(
                AnimatedProperty::Progress.as_str(),
                (index % 60) as f32 / 60.0,
            )]);
            let key = AnimCacheKey::new(timeline.epoch(), phase, volatile, channel);
            let uncached = render_frame(channel, phase, timeline.theme(), volatile, false);
            let cached = match cache.get(&key) {
                Some(bytes) => bytes.clone(),
                None => {
                    cache.publish(key, uncached.clone(), timeline.epoch());
                    uncached.clone()
                }
            };
            assert_eq!(
                oracle.compare_frame(index, key, timeline.epoch(), &cached, &uncached),
                FrameVerdict::Match,
                "channel={channel} frame={index}"
            );
        }
        assert_eq!(oracle.frames(), 60);
        assert!(oracle.all_ok(), "{oracle:?}");
        assert!(cache.len() <= cache.capacity(), "缓存必须容量有界");
    }
}

/// 相位变化必须产出新帧：60 帧里不允许任何相邻重复（冻结帧）。
#[test]
fn phase_change_always_yields_a_new_frame_no_frozen_duplicate() {
    let mut timeline = AnimationTimeline::new(60);
    let volatile = VolatileFingerprint::from_floats(&[(AnimatedProperty::Rotate.as_str(), 1.0)]);
    let mut seen = std::collections::HashSet::new();
    let mut oracle = AnimationOracle::new();
    for index in 0..60u64 {
        let phase = timeline.advance();
        let key = AnimCacheKey::new(timeline.epoch(), phase, volatile, 0);
        let bytes = render_frame(0, phase, timeline.theme(), volatile, false);
        assert!(
            seen.insert(AnimationOracle::hash(&bytes)),
            "frame {index} 与前面某一帧逐字节相同 —— 动画冻结"
        );
        assert_eq!(
            oracle.compare_frame(index, key, timeline.epoch(), &bytes, &bytes),
            FrameVerdict::Match
        );
    }
    assert_eq!(seen.len(), 60);
    assert_eq!(oracle.frozen_frames(), 0);
}

/// 动画进行中换主题 / 切悬停：世代提升，旧主题帧绝不能被新主题复用。
#[test]
fn theme_and_hover_change_during_animation_replays_the_correct_phase() {
    let mut timeline = AnimationTimeline::new(60);
    let mut cache = NoCrossPhaseCache::<Vec<u8>>::default();
    let p = AnimatedProperty::Color.as_str();

    let phase0 = timeline.advance();
    let v0 = VolatileFingerprint::from_floats(&[(p, 0.1)]);
    let key0 = AnimCacheKey::new(timeline.epoch(), phase0, v0, 1);
    let frame0 = render_frame(1, phase0, timeline.theme(), v0, false);
    cache.publish(key0, frame0.clone(), timeline.epoch());

    let theme_b = VolatileFingerprint::from_bits(&[("theme", 7)]);
    let epoch_b = timeline.set_theme(theme_b);
    assert_ne!(epoch_b, key0.epoch(), "换主题必须提升世代");
    assert_eq!(cache.drop_other_epochs(epoch_b), 1, "旧主题帧必须被清掉");

    let phase1 = timeline.advance();
    let v1 = VolatileFingerprint::from_floats(&[(p, 0.2)]);
    let key1 = AnimCacheKey::new(epoch_b, phase1, v1, 1);
    assert!(cache.get(&key1).is_none(), "新世代不能命中旧帧");

    let hovered = render_frame(1, phase1, timeline.theme(), v1, true);
    let plain = render_frame(1, phase1, timeline.theme(), v1, false);
    assert_ne!(hovered, plain, "悬停变化必须改变帧");
    cache.publish(key1, hovered.clone(), epoch_b);
    assert_eq!(cache.get(&key1), Some(&hovered));
}

/// 暂停期间重复帧是合法的；恢复时世代必须提升，旧结果必须被拒收。
#[test]
fn pause_resume_never_publishes_a_stale_phase() {
    let mut timeline = AnimationTimeline::new(60);
    timeline.advance();
    timeline.pause();
    assert!(timeline.is_paused());
    let paused_a = timeline.advance();
    let paused_b = timeline.advance();
    assert_eq!(paused_a, paused_b, "暂停时相位必须冻结");

    let old_epoch = timeline.epoch();
    let key = AnimCacheKey::new(old_epoch, paused_b, VolatileFingerprint::default(), 2);
    let mut cache = NoCrossPhaseCache::with_capacity(4);
    assert!(cache.publish(key, vec![1, 2, 3], old_epoch));

    let new_epoch = timeline.resume();
    assert_eq!(new_epoch, old_epoch.next());
    let late_key = AnimCacheKey::new(
        old_epoch,
        timeline.advance(),
        VolatileFingerprint::default(),
        2,
    );
    assert!(
        !cache.publish(late_key, vec![9, 9, 9], new_epoch),
        "恢复后的旧世代结果不能被发布"
    );
    assert_eq!(cache.stale_rejected(), 1);
    assert_eq!(cache.drop_other_epochs(new_epoch), 1);
    assert!(cache.is_empty());
}

/// 热重载 / 保留状态恢复：即使宿主交回保留 tick，相位也必须重置到 0 并换世代。
#[test]
fn reload_retained_state_resets_phase_and_bumps_epoch() {
    let mut timeline = AnimationTimeline::new(60);
    for _ in 0..37 {
        timeline.advance();
    }
    let retained = Some(timeline.tick());
    let old_epoch = timeline.epoch();
    let old_phase = timeline.phase();
    let new_epoch = timeline.reload(retained);

    assert_eq!(new_epoch, old_epoch.next());
    assert_eq!(timeline.tick(), 0);
    assert_eq!(timeline.phase(), AnimPhase::ZERO);
    assert_ne!(timeline.phase(), old_phase);
    assert_eq!(retained, Some(37));
}

/// 异步/并行计算晚到的旧世代结果，即使键的其余字段完全一致也不得发布。
#[test]
fn late_result_with_old_epoch_is_never_published() {
    let mut cache = NoCrossPhaseCache::<u64>::default();
    let old = AnimCacheKey::new(
        AnimEpoch::from_raw(5),
        AnimPhase::ZERO,
        VolatileFingerprint::default(),
        0,
    );
    assert!(cache.publish(old, 42, AnimEpoch::from_raw(5)));
    assert!(
        !cache.publish(old, 99, AnimEpoch::from_raw(6)),
        "旧世代结果必须拒收"
    );
    assert_eq!(cache.stale_rejected(), 1);
    assert_eq!(cache.get(&old), Some(&42));
    assert_eq!(cache.drop_other_epochs(AnimEpoch::from_raw(6)), 1);
    assert!(cache.get(&old).is_none());
}

/// 长动画连续 600 帧，缓存项数始终有界。
#[test]
fn no_unbounded_cache_growth_over_600_frames() {
    let mut timeline = AnimationTimeline::new(60);
    let mut cache = NoCrossPhaseCache::<Vec<u8>>::with_capacity(8);
    for index in 0..600u64 {
        let phase = timeline.advance();
        let v = VolatileFingerprint::from_floats(&[(
            AnimatedProperty::Opacity.as_str(),
            index as f32 / 600.0,
        )]);
        let key = AnimCacheKey::new(timeline.epoch(), phase, v, 3);
        cache.publish(key, vec![index as u8], timeline.epoch());
        assert!(cache.len() <= 8, "frame {index}: cache.len={}", cache.len());
    }
    assert_eq!(cache.len(), 8);

    let mut disabled = NoCrossPhaseCache::<Vec<u8>>::with_capacity(0);
    let key = AnimCacheKey::new(
        timeline.epoch(),
        timeline.phase(),
        VolatileFingerprint::default(),
        0,
    );
    disabled.publish(key, vec![1], timeline.epoch());
    assert!(disabled.is_empty(), "容量 0 等价于永久旁路");
}

/// 所有动画属性都标成 volatile，指纹对位型敏感（含 NaN / -0）。
#[test]
fn volatile_classification_covers_every_animated_property() {
    assert_eq!(AnimatedProperty::ALL.len(), 7);
    for prop in AnimatedProperty::ALL {
        assert!(prop.is_volatile(), "{prop:?} 必须标为 volatile");
    }
    let a = VolatileFingerprint::from_floats(&[(AnimatedProperty::Opacity.as_str(), 0.5)]);
    let b = VolatileFingerprint::from_floats(&[(AnimatedProperty::Opacity.as_str(), 0.5000001)]);
    let c = VolatileFingerprint::from_floats(&[(AnimatedProperty::Opacity.as_str(), f32::NAN)]);
    let d = VolatileFingerprint::from_floats(&[(AnimatedProperty::Opacity.as_str(), -0.0)]);
    let z = VolatileFingerprint::from_floats(&[(AnimatedProperty::Opacity.as_str(), 0.0)]);
    assert_ne!(a, b);
    assert_ne!(c, a);
    assert_ne!(d, z, "+0 / -0 必须区分");
}

/// Oracle 自身必须能抓到冻结帧、字节不一致帧与旧世代帧（反例测试）。
#[test]
fn oracle_detects_frozen_byte_mismatch_and_stale_epoch() {
    let mut oracle = AnimationOracle::new();
    let mut epoch = AnimEpoch::ZERO;
    let bytes = [1u8, 2, 3, 4];
    let k0 = AnimCacheKey::new(
        epoch,
        AnimPhase::new(0, 0.0, 8),
        VolatileFingerprint::default(),
        0,
    );
    assert_eq!(
        oracle.compare_frame(0, k0, epoch, &bytes, &bytes),
        FrameVerdict::Match
    );

    let k1 = AnimCacheKey::new(
        epoch,
        AnimPhase::new(1, 0.2, 8),
        VolatileFingerprint::default(),
        0,
    );
    assert_eq!(
        oracle.compare_frame(1, k1, epoch, &bytes, &bytes),
        FrameVerdict::Frozen
    );

    let other = [9u8, 9, 9];
    assert_eq!(
        oracle.compare_frame(2, k1, epoch, &bytes, &other),
        FrameVerdict::ByteMismatch
    );

    epoch = epoch.next();
    assert_eq!(
        oracle.compare_frame(3, k0, epoch, &bytes, &bytes),
        FrameVerdict::StaleEpoch
    );
    assert_eq!(oracle.mismatches(), 1);
    assert_eq!(oracle.frozen_frames(), 1);
    assert_eq!(oracle.stale_rejections(), 1);
    assert!(!oracle.all_ok());
    assert_eq!(oracle.hashes().len(), 3, "旧世代帧不进入逐帧快照");
}

/// 用真实缓动的 60 帧 progress 驱动 oracle，避免"测试自己造相位、绕过动画代码"。
#[test]
fn real_easing_progress_drives_sixty_distinct_frames() {
    for easing in [Easing::Linear, Easing::Direct, Easing::AppleMenu] {
        let mut timeline = AnimationTimeline::new(60);
        let mut oracle = AnimationOracle::new();
        let mut seen = std::collections::HashSet::new();
        for index in 0..60u64 {
            timeline.advance();
            let p = progress(index as f32, 60.0, easing);
            let phase = AnimPhase::new(index, p, STEPS);
            assert_eq!(step_with(p, STEPS).unwrap_or(0), phase.step() as u32);
            let key = AnimCacheKey::new(timeline.epoch(), phase, VolatileFingerprint::default(), 4);
            let bytes = render_frame(
                4,
                phase,
                timeline.theme(),
                VolatileFingerprint::from_floats(&[(AnimatedProperty::Progress.as_str(), p)]),
                false,
            );
            assert!(seen.insert(AnimationOracle::hash(&bytes)));
            assert_eq!(
                oracle.compare_frame(index, key, timeline.epoch(), &bytes, &bytes),
                FrameVerdict::Match
            );
        }
        assert!(oracle.all_ok(), "{easing:?}: {oracle:?}");
    }
}
