//! theme 模块的集成测试：补齐 `tests/unit/tests.rs` 未覆盖的角色与分支。
//!
//! 断言一律用**字面量**（确切角色名字符串、确切色值），不拿被测函数的返回值当
//! 判据——否则角色互换 / 条件反转的变异会显示绿色。

use std::borrow::Cow;

use zephyra_core::core::Color;
use zephyra_core::property::PropertyValue;
use zephyra_core::theme::{
    resolve_resource, resource_value, roles, Theme, ThemeContext, ThemeVariant,
};

// `control_fill_role` 的 6 条用例已随实现迁到
// `zephyra-ui/tests`（`src/migrated/control_fill.rs` 的 `mod tests`）；
// core 这里只剩令牌解析的测试，不再测控件状态选择。

// ============================== 全部语义角色 × 两个 variant ==============================

/// (角色键, 深色期望色, 浅色期望色)。色值全部照 `Theme::dark()` / `Theme::light()`
/// 的契约写成字面量；不做"从 Theme 字段读出来再比"的恒真断言。
// 权威定义在 theme.rs::Theme::dark() / Theme::light() 的 AETHER palette。
// 颜色一律写**线性空间字面量**（宿主编码到 sRGB 后才上屏），逐条对应 palette
// 字段与 Theme 构造时的派生角色；不做"从 Theme 字段读出来再比"的恒真断言。
const ALL_ROLES: &[(&str, Color, Color)] = &[
    (
        roles::SURFACE,
        Color::rgb(0.0037, 0.0086, 0.0152),
        Color::rgb(0.7913, 0.8550, 0.8796),
    ),
    (
        roles::SURFACE_ALT,
        Color::rgb(0.0075, 0.0176, 0.0296),
        Color::rgb(0.9047, 0.9387, 0.9560),
    ),
    (
        roles::SURFACE_ALT_TRANSLUCENT,
        Color::rgba(0.0075, 0.0176, 0.0296, 0.85),
        Color::rgba(0.9047, 0.9387, 0.9560, 0.85),
    ),
    (
        roles::CONTENT,
        Color::rgb(0.8070, 0.8796, 0.9047),
        Color::rgb(0.0075, 0.0194, 0.0331),
    ),
    (
        roles::CONTENT_SECONDARY,
        Color::rgb(0.3050, 0.4020, 0.4678),
        Color::rgb(0.1022, 0.1620, 0.2159),
    ),
    (
        roles::CONTENT_DISABLED,
        Color::rgb(0.1441, 0.2016, 0.2462),
        Color::rgb(0.2961, 0.3663, 0.4179),
    ),
    (
        roles::STROKE,
        Color::rgb(0.0252, 0.0545, 0.0802),
        Color::rgb(0.5457, 0.6445, 0.6939),
    ),
    (
        roles::CONTROL_FILL,
        Color::rgb(0.0110, 0.0262, 0.0423),
        Color::rgb(1.0, 1.0, 1.0),
    ),
    (
        roles::CONTROL_FILL_HOVER,
        Color::rgb(0.0194, 0.0437, 0.0666),
        Color::rgb(0.7758, 0.8469, 0.8714),
    ),
    (
        roles::CONTROL_FILL_PRESSED,
        Color::rgb(0.0319, 0.0704, 0.1022),
        Color::rgb(0.6240, 0.7231, 0.7682),
    ),
    (
        roles::ACCENT_FILL,
        Color::rgb(0.0242, 0.4508, 0.5395),
        Color::rgb(0.0033, 0.1683, 0.2159),
    ),
    (
        roles::ON_ACCENT_FILL,
        Color::rgb(0.0037, 0.0086, 0.0152),
        Color::rgb(1.0, 1.0, 1.0),
    ),
    (
        roles::FOCUS_RING,
        Color::rgb(0.0242, 0.4508, 0.5395),
        Color::rgb(0.0033, 0.1683, 0.2159),
    ),
    (
        roles::FOCUS_INNER,
        Color::rgba(0.0, 0.0, 0.0, 0.70),
        Color::rgb(1.0, 1.0, 1.0),
    ),
    (
        roles::CARD,
        Color::rgba(1.0, 1.0, 1.0, 0.055),
        Color::rgba(1.0, 1.0, 1.0, 0.82),
    ),
    (
        roles::CARD_SECONDARY,
        Color::rgba(1.0, 1.0, 1.0, 0.035),
        Color::rgba(0.9047, 0.9387, 0.9560, 0.5),
    ),
    (
        roles::CARD_BORDER,
        Color::rgba(0.6867, 0.8070, 0.8632, 0.12),
        Color::rgba(0.0075, 0.0194, 0.0331, 0.10),
    ),
    (
        roles::CONTROL_SECONDARY,
        Color::rgba(0.6867, 0.8070, 0.8632, 0.10),
        Color::rgba(0.9760, 0.9880, 0.9920, 0.70),
    ),
    (
        roles::CONTROL_TERTIARY,
        Color::rgba(0.6867, 0.8070, 0.8632, 0.05),
        Color::rgba(0.9760, 0.9880, 0.9920, 0.42),
    ),
    (
        roles::CONTROL_STRONG,
        Color::rgba(1.0, 1.0, 1.0, 0.52),
        Color::rgba(0.0075, 0.0194, 0.0331, 0.42),
    ),
    (
        roles::SWITCH_ACCENT,
        Color::rgb(0.0497, 0.6376, 0.2623),
        Color::rgb(0.0273, 0.3419, 0.1470),
    ),
    (
        roles::SWITCH_TRACK,
        Color::rgba(0.1900, 0.2400, 0.2800, 0.38),
        Color::rgba(0.0550, 0.0800, 0.0980, 0.24),
    ),
    (
        roles::CONTROL_BORDER,
        Color::rgba(0.6867, 0.8070, 0.8632, 0.10),
        Color::rgba(0.0075, 0.0194, 0.0331, 0.12),
    ),
    (
        roles::CONTROL_BORDER_STRONG,
        Color::rgba(0.6867, 0.8070, 0.8632, 0.58),
        Color::rgba(0.0075, 0.0194, 0.0331, 0.60),
    ),
    (
        roles::DIVIDER,
        Color::rgba(0.6867, 0.8070, 0.8632, 0.11),
        Color::rgba(0.0075, 0.0194, 0.0331, 0.14),
    ),
    (
        roles::LAYER,
        Color::rgba(0.0110, 0.0423, 0.0612, 0.42),
        Color::rgba(1.0, 1.0, 1.0, 0.82),
    ),
    (
        roles::SUCCESS,
        Color::rgb(0.0782, 0.5972, 0.2542),
        Color::rgb(0.0273, 0.3419, 0.1470),
    ),
    (
        roles::CAUTION,
        Color::rgb(0.9131, 0.5395, 0.0685),
        Color::rgb(0.3050, 0.1170, 0.0044),
    ),
    (
        roles::CRITICAL,
        Color::rgb(1.0, 0.1981, 0.2346),
        Color::rgb(0.6724, 0.0595, 0.0802),
    ),
    (
        roles::SUCCESS_BG,
        Color::rgb(0.0120, 0.0750, 0.0480),
        Color::rgb(0.7758, 0.9131, 0.8388),
    ),
    (
        roles::CAUTION_BG,
        Color::rgb(0.1100, 0.0750, 0.0180),
        Color::rgb(0.9647, 0.8714, 0.7011),
    ),
    (
        roles::CRITICAL_BG,
        Color::rgb(0.1200, 0.0400, 0.0480),
        Color::rgb(0.9647, 0.8148, 0.8228),
    ),
];

/// 取角色颜色并确认"可用"：alpha 必须 > 0（不是全透明），四通道不得全零。
/// 注意有些角色是 rgba(0,0,0,0.09) 这类"rgb 为零但 alpha 非零"的叠层色，
/// 所以判据必须看 alpha，不能只要求 rgb 非零。
fn resolved(theme: &Theme, role: &str) -> Color {
    let c = theme
        .role(role)
        .unwrap_or_else(|| panic!("{:?} 缺少角色 {role}", theme.variant));
    assert!(c.a > 0.0, "角色 {role} 返回了全透明色：{c:?}");
    assert!(
        !(c.r == 0.0 && c.g == 0.0 && c.b == 0.0 && c.a == 0.0),
        "角色 {role} 返回了全零色：{c:?}"
    );
    c
}

#[test]
fn every_role_resolves_to_exact_token_in_both_variants() {
    // 用 builtin 取主题，顺带把 variant → 主题映射也钉住。
    let dark = Theme::builtin(ThemeVariant::Dark);
    let light = Theme::builtin(ThemeVariant::Light);
    for &(role, dark_expected, light_expected) in ALL_ROLES {
        let dark_color = resolved(&dark, role);
        let light_color = resolved(&light, role);
        assert_eq!(dark_color, dark_expected, "深色角色 {role} 色值不符");
        assert_eq!(light_color, light_expected, "浅色角色 {role} 色值不符");
        // 任意两个角色的 match 臂互换、或 variant 取值对调，这条都会红。
        assert_ne!(dark_color, light_color, "角色 {role} 在两变体下必须不同");
    }
}

#[test]
fn builtin_variants_match_named_constructors() {
    assert_eq!(Theme::builtin(ThemeVariant::Light), Theme::light());
    assert_eq!(Theme::builtin(ThemeVariant::Dark), Theme::dark());
    assert_ne!(
        Theme::builtin(ThemeVariant::Light),
        Theme::builtin(ThemeVariant::Dark)
    );
    assert_eq!(Theme::light().variant, ThemeVariant::Light);
    assert_eq!(Theme::dark().variant, ThemeVariant::Dark);
}

#[test]
fn unknown_role_still_returns_none() {
    assert_eq!(Theme::dark().role("surfcae"), None);
    assert_eq!(Theme::light().role(""), None);
}

// ============================== 变体翻转 / ThemeContext ==============================

#[test]
fn theme_variant_toggled_flips_and_is_an_involution() {
    assert_eq!(ThemeVariant::Light.toggled(), ThemeVariant::Dark);
    assert_eq!(ThemeVariant::Dark.toggled(), ThemeVariant::Light);
    // 翻转不能是恒等，也不能翻过头。
    assert_ne!(ThemeVariant::Light.toggled(), ThemeVariant::Light);
    assert_ne!(ThemeVariant::Dark.toggled(), ThemeVariant::Dark);
    assert_eq!(ThemeVariant::Light.toggled().toggled(), ThemeVariant::Light);
    assert_eq!(ThemeVariant::Dark.toggled().toggled(), ThemeVariant::Dark);
}

#[test]
fn theme_context_toggle_swaps_variant_and_role_colors() {
    // 期望色取自命名构造器，不从 ctx 自己读，避免自证。
    let light_surface = Theme::light().role(roles::SURFACE);
    let dark_surface = Theme::dark().role(roles::SURFACE);
    assert_ne!(light_surface, dark_surface);

    let mut ctx = ThemeContext::new(ThemeVariant::Light);
    assert_eq!(ctx.theme().variant, ThemeVariant::Light);
    assert_eq!(ctx.theme().role(roles::SURFACE), light_surface);

    assert!(ctx.toggle(), "toggle 必须报告发生了变化");
    assert_eq!(ctx.theme().variant, ThemeVariant::Dark);
    assert_eq!(ctx.theme().role(roles::SURFACE), dark_surface);

    assert!(ctx.toggle());
    assert_eq!(ctx.theme().variant, ThemeVariant::Light);
    assert_eq!(ctx.theme().role(roles::SURFACE), light_surface);

    // 从 Dark 起步也要能翻回 Light。
    let mut ctx = ThemeContext::new(ThemeVariant::Dark);
    assert_eq!(ctx.theme().variant, ThemeVariant::Dark);
    assert!(ctx.toggle());
    assert_eq!(ctx.theme().variant, ThemeVariant::Light);
    assert_eq!(ctx.theme().role(roles::SURFACE), light_surface);
}

// ============================== resource_value / resolve_resource ==============================

#[test]
fn resource_value_resolves_every_role_to_its_exact_color() {
    for (variant, expected_offset) in [(ThemeVariant::Dark, 1usize), (ThemeVariant::Light, 2usize)]
    {
        let theme = Theme::builtin(variant);
        for row in ALL_ROLES {
            let (role, _, _) = *row;
            let expected = if expected_offset == 1 { row.1 } else { row.2 };
            let value = resource_value(&theme, role)
                .unwrap_or_else(|| panic!("{variant:?} 无法解析资源键 {role}"));
            assert!(
                matches!(value, PropertyValue::Color(_)),
                "{role} 必须解析成 Color，实得 {value:?}"
            );
            assert_eq!(
                value,
                PropertyValue::color(expected),
                "{variant:?} 角色 {role}"
            );
        }
    }
}

#[test]
fn resource_value_resolves_all_spacing_keys_to_exact_dips() {
    let theme = Theme::light();
    for (key, dip) in [
        ("spacing.none", 0.0),
        ("spacing.xxsmall", 2.0),
        ("spacing.xsmall", 4.0),
        ("spacing.small", 8.0),
        ("spacing.medium", 12.0),
        ("spacing.large", 16.0),
        ("spacing.xlarge", 20.0),
        ("spacing.xxlarge", 24.0),
    ] {
        let value = resource_value(&theme, key).unwrap_or_else(|| panic!("间距键 {key} 应可解析"));
        assert_eq!(value, PropertyValue::float(dip), "间距键 {key} 的 dip 值");
    }
}

#[test]
fn resource_value_unknown_key_returns_none() {
    let theme = Theme::dark();
    assert_eq!(resource_value(&theme, "surfcae"), None);
    assert_eq!(resource_value(&theme, "spacing.huge"), None);
    assert_eq!(resource_value(&theme, ""), None);
    // spacing 分支与角色分支互不串台。
    assert_eq!(resource_value(&theme, "surface.medium"), None);
}

#[test]
fn resolve_resource_returns_owned_color_for_a_valid_key() {
    let resource = PropertyValue::Resource(roles::SURFACE.into());
    let resolved = resolve_resource(&Theme::dark(), &resource).expect("surface 必须可解析");
    // 必须返回 Owned：Cow::Borrowed 会把资源键当成已解析值，切主题时永远拿到旧键。
    assert!(matches!(resolved, Cow::Owned(_)), "解析结果必须是拥有者");
    assert_eq!(
        resolved.as_ref(),
        &PropertyValue::color(Color::rgb(0.0037, 0.0086, 0.0152))
    );
}

#[test]
fn resolve_resource_re_resolves_the_same_key_for_each_theme() {
    let resource = PropertyValue::Resource(roles::ACCENT_FILL.into());
    let dark = resolve_resource(&Theme::dark(), &resource).unwrap();
    let light = resolve_resource(&Theme::light(), &resource).unwrap();
    assert_eq!(
        dark.as_ref(),
        &PropertyValue::color(Color::rgb(0.0242, 0.4508, 0.5395))
    );
    assert_eq!(
        light.as_ref(),
        &PropertyValue::color(Color::rgb(0.0033, 0.1683, 0.2159))
    );
    assert_ne!(dark, light, "同一个资源键必须随主题重解析");
    // 解析不能写回原属性：键必须留着，否则第二次切主题失效。
    assert!(resource.is_resource());
    assert_eq!(resource.resource_key(), Some(roles::ACCENT_FILL));
}

#[test]
fn resolve_resource_resolves_spacing_keys_too() {
    let resource = PropertyValue::Resource("spacing.medium".into());
    let resolved = resolve_resource(&Theme::dark(), &resource).unwrap();
    assert_eq!(resolved.as_ref(), &PropertyValue::float(12.0));
}

#[test]
fn resolve_resource_non_resource_value_returns_none() {
    let theme = Theme::dark();
    assert!(resolve_resource(&theme, &PropertyValue::color(Color::rgb(1.0, 0.0, 0.0))).is_none());
    assert!(resolve_resource(&theme, &PropertyValue::float(12.0)).is_none());
    // 字符串字面量长得像键也不是 Resource 变体，不得被误解析。
    assert!(resolve_resource(&theme, &PropertyValue::static_str("surface")).is_none());
}

#[test]
fn resolve_resource_unknown_key_returns_none_instead_of_black() {
    let resource = PropertyValue::Resource("not_a_role".into());
    assert!(resolve_resource(&Theme::dark(), &resource).is_none());
    assert!(resolve_resource(&Theme::light(), &resource).is_none());
}
