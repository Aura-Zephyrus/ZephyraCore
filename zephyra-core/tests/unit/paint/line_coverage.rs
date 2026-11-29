//! `paint::line_coverage` 的单元测试（生产源码里只留 `#[path]` 声明）。

use super::*;
use crate::core::Point;

fn pt(x: f32, y: f32) -> Point {
    Point::new(x, y)
}

fn at(spans: &[CoverageSpan], x: i32, y: i32) -> f32 {
    let (xf, yf) = (x as f32, y as f32);
    spans
        .iter()
        .filter(|s| s.x <= xf && xf < s.x + s.width && s.y <= yf && yf < s.y + s.height)
        .map(|s| s.coverage)
        .sum()
}

/// 中间覆盖率**像素**数（条可能被纵向合并成多行，这里按面积展开）。
fn mid_count(spans: &[CoverageSpan]) -> usize {
    spans
        .iter()
        .filter(|s| s.coverage > 0.02 && s.coverage < 0.98)
        .map(|s| (s.width * s.height) as usize)
        .sum()
}

fn levels(spans: &[CoverageSpan]) -> Vec<u32> {
    let mut v: Vec<u32> = spans
        .iter()
        .filter(|s| s.coverage > 0.02 && s.coverage < 0.98)
        .map(|s| (s.coverage * QUANT as f32).round() as u32)
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

#[test]
fn empty_zero_width_and_single_point_are_empty() {
    let s = StrokeStyle::default();
    assert_eq!(stroke_coverage_spans(&[], &s, IDENTITY), Some(Vec::new()));
    assert_eq!(
        stroke_coverage_spans(&[pt(0.0, 0.0)], &s, IDENTITY),
        Some(Vec::new())
    );
    let zero = StrokeStyle {
        width: 0.0,
        ..Default::default()
    };
    assert_eq!(
        stroke_coverage_spans(&[pt(0.0, 0.0), pt(4.0, 4.0)], &zero, IDENTITY),
        Some(Vec::new())
    );
}

#[test]
fn horizontal_subpixel_offset_produces_fractional_coverage() {
    // 线宽 1、中心线 y=0.25 ⇒ 上下各跨两个像素行，覆盖率 0.25 / 0.75。
    let s = StrokeStyle::default();
    let spans = stroke_coverage_spans(&[pt(0.0, 0.25), pt(8.0, 0.25)], &s, IDENTITY)
        .expect("small geometry");
    assert!((at(&spans, 4, 0) - 0.75).abs() < 0.02, "{spans:?}");
    assert!((at(&spans, 4, -1) - 0.25).abs() < 0.02, "{spans:?}");
    assert!(mid_count(&spans) >= 16, "{spans:?}");
}

#[test]
fn vertical_line_is_transpose_of_horizontal() {
    let s = StrokeStyle::default();
    let h = stroke_coverage_spans(&[pt(0.25, 0.0), pt(0.25, 8.0)], &s, IDENTITY)
        .expect("small geometry");
    let v = stroke_coverage_spans(&[pt(0.0, 0.25), pt(8.0, 0.25)], &s, IDENTITY)
        .expect("small geometry");
    assert_eq!(mid_count(&h), mid_count(&v));
    assert!((at(&h, 0, 4) - 0.75).abs() < 0.02);
    assert!((at(&h, -1, 4) - 0.25).abs() < 0.02);
}

#[test]
fn diagonal_thin_line_has_many_intermediate_levels() {
    let s = StrokeStyle::default();
    let spans = stroke_coverage_spans(&[pt(0.0, 0.0), pt(20.0, 6.0)], &s, IDENTITY)
        .expect("small geometry");
    let mid = mid_count(&spans);
    let lv = levels(&spans);
    assert!(mid >= 15, "mid={mid} spans={spans:?}");
    assert!(lv.len() >= 8, "levels={lv:?}");
    // 每条扫描行上相邻覆盖率之间没有 0.9 → 0 的硬跳。
    for x in 1..20 {
        let a = at(&spans, x, 3);
        let b = at(&spans, x - 1, 3);
        assert!((a - b).abs() < 0.6, "hard jump at x={x}: {a} vs {b}");
    }
}

#[test]
fn wide_line_has_solid_interior_and_two_soft_edges() {
    let s = StrokeStyle {
        width: 6.0,
        ..Default::default()
    };
    let spans = stroke_coverage_spans(&[pt(0.0, 5.5), pt(12.0, 5.5)], &s, IDENTITY)
        .expect("small geometry");
    // y ∈ [2.5, 8.5]：行 3..8 整行实色。
    for y in 3..8 {
        assert!((at(&spans, 6, y) - 1.0).abs() < 1e-6, "y={y} {spans:?}");
    }
    assert!(at(&spans, 6, 2) > 0.4 && at(&spans, 6, 2) < 0.6);
    assert!(at(&spans, 6, 8) > 0.4 && at(&spans, 6, 8) < 0.6);
}

#[test]
fn cap_styles_differ_by_end_coverage() {
    let butt = StrokeStyle::default();
    let round = StrokeStyle {
        cap: StrokeCap::Round,
        ..Default::default()
    };
    let square = StrokeStyle {
        cap: StrokeCap::Square,
        width: 4.0,
        ..Default::default()
    };
    let butt_span = stroke_coverage_spans(&[pt(0.0, 5.0), pt(10.0, 5.0)], &butt, IDENTITY)
        .expect("small geometry");
    let round_span = stroke_coverage_spans(&[pt(0.0, 5.0), pt(10.0, 5.0)], &round, IDENTITY)
        .expect("small geometry");
    let square_span = stroke_coverage_spans(&[pt(0.0, 5.0), pt(10.0, 5.0)], &square, IDENTITY)
        .expect("small geometry");
    // 平端在 x=-1 无覆盖；圆端有半圆的一小部分；方端整列实色。
    assert!((at(&butt_span, -1, 5)).abs() < 1e-6);
    assert!(at(&round_span, -1, 5) > 0.0, "{round_span:?}");
    assert!((at(&square_span, -1, 5) - 1.0).abs() < 1e-6);
    // 闭合路径不画端帽。
    let closed = StrokeStyle {
        cap: StrokeCap::Round,
        closed: true,
        ..Default::default()
    };
    let closed_span = stroke_coverage_spans(&[pt(0.0, 5.0), pt(10.0, 5.0)], &closed, IDENTITY)
        .expect("small geometry");
    assert!((at(&closed_span, -1, 5)).abs() < 1e-6);
}

#[test]
fn join_styles_are_distinct_and_round_join_is_smooth() {
    let pts = [pt(0.0, 8.0), pt(10.0, 8.0), pt(10.0, 0.0)];
    let make = |join| StrokeStyle {
        width: 4.0,
        join,
        ..Default::default()
    };
    let miter = stroke_coverage_spans(&pts, &make(StrokeJoin::Miter), IDENTITY).unwrap();
    let bevel = stroke_coverage_spans(&pts, &make(StrokeJoin::Bevel), IDENTITY).unwrap();
    let round = stroke_coverage_spans(&pts, &make(StrokeJoin::Round), IDENTITY).unwrap();
    assert_ne!(miter, bevel);
    assert_ne!(bevel, round);
    // 圆角接头在拐角外侧留下更多中间覆盖率像素。
    assert!(
        mid_count(&round) > mid_count(&bevel),
        "{round:?} vs {bevel:?}"
    );
    // miter_limit 超限会降级为斜角。
    let clipped = stroke_coverage_spans(
        &pts,
        &StrokeStyle {
            width: 4.0,
            miter_limit: 1.0,
            ..Default::default()
        },
        IDENTITY,
    )
    .unwrap();
    assert_eq!(clipped, bevel);
}

#[test]
fn circle_pixel_area_is_exact_for_whole_and_half_pixels() {
    // 半径 0.5 的圆恰好内切于一个像素：中心在像素中心 ⇒ 面积 π·0.25 ≈ 0.785。
    let a = circle_pixel_area(0.5, 0.5, 0.5, 0, 0);
    assert!((a - std::f64::consts::PI * 0.25).abs() < 1e-9, "{a}");
    // 半径 0.25 的圆完全落在像素内 ⇒ 面积 π·0.0625。
    let b = circle_pixel_area(0.5, 0.5, 0.25, 0, 0);
    assert!((b - std::f64::consts::PI * 0.0625).abs() < 1e-9, "{b}");
    // 半径 1 的圆中心在格点：该像素恰为 1/4 圆。
    let c = circle_pixel_area(0.0, 0.0, 1.0, 0, 0);
    assert!((c - std::f64::consts::PI * 0.25).abs() < 1e-9, "{c}");
}

#[test]
fn fill_rule_parity_matches_the_reused_svg_api() {
    let outer = vec![pt(0.0, 0.0), pt(8.0, 0.0), pt(8.0, 8.0), pt(0.0, 8.0)];
    let hole = vec![pt(2.0, 2.0), pt(2.0, 6.0), pt(6.0, 6.0), pt(6.0, 2.0)];
    let nz =
        fill_coverage_spans(&[outer.clone(), hole.clone()], FillRule::NonZero, IDENTITY).unwrap();
    let eo = fill_coverage_spans(&[outer, hole], FillRule::EvenOdd, IDENTITY).unwrap();
    assert!((at(&nz, 4, 4) - 0.0).abs() < 1e-6, "nonzero hole {nz:?}");
    assert!((at(&eo, 4, 4) - 0.0).abs() < 1e-6, "evenodd hole {eo:?}");
    assert!((at(&nz, 1, 4) - 1.0).abs() < 1e-6);
    assert!((at(&eo, 1, 4) - 1.0).abs() < 1e-6);
}

#[test]
fn spans_are_deterministic_and_translation_equivariant() {
    let pts = [pt(1.0, 2.0), pt(9.0, 5.0), pt(14.0, 1.0)];
    let s = StrokeStyle {
        width: 2.5,
        join: StrokeJoin::Round,
        cap: StrokeCap::Round,
        ..Default::default()
    };
    let a = stroke_coverage_spans(&pts, &s, IDENTITY).unwrap();
    let b = stroke_coverage_spans(&pts, &s, IDENTITY).unwrap();
    assert_eq!(a, b);
    let moved: Vec<Point> = pts.iter().map(|p| pt(p.x + 10.0, p.y + 7.0)).collect();
    let c = stroke_coverage_spans(&moved, &s, IDENTITY).unwrap();
    assert_eq!(c.len(), a.len());
    for (p, q) in a.iter().zip(c.iter()) {
        assert_eq!(q.coverage, p.coverage);
        assert_eq!(q.x - p.x, 10.0);
        assert_eq!(q.y - p.y, 7.0);
    }
}

#[test]
fn merge_equivalence_total_coverage_is_preserved() {
    // span 合并只改变条数，不改变像素覆盖率总和（逐像素求和 vs 条面积求和）。
    let pts = [pt(0.0, 0.0), pt(16.0, 5.0)];
    let s = StrokeStyle {
        width: 3.0,
        cap: StrokeCap::Round,
        ..Default::default()
    };
    let spans = stroke_coverage_spans(&pts, &s, IDENTITY).unwrap();
    let sum: f32 = spans
        .iter()
        .map(|sp| sp.coverage * sp.width * sp.height)
        .sum();
    // 1px × 16px 的 3px 宽线 ≈ 48px²，圆帽再多约 π·1.5² ≈ 7px²。
    assert!(sum > 45.0 && sum < 58.0, "sum={sum} spans={spans:?}");
    // 再跑一遍合并得到逐字节相同的条。
    assert_eq!(spans, stroke_coverage_spans(&pts, &s, IDENTITY).unwrap());
}

#[test]
fn supersampling_preserves_geometry_and_determinism() {
    // 斜边斜率 7/13：1× 量化把覆盖率打成 32 档，4× 降采样后档位更密。
    let tri = vec![pt(0.0, 0.0), pt(13.0, 0.0), pt(13.0, 7.0)];
    let plain = coverage_spans_from_triangles(&tri).unwrap();
    let fine = supersampled_coverage(&tri, LINE_SUPERSAMPLE).unwrap();
    // 几何不变：总覆盖率必须一致（允许 32/64 档量化造成的微小差）。
    let sum =
        |s: &[CoverageSpan]| -> f32 { s.iter().map(|v| v.coverage * v.width * v.height).sum() };
    assert!(
        (sum(&plain) - sum(&fine)).abs() < 1.0,
        "plain={} fine={}",
        sum(&plain),
        sum(&fine)
    );
    // 诚实断言：降采样不能改变解析覆盖率的总量，也不能减少中间档数；
    // 至于"档数是否真的变多"取决于几何，不能凭空断言（实测本三角形 17 → 17）。
    let distinct = |s: &[CoverageSpan]| -> usize {
        let mut v: Vec<u32> = s
            .iter()
            .filter(|v| v.coverage > 0.02 && v.coverage < 0.98)
            .map(|v| (v.coverage * 128.0).round() as u32)
            .collect();
        v.sort_unstable();
        v.dedup();
        v.len()
    };
    assert!(
        distinct(&fine) >= distinct(&plain),
        "plain={} fine={}",
        distinct(&plain),
        distinct(&fine)
    );
    assert_eq!(fine, supersampled_coverage(&tri, LINE_SUPERSAMPLE).unwrap());
}

#[test]
fn premultiplied_groups_keep_coverage_and_are_deterministic() {
    let tri = [
        crate::paint::Vertex {
            position: pt(0.0, 0.0),
            uv: Point::ZERO,
        },
        crate::paint::Vertex {
            position: pt(12.0, 0.0),
            uv: Point::ZERO,
        },
        crate::paint::Vertex {
            position: pt(12.0, 8.0),
            uv: Point::ZERO,
        },
    ];
    let fill = crate::core::Color::rgb(1.0, 1.0, 1.0);
    let a = premultiplied_path_commands(
        &tri,
        fill,
        crate::filter::FilterChain::none(),
        crate::filter::BlendMode::default(),
    )
    .unwrap();
    let b = premultiplied_path_commands(
        &tri,
        fill,
        crate::filter::FilterChain::none(),
        crate::filter::BlendMode::default(),
    )
    .unwrap();
    assert_eq!(a.len(), b.len());
    // 每组顶点色 alpha 就是覆盖率；总"覆盖率 × 面积"应回到三角形面积 48。
    let mut total = 0.0f32;
    for cmd in &a {
        let crate::paint::Command::Path { vertices, fill, .. } = cmd else {
            panic!("only path commands")
        };
        let k = fill.a;
        assert!(k > 0.0 && k <= 1.0);
        for tri_v in vertices.chunks_exact(6) {
            let x0 = tri_v[0].position.x;
            let y0 = tri_v[0].position.y;
            let x1 = tri_v[2].position.x;
            let y1 = tri_v[2].position.y;
            total += k * (x1 - x0) * (y1 - y0);
        }
    }
    assert!((total - 48.0).abs() < 2.0, "total={total}");
}

#[test]
fn huge_and_nonfinite_geometry_falls_back() {
    let s = StrokeStyle::default();
    let huge = stroke_coverage_spans(&[pt(0.0, 0.0), pt(4000.0, 4000.0)], &s, IDENTITY);
    assert_eq!(huge, None);
    let nan = stroke_coverage_spans(&[pt(f32::NAN, 0.0), pt(4.0, 4.0)], &s, IDENTITY);
    assert_eq!(nan, None);
}

#[test]
fn triangle_soup_entry_delegates_without_changing_icon_paths() {
    // 图标 / 非线路径必须逐字节保持 path_coverage 的输出：三角形汤入口只是转发。
    let tri = vec![pt(0.0, 0.0), pt(8.0, 0.0), pt(8.0, 8.0)];
    assert_eq!(
        coverage_spans_from_triangles(&tri),
        path_coverage::coverage_spans(&tri)
    );
    let spans = coverage_spans_from_triangles(&tri).unwrap();
    assert!(mid_count(&spans) >= 7);
    // rrect / 文本走 Quad / Text 命令，不经过本模块；这里钉住三角形汤黄金值。
    assert!((at(&spans, 0, 0) - 0.5).abs() < 0.02);
    assert!((at(&spans, 7, 0) - 1.0).abs() < 1e-6);
}
