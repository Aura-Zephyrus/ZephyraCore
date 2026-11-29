//! `quad::expand_parallel` 的门禁：有序并行展开必须与串行展开**逐字节相同**。
//!
//! 这些测试不需要窗口 / GPU：只喂 `DisplayList`、一个只读的 `is_registered`
//! 谓词和显式的 `ParallelRuntime`，两端各展开一次后逐字段比对。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use zephyra_core::parallel::{ParallelOptions, ParallelRuntime};
use zephyra_fx::quad::{expand_parallel, QuadBatch};
use zephyra_vector::core::{Color, CornerRadius, CornerShape, Point, Rect, UvRect};
use zephyra_vector::decoration::Decorations;
use zephyra_vector::filter::{BlendMode, FilterChain};
use zephyra_vector::paint::{Command, DisplayList, GlyphQuad, Layer, SortKey, TextureRef};

const SIZE: (u32, u32) = (640, 480);

/// 强制走并行路径的运行时：worker 数固定，阈值压到 8。
fn enabled_rt() -> ParallelRuntime {
    ParallelRuntime::new(ParallelOptions {
        enabled: true,
        workers: Some(4),
        min_nodes: 8,
    })
}

fn key(i: usize) -> SortKey {
    SortKey {
        layer: Layer::Content,
        z: 0,
        order: i as u32,
    }
}

fn quad(i: usize) -> Command {
    Command::Quad {
        rect: Rect::new(
            (i % 40) as f32 * 7.0,
            (i % 30) as f32 * 5.0,
            20.0 + (i % 3) as f32,
            12.0 + (i % 5) as f32,
        ),
        radius: CornerRadius::uniform((i % 4) as f32),
        shape: CornerShape::default(),
        fill: Color::rgba(0.4, 0.2, 0.8, 0.9),
        stroke: if i.is_multiple_of(7) {
            Some((Color::rgba(1.0, 0.5, 0.0, 1.0), 1.0))
        } else {
            None
        },
        filter: FilterChain::default(),
        blend: BlendMode::default(),
        decorations: Decorations::default(),
    }
}

fn image(i: usize) -> Command {
    Command::Image {
        texture: TextureRef::new(if i.is_multiple_of(3) {
            "tex-a"
        } else {
            "tex-b"
        }),
        src: Some(UvRect::new(0.0, 0.0, 0.5, 0.5)),
        dst: Rect::new(i as f32, i as f32 * 0.5, 32.0, 24.0),
        radius: CornerRadius::uniform(2.0),
        shape: CornerShape::default(),
        tint: Color::rgba(1.0, 1.0, 1.0, 1.0),
        filter: FilterChain::default(),
        blend: BlendMode::default(),
    }
}

fn path(i: usize) -> Command {
    let p = |x: f32, y: f32| zephyra_vector::paint::Vertex {
        position: Point::new(x + i as f32, y),
        uv: Point::new(0.0, 0.0),
    };
    Command::Path {
        vertices: Arc::new([p(0.0, 0.0), p(10.0, 0.0), p(0.0, 10.0)]),
        fill: Color::rgba(0.9, 0.1, 0.2, 1.0),
        filter: FilterChain::default(),
        blend: BlendMode::default(),
    }
}

fn text(i: usize) -> Command {
    let glyph = GlyphQuad {
        dst: Rect::new(0.0, 0.0, 12.0, 14.0),
        uv: UvRect::new(0.0, 0.0, 0.25, 0.25),
        color_glyph: false,
        clip: None,
        color: None,
        kind: 1.0,
        mask: zephyra_vector::paint::GlyphMask::Coverage,
        rotation: 0.0,
        transform: None,
    };
    Command::Text {
        atlas: TextureRef::new("atlas"),
        glyphs: Arc::new([glyph]),
        offset: Point::new(i as f32, i as f32),
        color: Color::rgba(1.0, 1.0, 1.0, 1.0),
        filter: FilterChain::default(),
        blend: BlendMode::default(),
    }
}

fn assert_byte_identical(parallel: &QuadBatch, serial: &QuadBatch, case: &str) {
    assert_eq!(parallel.solid, serial.solid, "{case}: solid 顶点不同");
    assert_eq!(parallel.images, serial.images, "{case}: images 顶点不同");
    assert_eq!(parallel.paths, serial.paths, "{case}: paths 顶点不同");
    assert_eq!(parallel.batches, serial.batches, "{case}: 图像分批不同");
    assert_eq!(parallel.runs, serial.runs, "{case}: DrawRun 目录不同");
    assert_eq!(parallel.report, serial.report, "{case}: RenderReport 不同");
}

fn check_parity(list: &DisplayList, translate: Point, case: &str) {
    let rt = enabled_rt();
    let got = expand_parallel(list, SIZE, &|_| true, translate, &rt);
    let want = zephyra_vector::quad::expand_translated(list, SIZE, |_| true, translate);
    assert_byte_identical(&got, &want, case);
}

// ---------------------------------------------------------------- 基本形状

#[test]
fn empty_list_is_byte_identical() {
    let list = DisplayList::new();
    check_parity(&list, Point::ZERO, "empty");
}

#[test]
fn single_command_is_byte_identical() {
    let mut list = DisplayList::new();
    list.push(key(0), quad(0));
    check_parity(&list, Point::ZERO, "single");
}

#[test]
fn large_quad_list_is_byte_identical() {
    let mut list = DisplayList::new();
    for i in 0..200 {
        list.push(key(i), quad(i));
    }
    check_parity(&list, Point::ZERO, "200 quads");
}

#[test]
fn translated_large_list_is_byte_identical() {
    let mut list = DisplayList::new();
    for i in 0..120 {
        list.push(key(i), quad(i));
    }
    check_parity(&list, Point::new(-13.5, 7.25), "translated");
}

// ---------------------------------------------------------- 跨边界合批 / run

#[test]
fn mixed_image_quad_path_text_is_byte_identical() {
    let mut list = DisplayList::new();
    for i in 0..160 {
        let command = match i % 4 {
            0 => quad(i),
            1 => image(i),
            2 => path(i),
            _ => text(i),
        };
        list.push(key(i), command);
    }
    check_parity(&list, Point::ZERO, "mixed");
}

#[test]
fn adjacent_same_texture_images_merge_across_every_boundary() {
    // 整段列表全是同纹理图像：串行只开一批，并行边界不能把它切碎。
    let mut list = DisplayList::new();
    for i in 0..96 {
        list.push(
            key(i),
            Command::Image {
                texture: TextureRef::new("same"),
                src: None,
                dst: Rect::new(i as f32, 0.0, 16.0, 16.0),
                radius: CornerRadius::uniform(0.0),
                shape: CornerShape::default(),
                tint: Color::rgba(1.0, 1.0, 1.0, 1.0),
                filter: FilterChain::default(),
                blend: BlendMode::default(),
            },
        );
    }
    check_parity(&list, Point::ZERO, "all images same texture");
}

#[test]
fn missing_texture_images_still_byte_identical() {
    let mut list = DisplayList::new();
    for i in 0..96 {
        list.push(key(i), image(i));
    }
    let rt = enabled_rt();
    let got = expand_parallel(&list, SIZE, &|name| name == "tex-a", Point::ZERO, &rt);
    let want =
        zephyra_vector::quad::expand_translated(&list, SIZE, |name| name == "tex-a", Point::ZERO);
    assert_byte_identical(&got, &want, "missing textures");
    assert!(got.report.missing_textures > 0);
}

// ------------------------------------------------------------ 退化 / 回退

#[test]
fn disabled_runtime_matches_serial() {
    let mut list = DisplayList::new();
    for i in 0..128 {
        list.push(key(i), quad(i));
    }
    let rt = ParallelRuntime::new(ParallelOptions::default());
    assert!(!rt.enabled());
    let got = expand_parallel(&list, SIZE, &|_| true, Point::ZERO, &rt);
    let want = zephyra_vector::quad::expand(&list, SIZE, |_| true);
    assert_byte_identical(&got, &want, "disabled runtime");
}

#[test]
fn clip_commands_fall_back_to_serial() {
    // 裁剪栈跨命令：并行路径必须整帧退回串行，否则区间起点丢失 clip。
    let mut list = DisplayList::new();
    list.push(key(0), Command::PushClip(Rect::new(5.0, 5.0, 200.0, 200.0)));
    for i in 1..96 {
        list.push(key(i), quad(i));
    }
    list.push(key(96), Command::PopClip);
    check_parity(&list, Point::ZERO, "clip fallback");
}

#[test]
fn worker_panic_falls_back_through_core_without_unwinding() {
    let mut list = DisplayList::new();
    for i in 0..96 {
        // `is_registered` 只在 Image 分支被调用：panic 测试必须喂图像命令。
        list.push(key(i), if i % 2 == 0 { image(i) } else { quad(i) });
    }
    let rt = enabled_rt();
    let calls = AtomicUsize::new(0);
    let is_registered = |_name: &str| {
        if calls.fetch_add(1, Ordering::SeqCst) == 3 {
            panic!("synthetic worker panic");
        }
        true
    };

    // 闭包 panic 绝不能跨回 UI 线程：core 的 par_map_ordered 接住后串行重算。
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        expand_parallel(&list, SIZE, &is_registered, Point::ZERO, &rt)
    }));
    assert!(result.is_ok(), "worker panic 不应传播到调用方");

    let report = rt.take_report();
    assert!(
        report.serial_fallbacks >= 1,
        "core 必须记录至少一次串行回退，实得 {report:?}"
    );
}
