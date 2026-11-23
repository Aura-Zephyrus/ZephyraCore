//! 针对第一轮变异测试存活体的定点门禁。
//! 断言全部用字面量 / 可观察的副作用计数，不拿被测返回值自证。

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use zephyra_ext::prelude::*;
use zephyra_ext::ExtContextHandle as Handle;

#[derive(Default)]
struct Spy {
    unregisters: Rc<Cell<u32>>,
    hook_registers: Rc<Cell<u32>>,
    frames: Rc<std::cell::RefCell<Vec<FrameDesc>>>,
}

struct SpyImpl(Spy);

impl ExtContextImpl for SpyImpl {
    fn submit_frame(
        &mut self,
        key: Cow<'static, str>,
        desc: FrameDesc,
        valid_until: FrameId,
    ) -> Result<RegisteredTexture, ExtError> {
        self.0.frames.borrow_mut().push(desc);
        Ok(RegisteredTexture { key, valid_until })
    }
    fn unregister_texture(&mut self, _key: &str) -> Result<(), ExtError> {
        self.0.unregisters.set(self.0.unregisters.get() + 1);
        Ok(())
    }
    fn register_hook(
        &mut self,
        _kind: Cow<'static, str>,
        _hook: Box<DrawHook>,
    ) -> Result<(), ExtError> {
        self.0.hook_registers.set(self.0.hook_registers.get() + 1);
        Ok(())
    }
    fn unregister_hook(&mut self, _kind: &str, _window: Option<u64>) -> bool {
        true
    }
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::none()
    }
    fn frame_id(&self) -> FrameId {
        FrameId(1)
    }
    // Deliberately DO NOT override has_texture / register_hook_for_window:
    // their trait defaults are the mutants' targets.
}

fn noop_hook() -> Box<DrawHook> {
    Box::new(|_ctx: &mut dyn HookContext, _rect: Rect, _src: &RenderSource<'_>| {})
}

/// `ExternalTextureHandle::unregister` 必须真的调到后端；替换成 Ok(()) 会漏掉。
#[test]
fn unregister_reaches_the_backend() {
    let unregisters = Rc::new(Cell::new(0));
    let h = Handle::new(Box::new(SpyImpl(Spy {
        unregisters: unregisters.clone(),
        ..Default::default()
    })));
    let tex = h
        .submit_frame("k", FrameDesc::rgba(vec![0; 16], 2, 2, 8), FrameId(9))
        .unwrap();
    assert_eq!(unregisters.get(), 0);
    // unregister(self) 先显式卸载一次，随后 self 的 Drop 再卸载一次（owned=true）。
    tex.unregister().unwrap();
    assert_eq!(
        unregisters.get(),
        2,
        "unregister 必须真正调用后端（显式 + Drop）"
    );
}

/// `has_texture` 默认为 false ⇒ 新建 key 拥有 RAII 卸载权；变异成 true 会让 Drop 不再卸载。
#[test]
fn default_has_texture_false_grants_drop_ownership() {
    let unregisters = Rc::new(Cell::new(0));
    let h = Handle::new(Box::new(SpyImpl(Spy {
        unregisters: unregisters.clone(),
        ..Default::default()
    })));
    let tex = h
        .submit_frame("fresh", FrameDesc::rgba(vec![0; 16], 2, 2, 8), FrameId(9))
        .unwrap();
    drop(tex);
    assert_eq!(
        unregisters.get(),
        1,
        "默认 has_texture=false ⇒ 新 key 在 Drop 时必须卸载"
    );
}

/// `register_hook_for_window` 的默认实现必须转发到 register_hook。
#[test]
fn default_window_hook_registration_forwards_to_register_hook() {
    let registers = Rc::new(Cell::new(0));
    let h = Handle::new(Box::new(SpyImpl(Spy {
        hook_registers: registers.clone(),
        ..Default::default()
    })));
    h.register_hook_for_window(42, "scoped", noop_hook())
        .unwrap();
    assert_eq!(
        registers.get(),
        1,
        "窗口作用域注册必须走默认转发到 register_hook"
    );
}

/// Auto 源的占位帧是 w*h*4 个零字节；算术变异 (+ / /) 会给出不同长度。
#[test]
fn register_texture_auto_source_allocates_w_times_h_times_four() {
    let frames = Rc::new(std::cell::RefCell::new(Vec::new()));
    let h = Handle::new(Box::new(SpyImpl(Spy {
        frames: frames.clone(),
        ..Default::default()
    })));
    let builder = ExternalTextureBuilder::new("auto", (3, 5));
    h.register_texture(builder).unwrap();
    let captured = frames.borrow();
    assert_eq!(captured.len(), 1);
    let planes = captured[0].cpu_planes().expect("Auto 必须合成 CPU 占位帧");
    assert_eq!(planes.plane(0).map(|p| p.len()), Some(60), "3*5*4 = 60");
    assert_eq!(planes.row_pitch[0], 12, "行跨距必须是 width*4 = 3*4 = 12");
}

/// `SyncInput` 的 Debug 必须输出精确字面量，不能被空实现替换。
#[test]
fn sync_input_debug_exact_literals() {
    assert_eq!(format!("{:?}", SyncInput::Auto), "Auto");
    assert_eq!(format!("{:?}", SyncInput::None), "None");
}

// ===== Debug 日志可观察性门禁 =====
// eprintln 的输出在进程内无法被测试框架捕获，因此用一个子进程探针：
// 同一个可执行文件带专用 env 再跑一次，只执行 log_probe_* 并 --nocapture，
// 父测试读取子进程 stderr 断言前缀。

/// 子进程探针：只在 ZEPHYRA_TEST_LOG_PROBE 存在时输出四个标记。
#[test]
fn log_probe_emits_four_prefixed_markers() {
    if std::env::var_os("ZEPHYRA_TEST_LOG_PROBE").is_none() {
        return;
    }
    zephyra_ext::debug::init_from_env();
    zephyra_ext::debug::log_sync("SYNCMARK");
    zephyra_ext::debug::log_texture("TEXMARK");
    zephyra_ext::debug::log_hook("HOOKMARK");
    zephyra_ext::debug::log_fallback("FALLBACKMARK");
}

#[test]
fn debug_logging_functions_are_live() {
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe)
        .arg("log_probe_emits_four_prefixed_markers")
        .arg("--nocapture")
        .env("ZEPHYRA_TEST_LOG_PROBE", "1")
        .env("ZEPHYRA_DEBUG_SYNC", "1")
        .env("ZEPHYRA_DEBUG_TEXTURE", "1")
        .env("ZEPHYRA_DEBUG_HOOK", "1")
        .env("ZEPHYRA_DEBUG_FALLBACK", "1")
        .output()
        .expect("spawn log probe");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("[ZEPHYRA SYNC] SYNCMARK"),
        "log_sync 必须真的输出：{stderr}"
    );
    assert!(
        stderr.contains("[ZEPHYRA TEX] TEXMARK"),
        "log_texture 必须真的输出：{stderr}"
    );
    assert!(
        stderr.contains("[ZEPHYRA HOOK] HOOKMARK"),
        "log_hook 必须真的输出：{stderr}"
    );
    assert!(
        stderr.contains("[ZEPHYRA FALLBACK] FALLBACKMARK"),
        "log_fallback 必须真的输出：{stderr}"
    );
}
