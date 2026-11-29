use super::*;

fn test_root(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("zephyra-app-config-{}-{name}", std::process::id()))
}

#[test]
fn reads_frameless_setting_from_project_root() {
    let root = test_root("frameless");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(CONFIG_FILE), r#"{"window":{"frameless":true}}"#).unwrap();

    let config = load_from_project_root(&root).unwrap();

    assert!(config.window.frameless);
    // 未写 transparent 时按 serde default 落为 false —— 主窗口透明与否也必须
    // 有「文件没写就是不透明」的确定性，不能悬在 Option 里。
    assert!(!config.window.transparent);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reads_transparent_setting_from_project_root() {
    let root = test_root("transparent");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(CONFIG_FILE), r#"{"window":{"transparent":true}}"#).unwrap();

    let config = load_from_project_root(&root).unwrap();

    assert!(config.window.transparent);
    std::fs::remove_dir_all(root).unwrap();
}

/// 显式给定 per-window 选项时覆盖主窗口配置 —— 「不同窗口不同定义」的语义门禁。
#[test]
fn window_opts_override_the_main_window_default() {
    let mut config = AppConfig::default();
    config.window.transparent = true;

    let follow = WindowOpts::default();
    assert!(follow.resolve_transparent(&config));

    let explicit = WindowOpts {
        transparent: Some(false),
        ..Default::default()
    };
    assert!(!explicit.resolve_transparent(&config));
}

/// `windows.<name>` 只写它要改的字段，其余继承 `window` 节。
#[test]
fn named_profile_inherits_unspecified_fields() {
    let root = test_root("profile-inherit");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join(CONFIG_FILE),
        r#"{
            "window": { "frameless": true, "transparent": false },
            "windows": { "inspector": { "title": "Inspector", "width": 420, "height": 600 } }
        }"#,
    )
    .unwrap();

    let config = load_from_project_root(&root).unwrap();
    let opts = WindowOpts::named(&config, "inspector");

    assert_eq!(opts.title.as_deref(), Some("Inspector"));
    assert_eq!(opts.size, Some((420, 600)));
    // 没写的字段继承主窗口节。
    assert!(opts.resolve_frameless(&config));
    assert!(!opts.resolve_transparent(&config));
    assert!(
        opts.resolve_resizable(&config),
        "未写 resizable ⇒ 默认可调整"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// 命名定义里显式写的字段优先于 `window` 节。
#[test]
fn named_profile_overrides_main_window_fields() {
    let root = test_root("profile-override");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join(CONFIG_FILE),
        r#"{
            "window": { "frameless": false, "transparent": false },
            "windows": { "hud": { "frameless": true, "transparent": true, "always_on_top": true, "tool_window": true } }
        }"#,
    )
    .unwrap();

    let config = load_from_project_root(&root).unwrap();
    let opts = WindowOpts::named(&config, "hud");

    assert!(opts.resolve_frameless(&config));
    assert!(opts.resolve_transparent(&config));
    assert!(opts.resolve_always_on_top(&config));
    assert!(opts.resolve_tool_window(&config));
    std::fs::remove_dir_all(root).unwrap();
}

/// 未知名字回退到主窗口节，但保留名字（让拼错在日志里看得见）。
#[test]
fn unknown_named_profile_falls_back_to_main_window() {
    let mut config = AppConfig::default();
    config.window.frameless = true;

    let opts = WindowOpts::named(&config, "typo");

    assert_eq!(opts.name.as_deref(), Some("typo"));
    assert!(opts.resolve_frameless(&config));
}

/// `WindowOpts::main` 与 `WindowOpts::default()` 对同一份配置给出同样的结果。
#[test]
fn main_opts_match_default_resolution() {
    let mut config = AppConfig::default();
    config.window.frameless = true;
    config.window.transparent = false;

    let main = WindowOpts::main(&config);
    let default = WindowOpts::default();

    assert_eq!(
        main.resolve_frameless(&config),
        default.resolve_frameless(&config)
    );
    assert_eq!(
        main.resolve_transparent(&config),
        default.resolve_transparent(&config)
    );
}

/// 透明必然无边框：这是三个后端共用的判据，不能只在某一层做。
#[test]
fn transparent_implies_frameless() {
    let config = AppConfig::default();
    let opts = WindowOpts {
        transparent: Some(true),
        frameless: Some(false),
        ..Default::default()
    };

    assert!(opts.resolve_frameless(&config));
}

#[test]
fn missing_file_uses_default_window_settings() {
    let root = test_root("missing");
    std::fs::create_dir_all(&root).unwrap();

    let config = load_from_project_root(&root).unwrap();

    assert!(!config.window.frameless);
    assert!(!config.window.transparent);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn malformed_json_is_reported() {
    let root = test_root("invalid");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(CONFIG_FILE), r#"{"window":{"frameless":"yes"}}"#).unwrap();

    let error = load_from_project_root(&root).unwrap_err();

    assert!(error.contains(CONFIG_FILE));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn uses_embedded_config_when_built_with_one() {
    let Some((contents, source)) = EMBEDDED_CONFIG else {
        return;
    };
    let expected = parse_config(contents, source).unwrap();

    assert_eq!(load_from_current_dir(), expected);
}

#[test]
fn frameless_env_override_forces_both_directions_and_ignores_other_values() {
    let mut config = AppConfig::default();
    assert!(!config.window.frameless);

    apply_frameless_override(&mut config, Some("1"));
    assert!(config.window.frameless);

    apply_frameless_override(&mut config, Some("0"));
    assert!(!config.window.frameless);

    // Other values (and absence) leave the setting untouched.
    config.window.frameless = true;
    apply_frameless_override(&mut config, Some("yes"));
    assert!(config.window.frameless);
    apply_frameless_override(&mut config, None);
    assert!(config.window.frameless);
}

#[test]
fn transparent_env_override_forces_both_directions_and_ignores_other_values() {
    let mut config = AppConfig::default();

    apply_transparent_override(&mut config, Some("1"));
    assert!(config.window.transparent);

    apply_transparent_override(&mut config, Some("0"));
    assert!(!config.window.transparent);

    // Other values (and absence) leave the setting untouched.
    config.window.transparent = true;
    apply_transparent_override(&mut config, Some("yes"));
    assert!(config.window.transparent);
    apply_transparent_override(&mut config, None);
    assert!(config.window.transparent);
}
// Pending tests to add after round 1 of zephyra-app-config mutation run.
// Append to zephyra-base/zephyra-app-config/src/tests.rs

/// `resolve_title`：显式标题优先，未设置时回落到调用方给的 fallback。
/// 这同时钉住两个 mutant：返回 ""、返回 "xyzzy"。
#[test]
fn resolve_title_prefers_explicit_and_falls_back_to_literal() {
    let explicit = WindowOpts {
        title: Some("Inspector".into()),
        ..Default::default()
    };
    assert_eq!(explicit.resolve_title("Main"), "Inspector");

    let inherited = WindowOpts::default();
    assert_eq!(inherited.resolve_title("Main"), "Main");
    assert_eq!(inherited.resolve_title(""), "");
}

/// 布尔 resolve_* 的 false 路径：round 1 的 `with true` mutant 只能靠这些杀。
#[test]
fn resolve_bool_false_paths_are_preserved() {
    let config = AppConfig::default();
    let opts = WindowOpts {
        resizable: Some(false),
        always_on_top: Some(false),
        tool_window: Some(false),
        frameless: Some(false),
        transparent: Some(false),
        ..Default::default()
    };
    assert!(!opts.resolve_resizable(&config));
    assert!(!opts.resolve_always_on_top(&config));
    assert!(!opts.resolve_tool_window(&config));
    assert!(!opts.resolve_frameless(&config));
    assert!(!opts.resolve_transparent(&config));
}

/// `WindowOpts::main` 必须逐字段复制主窗口节：删掉 size 的 match arm 或把整个
/// 函数替换成 Default 都会被这里抓住。
#[test]
fn main_opts_copies_every_main_window_field() {
    let mut config = AppConfig::default();
    config.window.title = Some("Main".into());
    config.window.width = Some(1024);
    config.window.height = Some(768);
    config.window.transparent = true;
    config.window.frameless = true;
    config.window.resizable = Some(false);
    config.window.always_on_top = Some(true);
    config.window.tool_window = Some(true);

    let main = WindowOpts::main(&config);
    assert_eq!(main.name, None);
    assert_eq!(main.title.as_deref(), Some("Main"));
    assert_eq!(main.size, Some((1024, 768)));
    assert_eq!(main.transparent, Some(true));
    assert_eq!(main.frameless, Some(true));
    assert_eq!(main.resizable, Some(false));
    assert_eq!(main.always_on_top, Some(true));
    assert_eq!(main.tool_window, Some(true));
}

/// `named` 的名字要保留（已有测试覆盖），但 size 只在宽高**都**有时才合成。
#[test]
fn named_profile_size_requires_both_width_and_height() {
    let mut config = AppConfig::default();
    config.window.width = Some(800);
    config.window.height = Some(600);
    let opts = WindowOpts::named(&config, "missing");
    assert_eq!(opts.size, Some((800, 600)));

    config.window.height = None;
    let opts = WindowOpts::named(&config, "missing");
    assert_eq!(opts.size, None);
}

/// `resolve_frameless` 的完整真值表：透明必须蕴含无边框，`||` 改 `&&` 时
/// (transparent=true, frameless=false) 一行必然失败。
#[test]
fn resolve_frameless_full_truth_table() {
    let config = AppConfig::default();
    for (transparent, frameless, expected) in [
        (false, false, false),
        (false, true, true),
        (true, false, true),
        (true, true, true),
    ] {
        let opts = WindowOpts {
            transparent: Some(transparent),
            frameless: Some(frameless),
            ..Default::default()
        };
        assert_eq!(
            opts.resolve_frameless(&config),
            expected,
            "transparent={transparent} frameless={frameless}"
        );
    }
}

/// 主窗口节里写错的 JSON 必须报错，不能被静默当成默认值。
#[test]
fn invalid_json_in_explicit_root_never_becomes_default() {
    let root = test_root("invalid-never-default");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(CONFIG_FILE), "{not json").unwrap();
    let err = load_from_project_root(&root).unwrap_err();
    assert!(err.contains(CONFIG_FILE), "错误信息必须带来源文件名：{err}");
    std::fs::remove_dir_all(root).unwrap();
}

/// `error.kind() == NotFound` 守卫：只有"文件不存在"才回落默认；其他读失败必须报错。
/// 把 ZephyraUI.json 建成目录即可稳定触发非 NotFound 的读取错误。
#[test]
fn unreadable_config_file_is_an_error_not_a_default() {
    let root = test_root("unreadable");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir(root.join(CONFIG_FILE)).unwrap();
    let err = load_from_project_root(&root).unwrap_err();
    assert!(err.contains(CONFIG_FILE), "错误信息必须带来源：{err}");
    std::fs::remove_dir_all(root).unwrap();
}

/// `load_from_current_dir` 应用运行期 env 覆盖；把它替换成 `Default::default()`
/// 会让 ZEPHYRA_FRAMELESS=1 失效。用进程内互斥锁避免与其他测试争用全局 env。
#[test]
fn load_from_current_dir_applies_frameless_env_override() {
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ENV_LOCK.lock().unwrap();
    let previous = std::env::var_os("ZEPHYRA_FRAMELESS");
    std::env::set_var("ZEPHYRA_FRAMELESS", "1");
    let config = load_from_current_dir();
    match previous {
        Some(v) => std::env::set_var("ZEPHYRA_FRAMELESS", v),
        None => std::env::remove_var("ZEPHYRA_FRAMELESS"),
    }
    assert!(config.window.frameless, "env 覆盖必须生效");
}

// ---- WP1-CONFIG: `parallel` section ----

/// Existing projects have no `parallel` section. It must deserialize to the
/// built-in default (off), never to an on-state — otherwise an old project
/// silently gains a thread pool on upgrade.
#[test]
fn config_without_parallel_section_is_disabled() {
    let root = test_root("parallel-absent");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(CONFIG_FILE), r#"{"window":{"frameless":true}}"#).unwrap();

    let config = load_from_project_root(&root).unwrap();

    assert!(
        !config.parallel.enabled,
        "old projects must stay serial when the section is absent"
    );
    assert_eq!(config.parallel.workers, None);
    assert_eq!(config.parallel.min_nodes, 64);
    std::fs::remove_dir_all(root).unwrap();
}

/// Explicit values are read field-for-field; a partially written section
/// inherits the remaining defaults via `#[serde(default)]`.
#[test]
fn parallel_section_reads_and_inherits_fields() {
    let root = test_root("parallel-fields");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join(CONFIG_FILE),
        r#"{"parallel":{"enabled":true,"workers":3}}"#,
    )
    .unwrap();

    let config = load_from_project_root(&root).unwrap();

    assert!(config.parallel.enabled);
    assert_eq!(config.parallel.workers, Some(3));
    assert_eq!(config.parallel.min_nodes, 64, "missing field ⇒ default");
    std::fs::remove_dir_all(root).unwrap();
}

/// Base → core conversion: every field maps through unchanged, including the
/// `None` worker count (the core resolves it lazily).
#[test]
fn parallel_conversion_maps_every_field() {
    let config = ParallelConfig {
        enabled: true,
        workers: Some(7),
        min_nodes: 128,
    };
    let options = config.to_core();
    assert!(options.enabled);
    assert_eq!(options.workers, Some(7));
    assert_eq!(options.min_nodes, 128);

    let defaulted = ParallelConfig::default().to_core();
    assert!(!defaulted.enabled);
    assert_eq!(defaulted.workers, None);
    assert_eq!(defaulted.min_nodes, 64);
}

/// The pure override helper mirrors `apply_frameless_override`: 1/0 force the
/// value, everything else (and absence) leaves it alone.
#[cfg(debug_assertions)]
#[test]
fn parallel_env_override_forces_both_directions_and_ignores_other_values() {
    let mut options = zephyra_core::parallel::ParallelOptions::default();

    apply_parallel_override(&mut options, Some("1"));
    assert!(options.enabled);
    apply_parallel_override(&mut options, Some("0"));
    assert!(!options.enabled);

    options.enabled = true;
    apply_parallel_override(&mut options, Some("yes"));
    assert!(options.enabled);
    apply_parallel_override(&mut options, None);
    assert!(options.enabled);
}

/// `to_core` itself reads the env in debug builds. Guarded by a mutex because
/// `std::env` is process-global and the harness runs tests in parallel.
#[cfg(debug_assertions)]
#[test]
fn parallel_env_override_is_applied_by_to_core() {
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ENV_LOCK.lock().unwrap();
    let previous = std::env::var_os("ZEPHYRA_PARALLEL");

    let config = ParallelConfig {
        enabled: false,
        workers: None,
        min_nodes: 64,
    };
    std::env::set_var("ZEPHYRA_PARALLEL", "1");
    assert!(
        config.to_core().enabled,
        "ZEPHYRA_PARALLEL=1 must win over config"
    );

    std::env::set_var("ZEPHYRA_PARALLEL", "0");
    let on = ParallelConfig {
        enabled: true,
        ..Default::default()
    };
    assert!(
        !on.to_core().enabled,
        "ZEPHYRA_PARALLEL=0 must win over config"
    );

    match previous {
        Some(v) => std::env::set_var("ZEPHYRA_PARALLEL", v),
        None => std::env::remove_var("ZEPHYRA_PARALLEL"),
    }
}
