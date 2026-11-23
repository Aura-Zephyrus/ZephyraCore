//! 本文件是 `lib.rs` 与 `macos.rs` 的测试实现（`#[cfg(test)] #[path=…] mod tests`）。
//!
//! 测的是**解析**而不是**探测**：探测要拉本机的 `sw_vers` / `defaults`，那台机器上
//! 是什么结果不是本 crate 的性质。解析是纯函数、且不依赖 macOS API，所以能在
//! Windows 宿主上钉死。
//!
//! 但「本机上跑出来的那个实现」也钉一条：它至少要**不 panic**，且 `name()` 与
//! 能力位符合文档 —— 否则一个 macOS 桌面上跑起来就炸，而症状是首帧没有画面。

use zephyra_platform::{
    ApplyOutcome, CornerPreference, Platform, ThemePreference, WindowChrome, WindowHandle,
};

use super::macos::{
    normalize_locale, parse_apple_languages, parse_defaults_theme, parse_sw_vers,
    parse_version_prefix,
};
use super::Macos;

// ── 版本 ────────────────────────────────────────────────────────────────

#[test]
fn sw_vers_product_version_is_parsed() {
    assert_eq!(parse_sw_vers("14.5.1\n"), Some((14, 5, 1)));
}

#[test]
fn sw_vers_missing_patch_defaults_to_zero() {
    assert_eq!(parse_sw_vers("15.2\n"), Some((15, 2, 0)));
    assert_eq!(parse_sw_vers("26\n"), Some((26, 0, 0)));
}

#[test]
fn a_non_numeric_product_version_is_unknown_not_zero() {
    // 报 (0,0,0) 会让「版本未知」与「版本是 0」在能力判定上混同。
    assert_eq!(parse_sw_vers("ProductVersion: 14.5"), None);
    assert_eq!(parse_version_prefix("rolling"), None);
}

#[test]
fn version_suffix_is_not_part_of_the_number() {
    assert_eq!(parse_version_prefix("14.5 beta 2"), Some((14, 5, 0)));
}

// ── 深浅色 ──────────────────────────────────────────────────────────────

#[test]
fn apple_interface_style_dark_is_dark() {
    assert_eq!(parse_defaults_theme("Dark\n"), Some(ThemePreference::Dark));
    assert_eq!(
        parse_defaults_theme("\"Dark\"\n"),
        Some(ThemePreference::Dark)
    );
}

#[test]
fn apple_interface_style_light_is_light() {
    assert_eq!(
        parse_defaults_theme("Light\n"),
        Some(ThemePreference::Light)
    );
}

/// 浅色模式下 `AppleInterfaceStyle` 这个键不存在，`defaults` 会打印一句
/// "does not exist" 并以非 0 退出 —— 本函数不认这句，返回 `None`（不跟随）。
#[test]
fn missing_or_unknown_interface_style_is_unknown_not_light() {
    assert_eq!(parse_defaults_theme(""), None);
    assert_eq!(
        parse_defaults_theme(
            "The domain/default pair of (kCFPreferencesAnyApplication, AppleInterfaceStyle) does not exist\n"
        ),
        None
    );
}

// ── 语言 ────────────────────────────────────────────────────────────────

#[test]
fn apple_languages_are_parsed_in_order() {
    let stdout = "(\n    \"zh-CN\",\n    \"en\"\n)\n";
    assert_eq!(
        parse_apple_languages(stdout),
        vec!["zh-CN".to_string(), "en".to_string()]
    );
}

#[test]
fn apple_languages_single_line_form_is_parsed() {
    assert_eq!(
        parse_apple_languages("(en, \"zh-CN\")\n"),
        vec!["en".to_string(), "zh-CN".to_string()]
    );
}

#[test]
fn apple_languages_unquoted_tags_and_underscores_are_normalized() {
    assert_eq!(
        parse_apple_languages("(\n    en_US,\n    pt_BR\n)\n"),
        vec!["en-US".to_string(), "pt-BR".to_string()]
    );
}

#[test]
fn apple_languages_without_array_is_empty() {
    assert!(parse_apple_languages("").is_empty());
    assert!(parse_apple_languages("zh-CN\nen\n").is_empty());
    assert!(parse_apple_languages("(\n").is_empty());
}

#[test]
fn posix_locale_spellings_mean_unset() {
    assert_eq!(normalize_locale("C"), None);
    assert_eq!(normalize_locale("POSIX"), None);
}

#[test]
fn locale_tags_are_normalized_to_bcp47_shape() {
    assert_eq!(normalize_locale("zh_CN.UTF-8"), Some("zh-CN".into()));
    assert_eq!(
        normalize_locale("sr_RS.UTF-8@latin"),
        Some("sr-RS".into()),
        "@modifier 不是语言的一部分，要剥掉"
    );
}

// ── 实现本身 ────────────────────────────────────────────────────────────

#[test]
fn capabilities_report_queries_but_no_per_window_setters() {
    let macos = Macos::with_facts(None, Vec::new(), None);
    let caps = macos.capabilities();
    assert!(
        caps.system_theme_query && caps.system_language_query,
        "macOS 上「查询」两类事实是支持的"
    );
    assert!(
        !caps.dark_mode && !caps.corner_preference && !caps.caption_color && !caps.border_color,
        "「按请求设置」在 macOS 上没有可移植的 std 实现 —— 报 true 等于骗上层"
    );
}

#[test]
fn apply_window_chrome_reports_every_item_as_not_applied() {
    let macos = Macos::with_facts(None, Vec::new(), None);
    let out: ApplyOutcome = macos.apply_window_chrome(
        WindowHandle::from_raw(0),
        WindowChrome::minimal(true, CornerPreference::Round),
    );
    assert!(!out.all_applied());
    assert_eq!(
        out.to_string(),
        "dark=false corner=false caption=false border=false"
    );
}

#[test]
fn injected_facts_are_returned_verbatim() {
    let macos = Macos::with_facts(
        Some(ThemePreference::Dark),
        vec!["zh-CN".into(), "en".into()],
        Some((14, 5, 1)),
    );
    assert_eq!(macos.name(), "macos");
    assert_eq!(macos.system_theme(), Some(ThemePreference::Dark));
    assert_eq!(
        macos.system_languages(),
        vec!["zh-CN".to_string(), "en".to_string()]
    );
    assert_eq!(macos.version(), Some((14, 5, 1)));
}

#[test]
fn current_singleton_never_panics_and_answers_honestly() {
    // 这一条不测具体值 —— 那取决于跑的人的机器。测的是「首帧不会炸」。
    let macos = super::current();
    assert_eq!(macos.name(), "macos");
    let caps = macos.capabilities();
    assert!(caps.system_theme_query && caps.system_language_query);
    assert!(!caps.dark_mode);
}
