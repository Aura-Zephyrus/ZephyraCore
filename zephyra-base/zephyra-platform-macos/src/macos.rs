//! macOS 实现的 [`Platform`]。读法与 Windows / Linux 那份逐条对应，判据写在类型上。

use std::sync::OnceLock;

use zephyra_platform::{
    ApplyOutcome, Capabilities, Platform, ThemePreference, WindowChrome, WindowHandle,
};

/// 系统事实探测结果在首访时定下，之后不变。
///
/// # 为什么用 `OnceLock` 而不是 `static MACOS: Macos = ...`
///
/// [`Macos::new`] 要拉子进程（`sw_vers` / `defaults`）—— 那不是 `const` 能做的事。
/// 而每次调用都新建一份等于每次 fork 三个进程；`Box::leak` 则是把泄漏放在一个
/// **会被反复调用**的位置。`OnceLock` 两头都躲开：初始化一次，之后返回同一个引用。
static MACOS: OnceLock<Macos> = OnceLock::new();

/// macOS 平台实现。
#[derive(Debug)]
pub struct Macos {
    /// 深浅色探测结果。`None` = 读不到（**不是**「浅色」）。
    theme: Option<ThemePreference>,
    /// 语言偏好，有序，最偏好的在前。空表 = 读不到。
    languages: Vec<String>,
    /// OS 版本（`sw_vers -productVersion`）。`None` = 读不到。
    version: Option<(u32, u32, u32)>,
}

impl Macos {
    /// 探测一次并缓存全部「启动期的外部事实」。
    ///
    /// 三个探测互相独立、互不依赖：一个失败不该让另两个也返回「读不到」。
    pub fn new() -> Self {
        Self {
            theme: probe_theme(),
            languages: probe_languages(),
            version: probe_version(),
        }
    }

    /// 不做任何探测的实现。给测试与「已知事实由调用方提供」的场合。
    pub fn with_facts(
        theme: Option<ThemePreference>,
        languages: Vec<String>,
        version: Option<(u32, u32, u32)>,
    ) -> Self {
        Self {
            theme,
            languages,
            version,
        }
    }
}

impl Default for Macos {
    fn default() -> Self {
        Self::new()
    }
}

impl Platform for Macos {
    fn name(&self) -> &'static str {
        "macos"
    }

    fn version(&self) -> Option<(u32, u32, u32)> {
        self.version
    }

    fn capabilities(&self) -> Capabilities {
        // 只有「查」是真的；「按请求设置」逐项为 false。理由逐条写在模块文档的表里。
        //
        // ⚠ 这里**不能**因为「AppKit 能改 NSAppearance」就把 `dark_mode` 报 true：
        // 那是进程/视图级的，且需要一个 `NSWindow*` 与 Objective-C 桥，能力层这里
        // 既拿不到也用不上。报 true 而实际什么都没发生，比报 false 难查得多。
        Capabilities {
            dark_mode: false,
            corner_preference: false,
            caption_color: false,
            border_color: false,
            system_theme_query: true,
            system_language_query: true,
        }
    }

    fn system_theme(&self) -> Option<ThemePreference> {
        self.theme
    }

    fn system_languages(&self) -> Vec<String> {
        self.languages.clone()
    }

    fn apply_window_chrome(&self, window: WindowHandle, chrome: WindowChrome) -> ApplyOutcome {
        // 不读 window、不写 window，连句柄都不碰。
        //
        // 为什么不「尽力而为」地猜一个 AppKit 调用：本 crate 没有 `NSWindow*`，
        // `WindowHandle` 在这里只是不透明 usize；更关键的是猜出来的调用**只会返回
        // 「设上了」** —— 一个说谎的 true 比诚实的 false 贵得多。
        //
        // 若将来要支持：走宿主 CSD / AppKit 层（NSAppearance、titleBarStyle、
        // contentView.layer.cornerRadius），再逐项把真实结果回填到这里。
        let _ = (window, chrome);
        ApplyOutcome {
            dark: false,
            corner: false,
            caption_color: false,
            border_color: false,
        }
    }
}

/// 取本机唯一的 [`Macos`] 实例。
///
/// 返回 `&'static`：`OnceLock` 的内容一旦初始化就不再释放，所以内部引用
/// 本身就是 `'static`。`get_or_init` 保证**一定有值**，所以这里没有 `Option`
/// —— 探测失败已经体现在每个字段里（`theme: None` / 空表），而不是让调用点
/// 再判一次「拿到实现了吗」。
pub fn current() -> &'static Macos {
    MACOS.get_or_init(Macos::new)
}

// ── 探测（仅 macOS 拉子进程；解析函数是跨平台的纯函数） ────────────────────

/// OS 版本：`sw_vers -productVersion`，解析 `major.minor.patch`。
///
/// `sw_vers -productVersion` 的输出形如 `14.5.1\n`（只有版本号，没有 `ProductVersion:`
/// 前缀）。命令失败 / 非 macOS 宿主 ⇒ `None`（**不是** `(0,0,0)`）。
fn probe_version() -> Option<(u32, u32, u32)> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse_sw_vers(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// 解析 `sw_vers -productVersion` 的输出。
///
/// 只认开头的 `major[.minor[.build]]`；缺失的段补 0，非数字 ⇒ `None`。
// 非 macOS 宿主上只有测试会调这些解析函数（子进程探测被 cfg 去掉了），
// 编译库的那一遍会误报 dead_code —— 显式放行， macOS 上它们都是真被调用的。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_sw_vers(stdout: &str) -> Option<(u32, u32, u32)> {
    parse_version_prefix(stdout.trim())
}

/// 从一段文本开头取 `major[.minor[.build]]`。
///
/// 只认**开头**的数字，且三段都必须是纯数字 —— 尾部若带 `beta` 之类的修饰语，
/// 那是发布渠道而不是版本号的一部分。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_version_prefix(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.trim().split('.').map(str::trim);
    let major = parse_component(parts.next()?)?;
    let minor = parts.next().map(parse_component).unwrap_or(Some(0))?;
    let build = parts.next().map(parse_component).unwrap_or(Some(0))?;
    Some((major, minor, build))
}

/// 一段版本号：取开头的连续 ASCII 数字，没有则返回 `None`。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_component(text: &str) -> Option<u32> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

/// 深浅色：`defaults read -g AppleInterfaceStyle`。
///
/// 该键在浅色模式下**不存在**（命令会以非 0 退出并打印一句 "does not exist"），
/// 因此「命令失败」⇒ `None`（= 查不到），而不是「浅色」—— 上层据此**不跟随**
/// 系统主题，而不是跟随成浅色。
fn probe_theme() -> Option<ThemePreference> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleInterfaceStyle"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse_defaults_theme(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// 解析 `defaults read -g AppleInterfaceStyle` 的输出。
///
/// `Dark` ⇒ 深色；`Light` ⇒ 浅色（未来 Apple 若显式返回它）；其它 ⇒ `None`。
/// 不把「读不到」猜成浅色：那会让不支持的平台上主题莫名被钉死。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_defaults_theme(stdout: &str) -> Option<ThemePreference> {
    let value = stdout.trim().trim_matches('"').trim();
    if value.eq_ignore_ascii_case("Dark") {
        Some(ThemePreference::Dark)
    } else if value.eq_ignore_ascii_case("Light") {
        Some(ThemePreference::Light)
    } else {
        None
    }
}

/// 语言偏好：`defaults read -g AppleLanguages`，退化到 `LC_ALL` / `LANG`。
///
/// # 为什么 `AppleLanguages` 是最像的那一项
///
/// trait 要求的是「对应 `navigator.languages` 的有序 BCP 47 标签表」。
/// `AppleLanguages` 正是**有序**、按用户偏好排列的语言标签数组（plist），
/// `defaults read -g AppleLanguages` 把它打印成 `(\n "zh-CN",\n "en"\n)` 这种形状。
/// `LANG` 只有一个值，给出的是「兜底语言」而不是「偏好顺序」，所以只作退化。
fn probe_languages() -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleLanguages"])
            .output()
        {
            if out.status.success() {
                let list = parse_apple_languages(&String::from_utf8_lossy(&out.stdout));
                if !list.is_empty() {
                    return list;
                }
            }
        }
    }

    for key in ["LC_ALL", "LANG"] {
        let Ok(raw) = std::env::var(key) else {
            continue;
        };
        let list: Vec<String> = raw.split(':').filter_map(normalize_locale).collect();
        if !list.is_empty() {
            return list;
        }
    }
    Vec::new()
}

/// 解析 `defaults read -g AppleLanguages` 的 plist 数组文本，**保持顺序**。
///
/// 兼容两种排版：
///
/// - 多行：`(\n    "zh-CN",\n    "en"\n)`
/// - 单行：`(en, "zh-CN")`
///
/// 做法：取第一个 `(` 到最后一个 `)` 之间的内容，按逗号切分，逐项剥掉引号与
/// 空白，再交给 [`normalize_locale`] 变成 BCP 47 风格。空条目（如尾随逗号产生
/// 的那一项）会被丢掉。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_apple_languages(stdout: &str) -> Vec<String> {
    let Some(open) = stdout.find('(') else {
        return Vec::new();
    };
    let rest = &stdout[open + 1..];
    let Some(close) = rest.rfind(')') else {
        return Vec::new();
    };
    rest[..close]
        .split(',')
        .filter_map(|part| {
            let mut tag = part.trim();
            if tag.len() >= 2
                && ((tag.starts_with('"') && tag.ends_with('"'))
                    || (tag.starts_with('\'') && tag.ends_with('\'')))
            {
                tag = tag[1..tag.len() - 1].trim();
            }
            normalize_locale(tag)
        })
        .collect()
}

/// `zh_CN.UTF-8` → `zh-CN`；去掉 `@modifier`；`C` / `POSIX` 返回 `None`。
///
/// `C` / `POSIX` 不是语言，是「没设置」。报成 `zh` 之类会让上层以为界面该钉在
/// 某门上 —— 空表才表示「读不到」，上层据此回落默认语言。
pub fn normalize_locale(tag: &str) -> Option<String> {
    let tag = tag.trim();
    if tag.is_empty() {
        return None;
    }
    let base = tag.split(['.', '@']).next().unwrap_or(tag).trim();
    if base.is_empty() || base == "C" || base == "POSIX" {
        return None;
    }
    Some(base.replace('_', "-"))
}
