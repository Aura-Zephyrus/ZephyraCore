//! WP3-CORE：两阶段并行帧管线的字节等价性、计数器与硬门测试。
//!
//! 每个 parity 用例都同时打开 [`RenderFrame::set_debug_paint_oracle`]，因此断言的
//! 不只是「并行结果等于某个参照物」，而是每一帧都在 `frame()` 内部与一次全新的
//! 全量串行重绘逐字节比较过。

use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};

use zephyra_core::context::Context;
use zephyra_core::core::Color;
use zephyra_core::element::Element;
use zephyra_core::frame::{FrameOutcome, ParallelFault, RenderFrame};
use zephyra_core::id::{ElementKey, NodeTag};
use zephyra_core::parallel::{ParallelOptions, ParallelRuntime};
use zephyra_core::property::PropertyValue;
use zephyra_core::props;
use zephyra_core::text::NullEngine;
use zephyra_core::theme::Theme;

fn options() -> ParallelOptions {
    ParallelOptions {
        enabled: true,
        workers: Some(4),
        min_nodes: 1,
    }
}

fn chip(key: &'static str, color: Color) -> Element {
    Element::new(NodeTag::Box)
        .with_key(key)
        .with(&props::WIDTH, PropertyValue::float(48.0))
        .with(&props::HEIGHT, PropertyValue::float(24.0))
        .with(&props::BACKGROUND, PropertyValue::color(color))
}

fn page(children: Vec<Element>, color: Color) -> Element {
    Element::new(NodeTag::Box)
        .with_key("root")
        .with(&props::BACKGROUND, PropertyValue::color(color))
        .with(&props::PADDING, PropertyValue::float(12.0))
        .with_children(children)
}

/// 动态 PATH_DATA 节点：三角形汤走共享的覆盖率预烘焙出口。
fn dynamic_path(key: &'static str, color: Color) -> Element {
    use zephyra_core::core::Point;
    use zephyra_core::paint::{DynamicPath, Vertex};

    let vertices: Vec<Vertex> = vec![
        Vertex {
            position: Point::new(2.0, 2.0),
            uv: Point::ZERO,
        },
        Vertex {
            position: Point::new(18.0, 3.0),
            uv: Point::ZERO,
        },
        Vertex {
            position: Point::new(9.0, 15.0),
            uv: Point::ZERO,
        },
    ];
    Element::new(NodeTag::Box)
        .with_key(key)
        .with(&props::WIDTH, PropertyValue::float(24.0))
        .with(&props::HEIGHT, PropertyValue::float(20.0))
        .with(&props::ICON_COLOR, PropertyValue::color(color))
        .with(
            &props::PATH_DATA,
            PropertyValue::custom(DynamicPath::new(vertices)),
        )
}

/// 把一次 outcome 变成拥有的列表副本，方便跨帧比较。
fn list_of(outcome: FrameOutcome<'_>) -> Option<zephyra_core::paint::DisplayList> {
    match outcome {
        FrameOutcome::Updated { list, .. } => Some(list.clone()),
        FrameOutcome::Unchanged => None,
    }
}

/// 主题 / hover / 翻页 / 脏子节点整条序列的并行-串行字节等价。
#[test]
fn parity_theme_hover_flip_dirty_children_page_flip() {
    let dark = Theme::dark();
    let light = Theme::light();
    let dark_ctx = Context::new(&dark);
    let light_ctx = Context::new(&light);
    let key = ElementKey::from("chip-a");

    let mut parallel = RenderFrame::new();
    parallel.set_parallel(options());
    parallel.set_debug_paint_oracle(true);

    let mut serial = RenderFrame::new();

    let frames = [
        (
            page(
                vec![chip("chip-a", Color::rgb(0.8, 0.2, 0.2))],
                Color::rgb(0.1, 0.1, 0.1),
            ),
            false,
        ),
        // 主题色变化（整树 background 换色）。
        (
            page(
                vec![chip("chip-a", Color::rgb(0.2, 0.8, 0.2))],
                Color::rgb(0.12, 0.12, 0.12),
            ),
            false,
        ),
        // hover：只翻分类名，不改几何。
        (
            page(
                vec![chip("chip-a", Color::rgb(0.2, 0.8, 0.2))],
                Color::rgb(0.12, 0.12, 0.12),
            ),
            true,
        ),
        // 翻页：结构变化（多一个子节点）。
        (
            page(
                vec![
                    chip("chip-a", Color::rgb(0.2, 0.8, 0.2)),
                    chip("chip-b", Color::rgb(0.2, 0.2, 0.8)),
                ],
                Color::rgb(0.12, 0.12, 0.12),
            ),
            true,
        ),
        // 脏子节点 + 换主题。
        (
            page(
                vec![
                    chip("chip-a", Color::rgb(0.9, 0.7, 0.1)),
                    chip("chip-b", Color::rgb(0.2, 0.2, 0.8)),
                ],
                Color::rgb(0.2, 0.2, 0.2),
            ),
            false,
        ),
    ];

    for (index, (element, hover)) in frames.iter().enumerate() {
        if *hover {
            parallel.set_hovered(Some(key.clone()));
            serial.set_hovered(Some(key.clone()));
        } else {
            parallel.set_hovered(None);
            serial.set_hovered(None);
        }
        let ctx = if index == 4 { light_ctx } else { dark_ctx };
        let p = list_of(parallel.frame(element, ctx, (400.0, 300.0)))
            .unwrap_or_else(|| panic!("第 {index} 帧并行路径意外 Unchanged"));
        let s = list_of(serial.frame(element, ctx, (400.0, 300.0)))
            .unwrap_or_else(|| panic!("第 {index} 帧串行参照意外 Unchanged"));
        assert_eq!(p, s, "第 {index} 帧并行列表与串行列表不同");
        assert_eq!(p.len(), s.len());
    }

    assert_eq!(parallel.counters().frames_parallel, frames.len() as u64);
    assert_eq!(parallel.counters().frames_serial, 0);
}

/// 文本 + 图标 + 裁剪 + 透明度的组合也要字节等价。
#[test]
fn parity_text_icon_clip_and_opacity() {
    let theme = Theme::dark();
    let engine = RefCell::new(NullEngine { char_width: 0.5 });
    let ctx = Context::with_engine(&theme, &engine).with_icons(zephyra_core::icon::builtin());

    let tree = || {
        Element::new(NodeTag::Box)
            .with_key("root")
            .with(
                &props::BACKGROUND,
                PropertyValue::color(Color::rgba(0.2, 0.3, 0.4, 0.5)),
            )
            .with(&props::PADDING, PropertyValue::float(8.0))
            .with(&props::CLIP_RECT, PropertyValue::float(4.0))
            .with_children([
                Element::new(NodeTag::Text)
                    .with_key("text")
                    .with(&props::TEXT, PropertyValue::static_str("Hello parallel"))
                    .with(&props::WIDTH, PropertyValue::float(120.0))
                    .with(&props::HEIGHT, PropertyValue::float(20.0)),
                Element::new(NodeTag::Box)
                    .with_key("icon")
                    .with(&props::ICON_NAME, PropertyValue::static_str("gear"))
                    .with(&props::WIDTH, PropertyValue::float(32.0))
                    .with(&props::HEIGHT, PropertyValue::float(32.0)),
            ])
    };

    let mut parallel = RenderFrame::new();
    parallel.set_parallel(options());
    parallel.set_debug_paint_oracle(true);
    let mut serial = RenderFrame::new();

    let p = list_of(parallel.frame(&tree(), ctx, (400.0, 300.0))).expect("updated");
    let s = list_of(serial.frame(&tree(), ctx, (400.0, 300.0))).expect("updated");
    assert_eq!(p, s);
    assert!(p
        .iter()
        .any(|i| matches!(i.command, zephyra_core::paint::Command::Text { .. })));
    assert!(p
        .iter()
        .any(|i| matches!(i.command, zephyra_core::paint::Command::Path { .. })));
}

/// tooltip 浮层与主树共用一趟图集收敛，不能出现 uv 跨 revision 串位。
#[test]
fn parity_with_tooltip_overlay() {
    use std::time::Duration;
    use zephyra_core::property::PropertyKey;
    use zephyra_core::tooltip::TOOLTIP_PROPERTY_NAME;

    static APP_TOOLTIP: PropertyKey =
        PropertyKey::new(TOOLTIP_PROPERTY_NAME, PropertyValue::static_str(""));

    let theme = Theme::dark();
    let engine = RefCell::new(NullEngine { char_width: 0.5 });
    let ctx = Context::with_engine(&theme, &engine);

    let tree = || {
        Element::new(NodeTag::Box)
            .with_key("root")
            .with(&props::PADDING, PropertyValue::float(8.0))
            .with_children([Element::new(NodeTag::Box)
                .with_key("btn")
                .with(&APP_TOOLTIP, PropertyValue::static_str("tip"))
                .with(&props::WIDTH, PropertyValue::float(40.0))
                .with(&props::HEIGHT, PropertyValue::float(20.0))])
    };

    let mut parallel = RenderFrame::new();
    parallel.set_parallel(options());
    parallel.set_debug_paint_oracle(true);
    parallel.set_tooltip_delay(Duration::ZERO);
    parallel.set_hovered(Some(ElementKey::from("btn")));
    let mut serial = RenderFrame::new();
    serial.set_tooltip_delay(Duration::ZERO);
    serial.set_hovered(Some(ElementKey::from("btn")));

    let p = list_of(parallel.frame(&tree(), ctx, (400.0, 300.0))).expect("updated");
    let s = list_of(serial.frame(&tree(), ctx, (400.0, 300.0))).expect("updated");
    assert_eq!(p, s);
    assert!(parallel.tooltip_visible());
}

/// 并行开启时，`Unchanged` 的语义与串行完全一致。
#[test]
fn unchanged_semantics_with_parallel_enabled() {
    let theme = Theme::dark();
    let ctx = Context::new(&theme);
    let el = page(
        vec![chip("a", Color::rgb(0.9, 0.2, 0.2))],
        Color::rgb(0.1, 0.1, 0.1),
    );
    let mut frame = RenderFrame::new();
    frame.set_parallel(options());
    frame.set_debug_paint_oracle(true);

    assert!(list_of(frame.frame(&el, ctx, (400.0, 300.0))).is_some());
    let before = frame.list().clone();
    match frame.frame(&el, ctx, (400.0, 300.0)) {
        FrameOutcome::Unchanged => {}
        FrameOutcome::Updated { .. } => panic!("并行路径的稳态帧应当 Unchanged"),
    }
    assert_eq!(frame.list(), &before, "Unchanged 不得改动上一帧的列表");
    let c = frame.counters();
    assert_eq!(c.frames_total, 2);
    assert_eq!(c.frames_updated, 1);
    assert_eq!(c.frames_unchanged, 1);
    assert_eq!(c.paint_skips, 1);
    assert_eq!(c.frames_parallel, 1);
}

/// 计数器：启用并行计入 `frames_parallel`，关闭时计入 `frames_serial`，比例正确。
#[test]
fn counters_parallel_serial_and_ratio() {
    let theme = Theme::dark();
    let ctx = Context::new(&theme);
    let el = chip("a", Color::rgb(0.3, 0.4, 0.5));

    let mut parallel = RenderFrame::new();
    parallel.set_parallel(options());
    assert!(parallel.frame(&el, ctx, (200.0, 100.0)).matches_updated());
    assert_eq!(parallel.counters().frames_parallel, 1);
    assert_eq!(parallel.counters().frames_serial, 0);
    assert_eq!(parallel.counters().frames_total, 1);
    assert!((parallel.parallel_ratio() - 1.0).abs() < f64::EPSILON);
    assert_eq!(parallel.parallel_workers(), 4);
    assert!(parallel.parallel_enabled());
    assert_eq!(parallel.parallel_options().workers, Some(4));

    let mut serial = RenderFrame::new();
    serial.set_parallel(ParallelOptions::default());
    assert!(!serial.parallel_enabled());
    assert!(serial.frame(&el, ctx, (200.0, 100.0)).matches_updated());
    assert_eq!(serial.counters().frames_serial, 1);
    assert_eq!(serial.counters().frames_parallel, 0);
    assert_eq!(serial.parallel_ratio(), 0.0);
}

/// 工作量低于 `min_nodes` 时整段串行展开，并与串行参照逐字节一致。
#[test]
fn below_min_nodes_uses_serial_expansion() {
    let theme = Theme::dark();
    let ctx = Context::new(&theme);
    let el = chip("a", Color::rgb(0.3, 0.6, 0.1));

    let mut reference = RenderFrame::new();
    let expected = list_of(reference.frame(&el, ctx, (200.0, 100.0))).expect("updated");

    let mut frame = RenderFrame::new();
    frame.set_parallel(ParallelOptions {
        enabled: true,
        workers: Some(4),
        min_nodes: 1000,
    });
    frame.set_debug_paint_oracle(true);
    assert!(frame.parallel_runtime().is_some());
    let actual = list_of(frame.frame(&el, ctx, (200.0, 100.0))).expect("updated");
    assert_eq!(actual, expected);
    assert_eq!(frame.counters().frames_serial, 1);
    assert_eq!(frame.counters().frames_parallel, 0);
}

/// 宿主侧顶点展开接缝：复用同一个运行时，oracle 也会覆盖这条路径。
#[test]
fn vertex_expander_seam_reuses_runtime_and_is_oracle_checked() {
    use zephyra_core::frame::ParallelVertexExpander;

    #[derive(Default)]
    struct CountingExpander {
        parallel_calls: std::cell::Cell<usize>,
        serial_calls: std::cell::Cell<usize>,
    }

    impl ParallelVertexExpander for CountingExpander {
        type Batch = Vec<u32>;

        fn expand_serial(
            &self,
            list: &zephyra_core::paint::DisplayList,
            _size: (u32, u32),
            _translate: zephyra_core::core::Point,
        ) -> Self::Batch {
            self.serial_calls.set(self.serial_calls.get() + 1);
            (0..list.len() as u32).collect()
        }

        fn expand_parallel(
            &self,
            list: &zephyra_core::paint::DisplayList,
            _size: (u32, u32),
            _translate: zephyra_core::core::Point,
            _runtime: &zephyra_core::parallel::ParallelRuntime,
        ) -> Self::Batch {
            self.parallel_calls.set(self.parallel_calls.get() + 1);
            (0..list.len() as u32).collect()
        }
    }

    let theme = Theme::dark();
    let ctx = Context::new(&theme);
    let el = chip("a", Color::rgb(0.4, 0.5, 0.6));
    let expander = CountingExpander::default();

    let mut frame = RenderFrame::new();
    frame.set_parallel(options());
    frame.set_debug_paint_oracle(true);
    let _ = frame.frame(&el, ctx, (200.0, 100.0));

    let batch = frame
        .expand_vertices_parallel(&expander, (200, 100), zephyra_core::core::Point::ZERO)
        .expect("并行运行时存在");
    assert_eq!(batch.len(), frame.list().len());
    assert_eq!(expander.parallel_calls.get(), 1);
    assert_eq!(expander.serial_calls.get(), 1, "oracle 应调用一次串行对照");
}

/// worker panic 后整段串行重算，结果与串行参照一致，并记录 fallback。
#[test]
fn worker_panic_falls_back_to_serial() {
    let theme = Theme::dark();
    let ctx = Context::new(&theme);
    let el = page(
        vec![chip("a", Color::rgb(0.5, 0.1, 0.9))],
        Color::rgb(0.1, 0.1, 0.1),
    );

    let mut reference = RenderFrame::new();
    let expected = list_of(reference.frame(&el, ctx, (400.0, 300.0))).expect("updated");

    let mut frame = RenderFrame::new();
    frame.set_parallel(options());
    frame.set_debug_parallel_fault(ParallelFault::PanicOnce { task: 0 });
    let actual = list_of(frame.frame(&el, ctx, (400.0, 300.0))).expect("fallback 仍须产出列表");
    assert_eq!(
        actual, expected,
        "串行回退必须产出与串行路径逐字节相同的列表"
    );
    let report = frame.parallel_report().expect("并行运行时存在");
    assert!(report.serial_fallbacks >= 1, "panic 必须记入串行回退");
    assert!(!report.panics.is_empty(), "panic 必须被记录");
    assert_eq!(frame.counters().frames_parallel, 0, "回退帧不算并行帧");
    assert_eq!(frame.counters().frames_serial, 1);

    // 故障是一次性的，下一次真正更新的帧必须恢复并行。
    frame.set_debug_parallel_fault(ParallelFault::None);
    let changed = page(
        vec![chip("a", Color::rgb(0.1, 0.9, 0.3))],
        Color::rgb(0.1, 0.1, 0.1),
    );
    assert!(list_of(frame.frame(&changed, ctx, (400.0, 300.0))).is_some());
    assert_eq!(frame.counters().frames_parallel, 1);
    assert_eq!(frame.counters().frames_serial, 1);
}

/// oracle 是硬门：被改坏的并行片段必须触发 panic，而不是悄悄提交。
#[test]
fn oracle_catches_corrupted_parallel_fragment() {
    let theme = Theme::dark();
    let ctx = Context::new(&theme);
    let el = page(
        vec![chip("a", Color::rgb(0.5, 0.1, 0.9))],
        Color::rgb(0.1, 0.1, 0.1),
    );

    let mut frame = RenderFrame::new();
    frame.set_parallel(options());
    frame.set_debug_paint_oracle(true);
    frame.set_debug_parallel_fault(ParallelFault::CorruptOnce { task: 0 });

    let result = catch_unwind(AssertUnwindSafe(|| {
        let _ = frame.frame(&el, ctx, (400.0, 300.0));
    }));
    assert!(result.is_err(), "oracle 必须在字节不等时 panic");
}

/// 动态 PATH_DATA：串行预烘焙成多条覆盖率分组路径，并行必须逐字节一致。
///
/// 回归 CORE DEFECT P0-A：并行管线曾只发一条未烘焙的 `Command::Path`，
/// 在 `debug_paint_oracle` 默认关闭时静默分歧。这里显式打开 oracle，
/// 并断言并行帧与全新串行重绘逐字节相等、且预烘焙确实产生多条路径命令。
#[test]
fn parity_dynamic_path_data_prebaked_coverage() {
    let theme = Theme::dark();
    let ctx = Context::new(&theme);
    let tree = || {
        page(
            vec![dynamic_path("arc", Color::rgb(0.2, 0.7, 0.9))],
            Color::rgb(0.1, 0.1, 0.12),
        )
    };

    let mut parallel = RenderFrame::new();
    parallel.set_parallel(options());
    parallel.set_debug_paint_oracle(true);
    let mut serial = RenderFrame::new();

    let p = list_of(parallel.frame(&tree(), ctx, (400.0, 300.0))).expect("updated");
    let s = list_of(serial.frame(&tree(), ctx, (400.0, 300.0))).expect("updated");
    assert_eq!(p, s, "并行动态路径必须与串行预烘焙结果逐字节一致");

    let path_cmds: Vec<_> = p
        .iter()
        .filter(|i| matches!(i.command, zephyra_core::paint::Command::Path { .. }))
        .collect();
    assert!(
        path_cmds.len() >= 2,
        "动态路径应被预烘焙为多条覆盖率分组命令（默认 ZEPHYRA_LINE_AA 未关闭），实际 {} 条",
        path_cmds.len()
    );
}

/// oracle 对动态路径片段同样是硬门：被改坏的并行片段必须触发 panic。
#[test]
fn oracle_catches_corrupted_dynamic_path_fragment() {
    let theme = Theme::dark();
    let ctx = Context::new(&theme);
    let el = page(
        vec![dynamic_path("arc", Color::rgb(0.2, 0.7, 0.9))],
        Color::rgb(0.1, 0.1, 0.12),
    );

    let mut frame = RenderFrame::new();
    frame.set_parallel(options());
    frame.set_debug_paint_oracle(true);
    frame.set_debug_parallel_fault(ParallelFault::CorruptOnce { task: 0 });

    let result = catch_unwind(AssertUnwindSafe(|| {
        let _ = frame.frame(&el, ctx, (400.0, 300.0));
    }));
    assert!(result.is_err(), "oracle 必须在动态路径片段被改坏时 panic");
}

/// 纪元：迟到的旧请求必须被拒绝，新请求保持有效。
#[test]
fn epoch_rejects_stale_request() {
    let mut frame = RenderFrame::new();
    frame.set_parallel(options());
    let first = frame.begin_parallel_request();
    let second = frame.begin_parallel_request();
    assert!(frame.parallel_request_is_stale(first));
    assert!(!frame.parallel_request_is_stale(second));

    // 未启用时纪元恒为 0，任何非零观测都是过期的。
    let serial = RenderFrame::new();
    assert_eq!(serial.begin_parallel_request(), 0);
    assert!(serial.parallel_request_is_stale(1));
    assert!(!serial.parallel_request_is_stale(0));
}

/// 反复构造 / 析构并行运行时：worker 必须被 join，不留游离线程。
#[test]
fn drop_joins_workers() {
    let handles: Vec<_> = (0..8)
        .map(|_| {
            std::thread::spawn(|| {
                for _ in 0..16 {
                    let mut frame = RenderFrame::new();
                    frame.set_parallel(options());
                    let theme = Theme::dark();
                    let ctx = Context::new(&theme);
                    let el = chip("a", Color::rgb(0.2, 0.6, 0.3));
                    let _ = frame.frame(&el, ctx, (120.0, 80.0));
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("子线程不得 panic");
    }

    // 独立运行时也必须能反复析构（WP0 契约的直接回归）。
    for _ in 0..16 {
        let rt = ParallelRuntime::new(options());
        assert!(rt.enabled());
        drop(rt);
    }
}

/// 私有辅助 trait 让断言读起来短一点，同时不污染公共 API。
trait OutcomeExt {
    fn matches_updated(&self) -> bool;
}

impl OutcomeExt for FrameOutcome<'_> {
    fn matches_updated(&self) -> bool {
        matches!(self, FrameOutcome::Updated { .. })
    }
}
