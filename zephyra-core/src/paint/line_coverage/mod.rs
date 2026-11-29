//! 线 / 折线 / 描边的**解析子像素覆盖率**光栅化。
//!
//! 与 [`super::path_coverage`] 的分工：那里把**已经三角化**的填充区切成三角形汤，
//! 对三角形与像素方格求交；这里从**中心线 + 描边样式**出发，对每一段（矩形）、
//! 每个圆帽 / 圆接头（解析圆与像素方格求交）单独积分，再做**并集**合成。
//! 细线的三角网往往只有两个极窄三角形；逐段积分让圆帽 / 圆接头也有解析覆盖率，
//! 而不是靠三角化器把它们折线化后再吃 MSAA 的 4× 采样。
//!
//! # 权威源
//!
//! - WinUI `Line`：`dxaml/xcp/core/core/elements/line.cpp:18-59`（开放子路径，
//!   `m_bClosed = false`）、`:67-97`（`X1/Y1/X2/Y2` → `CLineGeometry`）；
//!   `dxaml/xcp/core/core/elements/shape.cpp:116-133`（无 Stroke 画刷 ⇒ 有效厚度 0）。
//! - WinUI `Polyline`：`dxaml/xcp/core/core/elements/polyline.cpp:20-52`
//!   （`Points` → `IPathData`，闭合由 `IsClosed` 决定）、`:60-88`（stroke/fill 分流）。
//! - Skia `SkStrokeRec::applyToPath` / `SkPathEffect`：描边按段做几何展开，
//!   圆帽与圆接头是**真圆弧**而不是折线逼近；覆盖率侧对应本模块的解析圆积分。
//!
//! # 契约
//!
//! - 输入是**像素空间**的中心线点；`transform` 与
//!   [`super::path_coverage::svg_aa::transform_point`] 同语义（先变换再光栅化）。
//! - 输出与 [`super::path_coverage::CoverageSpan`] 同类型、同量化档数（32），
//!   因此可以与图标路径共用后端那条"像素对齐覆盖率条"提交路径。
//! - 逐像素覆盖率按 `max` 合并而不是求和：相邻段 / 圆接头重叠时不会叠加 alpha。
//! - 纯 `std`，无新依赖，`forbid(unsafe_code)`。
//! - 非零 / 奇偶填充规则复用 `path_coverage::svg_aa::icon_coverage_spans`，
//!   本模块不复制它的裁剪 / 鞋带实现。

use crate::core::Point;
use crate::paint::path_coverage::svg_aa::{self, SvgFillRule};
use crate::paint::path_coverage::{self, CoverageSpan};

/// 与 [`super::path_coverage`] 共用的量化档数（它没有公开该常量，这里写同值）。
const QUANT: u32 = 32;
/// 单帧像素上限，与 `path_coverage` 同值。
const MAX_PIXELS: usize = 2_000_000;
/// 恒等仿射变换。
const IDENTITY: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// 线端样式（与 `zephyra_core::geom::LineCap` 一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrokeCap {
    /// 平端：描边在端点处截断。WinUI `PenLineCap.Flat`。
    Butt,
    /// 圆端：端点处半圆。WinUI `PenLineCap.Round`。
    Round,
    /// 方端：端点外扩半个线宽。WinUI `PenLineCap.Square`。
    Square,
}

/// 折线接头样式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrokeJoin {
    /// 尖角，受 `miter_limit` 限制。WinUI `PenLineJoin.Miter`。
    Miter,
    /// 斜角。WinUI `PenLineJoin.Bevel`。
    Bevel,
    /// 圆角。WinUI `PenLineJoin.Round`。
    Round,
}

/// 描边的完整样式。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StrokeStyle {
    /// 线宽（DIP / 像素），负值按绝对值处理（WinUI `shape.cpp:128`）。
    pub width: f32,
    /// 端点样式。
    pub cap: StrokeCap,
    /// 接头样式。
    pub join: StrokeJoin,
    /// 尖角长度上限（相对于半线宽）。
    pub miter_limit: f32,
    /// 中心线是否闭合（闭合时不画端帽，首尾也按接头处理）。
    pub closed: bool,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            width: 1.0,
            cap: StrokeCap::Butt,
            join: StrokeJoin::Miter,
            miter_limit: 4.0,
            closed: false,
        }
    }
}

/// 把中心线按描边样式光栅化为解析覆盖率条。
///
/// 返回 `None` 只在几何非法（非有限坐标 / 包围盒超帧预算）时发生，语义与
/// [`super::path_coverage::coverage_spans`] 一致：调用方应退回原几何。
pub fn stroke_coverage_spans(
    points: &[Point],
    style: &StrokeStyle,
    transform: [f32; 6],
) -> Option<Vec<CoverageSpan>> {
    if points.is_empty() {
        return Some(Vec::new());
    }
    let width = style.width.abs();
    if width <= 0.0 || points.len() < 2 {
        return Some(Vec::new());
    }
    let pts: Vec<Point> = points
        .iter()
        .map(|&p| svg_aa::transform_point(transform, p))
        .collect();
    if pts.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
        return None;
    }
    // 尖角接头按 miter_limit 最长可伸出 `half * limit`，包围盒必须容纳它，
    // 否则拐角外侧会被裁掉而看起来像被刀切平。
    let pad = width
        * 0.5
        * if style.join == StrokeJoin::Miter {
            style.miter_limit.max(1.0)
        } else {
            1.0
        }
        + 2.0;
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for p in &pts {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }
    let x0 = (min_x - pad).floor() as i32;
    let y0 = (min_y - pad).floor() as i32;
    let x1 = (max_x + pad).ceil() as i32;
    let y1 = (max_y + pad).ceil() as i32;
    // 与 `path_coverage` 同律：有限但超 i32 的坐标 `as i32` 会饱和，
    // 普通减法在 debug 下溢出 panic；饱和减法让这种情况走 None（回退原几何）。
    let w = x1.saturating_sub(x0).max(0) as usize;
    let h = y1.saturating_sub(y0).max(0) as usize;
    if w == 0 || h == 0 || w.saturating_mul(h) > MAX_PIXELS {
        return None;
    }
    let mut raster = Raster {
        cov: vec![0.0; w * h],
        w,
        h,
        x0,
        y0,
    };

    let seg_count = if style.closed {
        pts.len()
    } else {
        pts.len() - 1
    };
    let half = width * 0.5;
    let mut prev_dir: Option<(f32, f32)> = None;

    for i in 0..seg_count {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-9 {
            continue;
        }
        let ux = dx / len;
        let uy = dy / len;
        let (nx, ny) = (-uy, ux);
        // 方端把线段沿自身方向各外扩 half；平端 / 圆端不外扩（圆端用圆积分补）。
        let ext = if style.cap == StrokeCap::Square {
            half
        } else {
            0.0
        };
        let ax = a.x - ux * ext;
        let ay = a.y - uy * ext;
        let bx = b.x + ux * ext;
        let by = b.y + uy * ext;
        let rect = [
            Point::new(ax + nx * half, ay + ny * half),
            Point::new(bx + nx * half, by + ny * half),
            Point::new(bx - nx * half, by - ny * half),
            Point::new(ax - nx * half, ay - ny * half),
        ];
        raster.add_polygon(&rect);

        if let Some((px, py)) = prev_dir {
            // 上一段的方向 (px,py) 与本段方向 (ux,uy) 在顶点 a 相接。
            add_join(&mut raster, a, (px, py), (ux, uy), half, style);
        }
        prev_dir = Some((ux, uy));

        if style.cap == StrokeCap::Round && !style.closed {
            if i == 0 {
                raster.add_circle(a, half);
            }
            if i + 1 == seg_count {
                raster.add_circle(b, half);
            }
        }
    }
    if style.closed && seg_count > 0 {
        // 首尾相接处补一个接头：最后一段方向 + 第一段方向。
        let last = pts[pts.len() - 1];
        let first = pts[0];
        let ldx = last.x - pts[pts.len() - 2].x;
        let ldy = last.y - pts[pts.len() - 2].y;
        let fdx = first.x - pts[1].x;
        let fdy = first.y - pts[1].y;
        let ll = (ldx * ldx + ldy * ldy).sqrt();
        let fl = (fdx * fdx + fdy * fdy).sqrt();
        if ll > 1e-9 && fl > 1e-9 {
            add_join(
                &mut raster,
                first,
                (ldx / ll, ldy / ll),
                (fdx / fl, fdy / fl),
                half,
                style,
            );
        }
    }

    Some(raster.finish())
}

/// 闭合轮廓的填充覆盖率，填充规则语义直接复用
/// [`super::path_coverage::svg_aa::icon_coverage_spans`]。
pub fn fill_coverage_spans(
    contours: &[Vec<Point>],
    rule: FillRule,
    transform: [f32; 6],
) -> Option<Vec<CoverageSpan>> {
    let rule = match rule {
        FillRule::NonZero => SvgFillRule::NonZero,
        FillRule::EvenOdd => SvgFillRule::EvenOdd,
    };
    svg_aa::icon_coverage_spans(contours, rule, transform)
}

/// 线条覆盖率的量化档数。三角形汤入口只给 32 档；这里在 4× 分辨率上调用它，
/// 再把 4×4 子像素按面积平均下来（等效 512 档），以 128 档输出 —— 量化台阶
/// 大幅变细，几何仍由 `path_coverage` 精确求交，没有采样近似。
pub const LINE_QUANT: u32 = 128;
/// 线条覆盖率的光栅化倍率（4× = 每像素 16 个子像素）。
pub const LINE_SUPERSAMPLE: i32 = 4;

/// 在 `factor` 倍分辨率上调用公开三角形汤入口，再盒式降采样到 1× 像素格。
///
/// 数学上"像素内三角形面积"等于"2×2 子像素面积之和"，所以这一步不改变解析
/// 覆盖率本身，只把公开 API 的 32 档量化噪声平均掉：有效档数约为 `32·factor²`。
/// 返回 `None` 的语义与 [`coverage_spans_from_triangles`] 一致。
pub fn supersampled_coverage(triangles: &[Point], factor: i32) -> Option<Vec<CoverageSpan>> {
    let factor = factor.clamp(1, 4);
    if triangles.is_empty() {
        return Some(Vec::new());
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for p in triangles {
        if !p.x.is_finite() || !p.y.is_finite() {
            return None;
        }
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }
    let x0 = min_x.floor() as i32;
    let y0 = min_y.floor() as i32;
    let x1 = max_x.ceil() as i32;
    let y1 = max_y.ceil() as i32;
    let w = x1.saturating_sub(x0).max(0) as usize;
    let h = y1.saturating_sub(y0).max(0) as usize;
    if w == 0 || h == 0 || w.saturating_mul(h) > MAX_PIXELS {
        return None;
    }
    let hi: Vec<Point> = triangles
        .iter()
        .map(|p| Point::new(p.x * factor as f32, p.y * factor as f32))
        .collect();
    let hi_spans = path_coverage::coverage_spans(&hi)?;
    if hi_spans.is_empty() {
        return Some(Vec::new());
    }
    let hw = w * factor as usize;
    let hh = h * factor as usize;
    let mut grid = vec![0.0f32; hw * hh];
    let hx0 = x0 * factor;
    let hy0 = y0 * factor;
    for s in hi_spans {
        for y in s.y as i32..(s.y + s.height) as i32 {
            for x in s.x as i32..(s.x + s.width) as i32 {
                let gx = x - hx0;
                let gy = y - hy0;
                if gx >= 0 && gy >= 0 && (gx as usize) < hw && (gy as usize) < hh {
                    grid[gy as usize * hw + gx as usize] = s.coverage;
                }
            }
        }
    }
    let denom = (factor * factor) as f32;
    let mut raster = Raster {
        cov: vec![0.0; w * h],
        w,
        h,
        x0,
        y0,
    };
    for oy in 0..h {
        for ox in 0..w {
            let mut sum = 0.0f32;
            for sy in 0..factor as usize {
                for sx in 0..factor as usize {
                    sum += grid[(oy * factor as usize + sy) * hw + ox * factor as usize + sx];
                }
            }
            raster.cov[oy * w + ox] = sum / denom;
        }
    }
    Some(raster.finish_with(LINE_QUANT))
}

/// 与 `zephyra_core::geom::FillRule` 同语义的轻量副本（避免依赖方向倒置）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillRule {
    /// 非零环绕。
    NonZero,
    /// 奇偶。
    EvenOdd,
}

/// 三角形汤入口：直接复用 `path_coverage` 的公开 API，保证图标等非线路径
/// 的覆盖率与本模块无关、逐字节不变。
pub fn coverage_spans_from_triangles(triangles: &[Point]) -> Option<Vec<CoverageSpan>> {
    path_coverage::coverage_spans(triangles)
}

/// 把一条（动态）路径的三角形汤**预先**光栅化为按覆盖率分组的像素对齐四边形。
///
/// 后端拿到这些四边形时，`path_coverage::coverage_spans` 对它们求得的覆盖率恒为 1，
/// 于是这里烘焙进顶点色的覆盖率不会因为后端是否启用路径 AA 而丢失 —— 细线那种
/// "后端跳过覆盖率就只剩 MSAA 硬边" 的退化因此被消掉。图标 / 圆角矩形 / 文字
/// 不走这条路，输出逐字节不变。
///
/// # 共享 API（串行 / 并行共用）
///
/// 这是动态 PATH_DATA「顶点 → 命令序列」的唯一出口：串行绘制趟
/// (`paint::render_rec`) 与两阶段并行帧管线的准备趟 (`frame::parallel_pipeline::plan_rec`)
/// **必须**都调用本函数。两条路径对同一份已变换到画布坐标的顶点会产生同样的
/// 多条按覆盖率分组的 `Command::Path`；`set_debug_paint_oracle(true)` 会逐字节比对
/// 两者。任何一条路径绕过本函数都会造成并行帧静默分歧。
///
/// 返回 `None` 表示几何非法 / 过大或诊断档关闭，调用方应保留原来的单个
/// `Command::Path`（两条路径都走同一个 `None` 分支，输出同样逐字节一致）。
pub fn premultiplied_path_commands(
    vertices: &[crate::paint::Vertex],
    fill: crate::core::Color,
    filter: crate::filter::FilterChain,
    blend: crate::filter::BlendMode,
) -> Option<Vec<crate::paint::Command>> {
    use crate::paint::{Command, Vertex};

    // 与 `path_coverage::analytic_aa_enabled` 同律：诊断对照档，不是产品配置。
    // 同一个二进制设 `ZEPHYRA_LINE_AA=0` 即回到原来的单条 Command::Path，
    // 用来做严格的 before/after 截图对照。
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ENABLED.get_or_init(|| {
        !matches!(
            std::env::var("ZEPHYRA_LINE_AA")
                .ok()
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase),
            Some(v) if v == "0" || v == "off" || v == "false"
        )
    }) {
        return None;
    }
    if vertices.len() < 3 {
        return None;
    }
    let tris: Vec<Point> = vertices.iter().map(|v| v.position).collect();
    // 4× 分辨率求交再降采样：公开 API 的 32 档量化被 16 个子像素平均掉，
    // 边缘台阶显著变细；几何本身仍是精确面积，没有引入采样近似。
    let spans = supersampled_coverage(&tris, LINE_SUPERSAMPLE)?;
    if spans.is_empty() {
        return None;
    }
    // 覆盖率档 → 该档下的所有像素对齐矩形；分组保证每条命令只有一个顶点色，
    // 后端按颜色分组时不会把不同档的覆盖率混成一条。
    let mut groups: Vec<(u32, Vec<Vertex>)> = Vec::new();
    for s in spans {
        let q = (s.coverage * LINE_QUANT as f32).round() as u32;
        let quad = [
            Vertex {
                position: Point::new(s.x, s.y),
                uv: Point::ZERO,
            },
            Vertex {
                position: Point::new(s.x + s.width, s.y),
                uv: Point::ZERO,
            },
            Vertex {
                position: Point::new(s.x + s.width, s.y + s.height),
                uv: Point::ZERO,
            },
            Vertex {
                position: Point::new(s.x, s.y),
                uv: Point::ZERO,
            },
            Vertex {
                position: Point::new(s.x + s.width, s.y + s.height),
                uv: Point::ZERO,
            },
            Vertex {
                position: Point::new(s.x, s.y + s.height),
                uv: Point::ZERO,
            },
        ];
        let slot = match groups.iter_mut().find(|(level, _)| *level == q) {
            Some(g) => g,
            None => {
                groups.push((q, Vec::new()));
                groups.last_mut().expect("just pushed")
            }
        };
        slot.1.extend_from_slice(&quad);
    }
    groups.sort_by_key(|(level, _)| *level);
    let out = groups
        .into_iter()
        .filter(|(level, _)| *level > 0)
        .map(|(level, vs)| {
            let k = level as f32 / LINE_QUANT as f32;
            Command::Path {
                vertices: std::sync::Arc::from(vs),
                // 后端 `apply_path_coverage` 会把 `color.rgb` 与 `color.a` 都再乘一次
                // 覆盖率；而顶点色存的是**未预乘** RGB + alpha（见 `quad::expand`
                // 的 `rgba = [fill.r, fill.g, fill.b, fill.a]`）。所以这里只缩放
                // alpha：rgb 再乘 k 会让覆盖率被平方，线会被压暗并出现虚线状断裂。
                fill: crate::core::Color {
                    r: fill.r,
                    g: fill.g,
                    b: fill.b,
                    a: fill.a * k,
                },
                filter: filter.clone(),
                blend,
            }
        })
        .collect();
    Some(out)
}

// ---------------------------------------------------------------------------
// 内部光栅缓冲
// ---------------------------------------------------------------------------

struct Raster {
    cov: Vec<f32>,
    w: usize,
    h: usize,
    x0: i32,
    y0: i32,
}

impl Raster {
    /// 合并外部（已量化）的覆盖率条：`max` 保证重叠不叠加 alpha。
    fn add_spans(&mut self, spans: &[CoverageSpan]) {
        for s in spans {
            let sx = s.x.floor() as i32;
            let sy = s.y.floor() as i32;
            let ex = (s.x + s.width).ceil() as i32;
            let ey = (s.y + s.height).ceil() as i32;
            for y in sy.max(self.y0)..ey.min(self.y0 + self.h as i32) {
                for x in sx.max(self.x0)..ex.min(self.x0 + self.w as i32) {
                    let i = ((y - self.y0) as usize) * self.w + (x - self.x0) as usize;
                    self.cov[i] = self.cov[i].max(s.coverage);
                }
            }
        }
    }

    /// 多边形（段矩形 / 方帽 / miter 三角）走公开 SVG 轮廓入口，
    /// 不在这里重写裁剪与鞋带公式。
    fn add_polygon(&mut self, poly: &[Point]) {
        if poly.len() < 3 {
            return;
        }
        if let Some(spans) =
            svg_aa::icon_coverage_spans(&[poly.to_vec()], SvgFillRule::NonZero, IDENTITY)
        {
            self.add_spans(&spans);
        }
    }

    /// 圆帽 / 圆接头的**解析圆-像素方格求交**（见 `circle_pixel_area`）。
    fn add_circle(&mut self, center: Point, radius: f32) {
        if radius <= 0.0 {
            return;
        }
        let px0 = (center.x - radius).floor() as i32;
        let px1 = (center.x + radius).ceil() as i32;
        let py0 = (center.y - radius).floor() as i32;
        let py1 = (center.y + radius).ceil() as i32;
        for y in py0.max(self.y0)..py1.min(self.y0 + self.h as i32) {
            for x in px0.max(self.x0)..px1.min(self.x0 + self.w as i32) {
                let a = circle_pixel_area(center.x, center.y, radius, x, y) as f32;
                if a > 0.0 {
                    let i = ((y - self.y0) as usize) * self.w + (x - self.x0) as usize;
                    self.cov[i] = self.cov[i].max(a);
                }
            }
        }
    }

    /// 量化 + 行 / 列合并，输出与 `path_coverage` 同构的条。
    fn finish(&self) -> Vec<CoverageSpan> {
        self.finish_with(QUANT)
    }

    /// `quant` 可指定的合并实现（线条走 64 档，其余保持 32 档）。
    fn finish_with(&self, quant: u32) -> Vec<CoverageSpan> {
        let mut spans: Vec<CoverageSpan> = Vec::new();
        let mut prev: Vec<usize> = Vec::new();
        for row in 0..self.h {
            let mut current: Vec<usize> = Vec::new();
            let mut start: Option<(usize, u32)> = None;
            for x in 0..=self.w {
                let q = if x == self.w {
                    0
                } else {
                    (self.cov[row * self.w + x].clamp(0.0, 1.0) * quant as f32).round() as u32
                };
                match (start, q) {
                    (None, 0) => {}
                    (None, _) => start = Some((x, q)),
                    (Some((_sx, sq)), q2) if q2 == sq => {}
                    (Some((sx, sq)), _) => {
                        let span = CoverageSpan {
                            x: (self.x0 + sx as i32) as f32,
                            y: (self.y0 + row as i32) as f32,
                            width: (x - sx) as f32,
                            height: 1.0,
                            coverage: sq as f32 / quant as f32,
                        };
                        let hit = prev.iter().copied().find(|&i| {
                            let p = &spans[i];
                            (p.x - span.x).abs() < 1e-6
                                && (p.width - span.width).abs() < 1e-6
                                && (p.coverage - span.coverage).abs() < 1e-6
                        });
                        let i = match hit {
                            Some(i) => {
                                spans[i].height += 1.0;
                                i
                            }
                            None => {
                                let i = spans.len();
                                spans.push(span);
                                i
                            }
                        };
                        current.push(i);
                        start = if q == 0 { None } else { Some((x, q)) };
                    }
                }
            }
            prev = current;
        }
        spans
    }
}

/// 在顶点 `v` 处按 `join` 补接头。`in_dir` 是进入该点的方向，
/// `out_dir` 是离开该点的方向（都为单位向量）。
fn add_join(
    raster: &mut Raster,
    v: Point,
    in_dir: (f32, f32),
    out_dir: (f32, f32),
    half: f32,
    style: &StrokeStyle,
) {
    let cross = in_dir.0 * out_dir.1 - in_dir.1 * out_dir.0;
    let dot = in_dir.0 * out_dir.0 + in_dir.1 * out_dir.1;
    // 共线（含 180° 掉头）时两段矩形本身已经接上，掉的头用圆帽覆盖。
    if cross.abs() < 1e-6 && dot > 0.0 {
        return;
    }
    match style.join {
        StrokeJoin::Round => raster.add_circle(v, half),
        StrokeJoin::Bevel => {
            let (in_nx, in_ny) = (-in_dir.1, in_dir.0);
            let (out_nx, out_ny) = (-out_dir.1, out_dir.0);
            raster.add_polygon(&[
                Point::new(v.x + in_nx * half, v.y + in_ny * half),
                v,
                Point::new(v.x + out_nx * half, v.y + out_ny * half),
            ]);
        }
        StrokeJoin::Miter => {
            if cross.abs() < 1e-6 {
                return;
            }
            // 两条边线的交点：沿入边法线偏移 half 与沿出边法线偏移 half 的两条直线相交。
            let (in_nx, in_ny) = (-in_dir.1, in_dir.0);
            let (out_nx, out_ny) = (-out_dir.1, out_dir.0);
            let p1 = Point::new(v.x + in_nx * half, v.y + in_ny * half);
            let p2 = Point::new(v.x + out_nx * half, v.y + out_ny * half);
            // 交点 t：p1 + t*in_dir = p2 + s*out_dir。
            let denom = in_dir.0 * out_dir.1 - in_dir.1 * out_dir.0;
            let rx = p2.x - p1.x;
            let ry = p2.y - p1.y;
            let t = (rx * out_dir.1 - ry * out_dir.0) / denom;
            let miter = Point::new(p1.x + in_dir.0 * t, p1.y + in_dir.1 * t);
            let dx = miter.x - v.x;
            let dy = miter.y - v.y;
            let ml = (dx * dx + dy * dy).sqrt();
            if ml > half * style.miter_limit.max(1.0) {
                // 尖角过长：按 WinUI / Skia 规则降级为斜角。
                raster.add_polygon(&[p1, v, p2]);
            } else {
                raster.add_polygon(&[p1, miter, p2]);
            }
        }
    }
}

/// 圆与像素方格 `[x,x+1] × [y,y+1]` 的**精确**交面积。
///
/// 对 x 积分：上边界 `min(y+1, cy + sqrt(r²-(t-cx)²))`，下边界
/// `max(y, cy - sqrt(...))`。在 `sqrt` 取 `y+1-cy` / `cy-y` 的 x 处切分后，
/// 每个子区间上单调性不变，原函数 `½[(t-cx)·sqrt(r²-(t-cx)²) + r²·asin((t-cx)/r)]`
/// 给出闭式积分 —— 不是采样，也不是折线逼近。
fn circle_pixel_area(cx: f32, cy: f32, r: f32, x: i32, y: i32) -> f64 {
    if r <= 0.0 {
        return 0.0;
    }
    let (cx, cy, r) = (cx as f64, cy as f64, r as f64);
    let (x0, x1) = (x as f64, x as f64 + 1.0);
    let (y0, y1) = (y as f64, y as f64 + 1.0);
    let a = x0.max(cx - r);
    let b = x1.min(cx + r);
    if b <= a || y0 >= cy + r || y1 <= cy - r {
        return 0.0;
    }
    let mut cuts = vec![a, b];
    let mut add_cut = |d: f64| {
        if (0.0..=r).contains(&d) {
            let dx = (r * r - d * d).sqrt();
            cuts.push(cx - dx);
            cuts.push(cx + dx);
        }
    };
    add_cut(y1 - cy);
    add_cut(cy - y0);
    cuts.retain(|t| *t >= a && *t <= b);
    cuts.sort_by(|p, q| p.total_cmp(q));
    cuts.dedup_by(|p, q| (*p - *q).abs() < 1e-12);

    let primitive = |t: f64| -> f64 {
        let d = t - cx;
        let inside = (r * r - d * d).max(0.0).sqrt();
        let ratio = (d / r).clamp(-1.0, 1.0);
        0.5 * (d * inside + r * r * ratio.asin())
    };
    let mut area = 0.0f64;
    for pair in cuts.windows(2) {
        let (lo, hi) = (pair[0], pair[1]);
        if hi - lo <= 1e-12 {
            continue;
        }
        let mid = (lo + hi) * 0.5;
        let d = mid - cx;
        let f = (r * r - d * d).max(0.0).sqrt();
        let ip = primitive(hi) - primitive(lo);
        // 切分点保证下列判据在整个子区间上不变。
        let upper = if cy + f > y1 {
            y1 * (hi - lo)
        } else {
            cy * (hi - lo) + ip
        };
        let lower = if cy - f < y0 {
            y0 * (hi - lo)
        } else {
            cy * (hi - lo) - ip
        };
        area += (upper - lower).max(0.0);
    }
    area.clamp(0.0, 1.0)
}

#[cfg(test)]
#[path = "../../../tests/unit/paint/line_coverage.rs"]
mod tests;

#[cfg(test)]
mod finite_edge_regression_tests {
    use super::*;

    #[test]
    fn stroke_with_huge_finite_coordinates_returns_none() {
        let pts = [Point::new(-3.0e38, 0.0), Point::new(3.0e38, 3.0e38)];
        assert_eq!(
            stroke_coverage_spans(&pts, &StrokeStyle::default(), IDENTITY),
            None
        );
    }

    #[test]
    fn non_finite_stroke_width_returns_none() {
        let pts = [Point::new(0.0, 0.0), Point::new(10.0, 10.0)];
        let style = StrokeStyle {
            width: f32::INFINITY,
            ..StrokeStyle::default()
        };
        assert_eq!(stroke_coverage_spans(&pts, &style, IDENTITY), None);
    }

    #[test]
    fn supersampled_coverage_with_huge_finite_coordinates_returns_none() {
        let tris = [
            Point::new(-3.0e38, 0.0),
            Point::new(3.0e38, 0.0),
            Point::new(0.0, 3.0e38),
        ];
        assert_eq!(supersampled_coverage(&tris, LINE_SUPERSAMPLE), None);
    }
}
