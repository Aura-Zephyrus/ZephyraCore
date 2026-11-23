//! 按名字 / 窗口 id 索引的**每窗口**扩展上下文注册表。
//!
//! # 为什么需要它
//!
//! [`ExtContextHandle`] 是 `!Send + !Sync`（内部 `Rc<RefCell<_>>`），原先应用侧
//! 只能用一条 thread_local 保存**唯一**一份句柄（典型写法是 ViewStage 的
//! `framework_bridge::with_ext`）。多窗口时这就不够了：每个 `HostWindow` 都有自己的
//! `WindowTargets`（各自的纹理池 / Hook 表 / 帧号，`ext_context()` 返回的是该窗口
//! 那份句柄），副窗口（例如 OOBE）必须提交到**自己**的纹理池，否则画面不会更新。
//!
//! 本模块提供一个线程内的 `String -> ExtContextHandle` 映射，key 既可以是窗口 id
//! （`window_id.to_string()`，见 [`register_window_ext_for_id`]）也可以是任意名字
//! （`"oobe"`）。与宿主建窗、`View::on_message` 一样只在同一 UI / 渲染线程使用。
//!
//! 注册表只持有 `ExtContextHandle` 的克隆（内部 `Rc` 计数），不接管资源生命周期；
//! 真正的纹理 / Hook 仍由 [`crate::ExternalTextureHandle`] / [`crate::HookHandle`]
//! 的 RAII 句柄决定何时注销。

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;

use zephyra_render_ext::prelude::{FrameDesc, FrameId};

use crate::ext_context::ExtContextHandle;
use crate::handles::ExternalTextureHandle;
use crate::ExtError;

thread_local! {
    /// 线程内的每窗口扩展上下文表。`ExtContextHandle` 非 Send，不能放进全局 `Mutex`。
    static WINDOW_EXTS: RefCell<HashMap<String, ExtContextHandle>> = RefCell::new(HashMap::new());
}

/// 把 `ext` 登记到 `name`（窗口 id 字符串或任意名字）。
/// 返回同名之前登记的旧句柄（若被替换）。
pub fn register_window_ext(
    name: impl Into<String>,
    ext: ExtContextHandle,
) -> Option<ExtContextHandle> {
    WINDOW_EXTS.with(|table| table.borrow_mut().insert(name.into(), ext))
}

/// 按窗口 id 登记（便利包装：`name = window_id.to_string()`）。
pub fn register_window_ext_for_id(
    window_id: u64,
    ext: ExtContextHandle,
) -> Option<ExtContextHandle> {
    register_window_ext(window_id.to_string(), ext)
}

/// 取回 `name` 对应的句柄克隆（内部 `Rc`，克隆很便宜）。未登记返回 `None`。
pub fn window_ext(name: &str) -> Option<ExtContextHandle> {
    WINDOW_EXTS.with(|table| table.borrow().get(name).cloned())
}

/// 按窗口 id 取回句柄克隆（便利包装）。
pub fn window_ext_for_id(window_id: u64) -> Option<ExtContextHandle> {
    window_ext(&window_id.to_string())
}

/// `name` 是否登记过。
pub fn has_window_ext(name: &str) -> bool {
    WINDOW_EXTS.with(|table| table.borrow().contains_key(name))
}

/// 注销 `name`，返回被移除的句柄。
pub fn unregister_window_ext(name: &str) -> Option<ExtContextHandle> {
    WINDOW_EXTS.with(|table| table.borrow_mut().remove(name))
}

/// 借用 `name` 的句柄执行一段操作（不克隆，直接在表内借用）。
/// 未登记时 `f` 不会被调用，返回 `None`。
pub fn with_window_ext<R>(name: &str, f: impl FnOnce(&ExtContextHandle) -> R) -> Option<R> {
    WINDOW_EXTS.with(|table| table.borrow().get(name).map(f))
}

/// 向 `window_name` 的扩展上下文提交一帧 RGBA8 像素（同 `texture_key` 重复提交即
/// 原地替换，见 [`ExtContextHandle::submit_frame`]）。
///
/// `valid_until` 取 `FrameId(u64::MAX)`（永久有效，靠后续同 key 提交替换）——
/// 适合相机预览 / 视频这类持续推送的纹理。需要精确有效期时改用
/// [`with_window_ext`] + [`ExtContextHandle::submit_frame`] 自行给出 `valid_until`。
///
/// 未登记该窗口时返回 `ExtError::ContextDropped`。
pub fn submit_window_frame_rgba(
    window_name: &str,
    texture_key: impl Into<Cow<'static, str>>,
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    row_pitch: u32,
) -> Result<ExternalTextureHandle, ExtError> {
    with_window_ext(window_name, |ext| {
        ext.submit_frame(
            texture_key,
            FrameDesc::rgba(pixels, width, height, row_pitch),
            FrameId(u64::MAX),
        )
    })
    .unwrap_or(Err(ExtError::ContextDropped))
}

/// 按窗口 id 提交一帧 RGBA8 像素（便利包装）。
pub fn submit_window_frame_rgba_for_id(
    window_id: u64,
    texture_key: impl Into<Cow<'static, str>>,
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    row_pitch: u32,
) -> Result<ExternalTextureHandle, ExtError> {
    submit_window_frame_rgba(
        &window_id.to_string(),
        texture_key,
        pixels,
        width,
        height,
        row_pitch,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use zephyra_render_ext::prelude::{BackendCapabilities, RegisteredTexture};

    // 一个最小 ExtContextImpl 替身，只为拿到 ExtContextHandle 验证注册表。
    struct MockImpl;
    impl crate::ExtContextImpl for MockImpl {
        fn submit_frame(
            &mut self,
            key: Cow<'static, str>,
            _desc: FrameDesc,
            valid_until: FrameId,
        ) -> Result<RegisteredTexture, ExtError> {
            Ok(RegisteredTexture { key, valid_until })
        }
        fn unregister_texture(&mut self, _key: &str) -> Result<(), ExtError> {
            Ok(())
        }
        fn register_hook(
            &mut self,
            _kind: Cow<'static, str>,
            _hook: Box<zephyra_render_ext::prelude::DrawHook>,
        ) -> Result<(), ExtError> {
            Ok(())
        }
        fn unregister_hook(&mut self, _kind: &str, _window: Option<u64>) -> bool {
            false
        }
        fn capabilities(&self) -> BackendCapabilities {
            BackendCapabilities::default()
        }
        fn frame_id(&self) -> FrameId {
            FrameId(1)
        }
    }

    fn handle() -> ExtContextHandle {
        ExtContextHandle::new(Box::new(MockImpl))
    }

    #[test]
    fn register_lookup_replace_unregister() {
        assert!(window_ext("test-register").is_none());
        let first = handle();
        assert!(register_window_ext("test-register", first.clone_handle()).is_none());
        assert!(has_window_ext("test-register"));
        assert!(window_ext("test-register").is_some());
        assert_eq!(with_window_ext("test-register", |_| 42), Some(42));
        assert_eq!(with_window_ext("test-missing", |_| 42), None);

        let second = handle();
        assert!(
            register_window_ext("test-register", second).is_some(),
            "替换应返回旧句柄"
        );
        let removed = unregister_window_ext("test-register");
        assert!(removed.is_some());
        assert!(window_ext("test-register").is_none());
        assert!(!has_window_ext("test-register"));
    }

    #[test]
    fn window_id_helper_uses_string_key() {
        let ext = handle();
        assert!(register_window_ext_for_id(987654321, ext.clone_handle()).is_none());
        assert!(window_ext("987654321").is_some());
        assert!(window_ext_for_id(987654321).is_some());
        assert!(unregister_window_ext("987654321").is_some());
    }

    #[test]
    fn submit_to_missing_window_reports_context_dropped() {
        let result = submit_window_frame_rgba("test-never-registered", "tex", vec![0; 4], 1, 1, 4);
        assert!(matches!(result, Err(ExtError::ContextDropped)));
    }
}
