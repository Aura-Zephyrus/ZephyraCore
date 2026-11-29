//! 解析覆盖率光栅化：把已经三角化的路径（三角形汤）变成**逐像素解析覆盖率**。
//!
//! # 它解决什么
//!
//! `Command::Path` 的顶点只有位置 / uv，没有距离场；着色器的多边形分支直接返回顶点色，
//! 边缘 AA 只能靠 MSAA 的多点采样。结果是一个图标的斜边在扫描行上只有 2–3 个中间覆盖率
//! 像素，而 WinUI 参考有约 25 个。
//!
//! 本模块在 CPU 上把每个三角形与每个像素方格**精确求交**（Sutherland–Hodgman 裁剪 +
//! 鞋带面积），得到该像素的解析覆盖率 `∈ [0,1]`，再把相邻同覆盖率的像素合并成
//! 像素对齐的矩形条（span）。后端把这些条当成普通多边形提交：着色器的多边形分支
//! 原样返回顶点色，而顶点色已经乘过覆盖率，于是得到解析 AA —— 不需要新 shader、
//! 不需要 DXBC、不需要新依赖。
//!
//! # 契约
//!
//! - 输入顶点是**像素坐标**（与 [`crate::paint::Command::Path`] 的顶点同一空间），
//!   按 3 个一组构成三角形；调用方（后端）负责裁剪与坐标变换已经完成的部分。
//! - 输出按 **行优先、x 递增**排序；同一输入必然得到逐字节相同的输出（无哈希遍历、
//!   无随机数、无浮点非确定性）。
//! - 覆盖率是三角形面积的**并集**（求和后钳到 1）。三角化器产出的是填充区域的剖分，
//!   相邻三角形共享边时各自的面积贡献相加正好还原整块区域，不会在共享边上出现
//!   两条半透明缝；自相交路径被三角化成重叠三角形时也只会得到单个实色像素，
//!   而不是叠成更不透明的色块。
//! - 这是**纯 `std`** 模块，core 不因此获得任何依赖。
//!
//! # 为什么合并成条
//!
//! 一个 24×24 的图标有 576 个像素；逐像素发一个四边形意味着每帧多出上千个四边形。
//! 内部像素覆盖率全为 1，可以沿 x / y 两个方向合并成少数大矩形；只有边缘那一圈
//! 需要逐像素条。实测本仓库的图标每帧因此只增加几十个四边形，而不是上千个。

use crate::core::Point;
use std::sync::OnceLock;

/// 一个像素对齐、覆盖率恒定的矩形条。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoverageSpan {
    /// 左上角 x（像素坐标，整数边界）。
    pub x: f32,
    /// 左上角 y（像素坐标，整数边界）。
    pub y: f32,
    /// 宽度（`>= 1`，像素）。
    pub width: f32,
    /// 高度（`>= 1`，像素）。
    pub height: f32,
    /// 解析覆盖率 `∈ (0,1]`；顶点色需要再乘上它。
    pub coverage: f32,
}

/// 覆盖率量化档数。
///
/// 量化有两个目的：相邻像素的浮点覆盖率几乎从不精确相等，直接比较会把一整块内部
/// 拆成几百个一像素条；量化后可合并的相邻像素真正并成一条。同时它让输出对三角形
/// 遍历顺序不敏感 —— 同样的几何换个三角化次序仍得到相同的条。
///
/// 32 档（≈0.03125/档）是质量与几何量的取舍：MSAA 4× 只有 5 档，而 32 档在圆弧
/// 扫描行上仍有 20+ 个不同的中间覆盖率；再细只会把曲线边缘的条数翻倍，却没有人
/// 能看出区别 —— 反而拖慢每帧的顶点上传与绘制。
const QUANT: u32 = 32;

/// 单帧允许光栅化的最大像素数。
///
/// 路径绝大多数是图标（几十像素见方）。万一某个动态路径横跨整屏（2000×1000 =
/// 2,000,000 像素），逐像素裁剪会拖慢一整帧。返回 [`None`] 让后端退回原来的
/// MSAA 三角形 —— 那种大图形本来就不靠图标那套精细边缘。
const MAX_PIXELS: usize = 2_000_000;

/// 解析覆盖率开关（**诊断用**）。
///
/// 默认开启。`ZEPHYRA_PATH_AA=0`（或 `off`）时返回 `None`，让后端保留原始三角形
/// 走 MSAA —— 这是给同一份二进制做 A/B 截图的对照档，不是产品配置。生产路径
/// 不读环境变量以外的任何状态；开关在进程内只解析一次（见 `OnceLock`）。
fn analytic_aa_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !matches!(
            std::env::var("ZEPHYRA_PATH_AA")
                .ok()
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase),
            Some(v) if v == "0" || v == "off" || v == "false"
        )
    })
}

/// 把三角形汤光栅化为解析覆盖率条。
///
/// `triangles` 每 3 个 [`Point`] 是一个三角形，坐标已经是**目标像素空间**的
/// （后端传入的是 `quad::expand` 之后、由 NDC 反算回来的坐标）。
///
/// 返回 `None` 表示几何太大，调用方应保留原始三角形（MSAA AA）而不是走这条路。
/// 三角形数为 0、或全部退化时返回空 `Vec`。
pub fn coverage_spans(triangles: &[Point]) -> Option<Vec<CoverageSpan>> {
    // 诊断对照档：关闭后后端回退到原来的 MSAA 三角形，默认行为逐字节不变。
    if !analytic_aa_enabled() {
        return None;
    }
    let tri_count = triangles.len() / 3;
    if tri_count == 0 {
        return Some(Vec::new());
    }

    // 全局包围盒先算一遍：它决定逐像素缓冲的大小，也决定要不要退回 MSAA。
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for p in triangles {
        if !p.x.is_finite() || !p.y.is_finite() {
            // 非有限坐标无法定义像素方格；交给后端按原样画，至少不会 panic。
            return None;
        }
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }
    if !min_x.is_finite() || !max_x.is_finite() {
        return None;
    }

    let x0 = min_x.floor() as i32;
    let y0 = min_y.floor() as i32;
    // `ceil` 而不是 `floor`：边界正好落在整数上的顶点仍需要一个像素容纳其外侧。
    let x1 = max_x.ceil() as i32;
    let y1 = max_y.ceil() as i32;
    // 有限但超出 i32 的坐标会经 `as i32` 饱和到 ±i32::MAX；普通减法在
    // debug 下溢出 panic、release 下回绕成负数。用饱和减法回到 None（回退 MSAA）。
    let w = x1.saturating_sub(x0).max(0) as usize;
    let h = y1.saturating_sub(y0).max(0) as usize;
    if w == 0 || h == 0 || w.saturating_mul(h) > MAX_PIXELS {
        return None;
    }

    let mut cov = vec![0.0f32; w * h];
    let mut poly: Vec<Point> = Vec::with_capacity(8);
    let mut tmp: Vec<Point> = Vec::with_capacity(8);
    // 先把顶点搬到以包围盒左上为原点的局部坐标。同一个图标平移整数像素时，
    // 裁剪里的减法 `p - bound` 就逐位相同 —— 否则大坐标下的 f32 舍入会让
    // 覆盖率在量化边界上抖动，同一形状换个位置就多出 / 少掉一条。
    let local: Vec<Point> = triangles
        .iter()
        .map(|p| Point::new(p.x - x0 as f32, p.y - y0 as f32))
        .collect();

    for tri in local.chunks_exact(3) {
        let base = &tri[0];
        if signed_area2(&tri[0], &tri[1], &tri[2]).abs() < 1e-12 {
            continue;
        }
        let (mut bx0, mut by0, mut bx1, mut by1) = (
            base.x.floor() as i32,
            base.y.floor() as i32,
            base.x.ceil() as i32,
            base.y.ceil() as i32,
        );
        for p in &tri[1..] {
            bx0 = bx0.min(p.x.floor() as i32);
            by0 = by0.min(p.y.floor() as i32);
            bx1 = bx1.max(p.x.ceil() as i32);
            by1 = by1.max(p.y.ceil() as i32);
        }
        for py in by0.max(0)..by1.min(h as i32) {
            for px in bx0.max(0)..bx1.min(w as i32) {
                poly.clear();
                poly.extend_from_slice(tri);
                clip_axis(&poly, &mut tmp, 0, px as f32, true);
                clip_axis(&tmp, &mut poly, 0, (px + 1) as f32, false);
                clip_axis(&poly, &mut tmp, 1, py as f32, true);
                clip_axis(&tmp, &mut poly, 1, (py + 1) as f32, false);
                let area = polygon_area(&poly);
                if area > 0.0 {
                    cov[py as usize * w + px as usize] += area;
                }
            }
        }
    }

    Some(spans_from_coverage(&cov, w, h, x0, y0))
}

/// 把逐像素覆盖率缓冲合并成条（行优先，x 递增）。
///
/// 独立成函数是为了让三角形汤入口与 SVG 轮廓入口共用**同一份**量化 / 合并逻辑：
/// 两条路若各写一遍，稍后改了其中一份的量化档数，图标边上的覆盖率台阶就会悄悄
/// 与三角形路径不一致，而画面上只表现为"有些图标比别的更平滑"。
fn spans_from_coverage(cov: &[f32], w: usize, _h: usize, x0: i32, y0: i32) -> Vec<CoverageSpan> {
    // 先按行收集，再纵向合并：矩形区域压成一个四边形，斜边区域每行一条。
    let mut spans: Vec<CoverageSpan> = Vec::new();
    // 上一行各条在 `spans` 里的**真实下标** —— 不能拿上一行的局部序号当全局下标：
    // 上一行结束后，`spans` 里可能已经追加了别的条，序号会错位。
    let mut prev: Vec<usize> = Vec::new();
    for (row, line) in cov.chunks_exact(w).enumerate() {
        let py = (y0 + row as i32) as f32;
        let mut current: Vec<usize> = Vec::new();
        let mut start: Option<(usize, u32)> = None;
        // 逐像素遍历，末尾补一个 0.0 哨兵（等价于原来的 `x == w` 分支）来收尾最后一条 span。
        // 输入坐标已在上面保证有限，故 `clamp` 与原 `.min(1.0).max(0.0)` 行为一致（无需处理 NaN）。
        for (x, v) in line.iter().copied().chain(std::iter::once(0.0)).enumerate() {
            let q = (v.clamp(0.0, 1.0) * QUANT as f32).round() as u32;
            match (start, q) {
                (None, 0) => {}
                (None, _) => start = Some((x, q)),
                (Some((_sx, sq)), q2) if q2 == sq => {}
                (Some((sx, sq)), _) => {
                    let span = CoverageSpan {
                        x: (x0 + sx as i32) as f32,
                        y: py,
                        width: (x - sx) as f32,
                        height: 1.0,
                        coverage: sq as f32 / QUANT as f32,
                    };
                    // 与上一行的同位置 / 同覆盖率条接上就拉高，否则新开一条。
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

/// 三角形两倍有向面积（符号无关紧要，调用方取绝对值）。
fn signed_area2(a: &Point, b: &Point, c: &Point) -> f32 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

/// 对凸多边形按 `x >= bound`（`keep_greater = true`）或 `x <= bound` 裁剪。
///
/// `axis = 0` 裁 x，`axis = 1` 裁 y。结果写进 `out`，与 `poly` 允许是同一块缓冲
/// （调用方按 `poly → tmp → poly` 交替使用）。
fn clip_axis(poly: &[Point], out: &mut Vec<Point>, axis: u8, bound: f32, keep_greater: bool) {
    out.clear();
    if poly.is_empty() {
        return;
    }
    let coord = |p: &Point| if axis == 0 { p.x } else { p.y };
    let dist = |p: &Point| {
        let d = coord(p) - bound;
        if keep_greater {
            d
        } else {
            -d
        }
    };
    for i in 0..poly.len() {
        let a = &poly[i];
        let b = &poly[(i + 1) % poly.len()];
        let da = dist(a);
        let db = dist(b);
        let a_in = da >= 0.0;
        let b_in = db >= 0.0;
        if a_in {
            out.push(*a);
        }
        if a_in != b_in {
            let t = da / (da - db);
            let mut p = *a;
            if axis == 0 {
                p.x = a.x + (b.x - a.x) * t;
                p.y = a.y + (b.y - a.y) * t;
            } else {
                p.y = a.y + (b.y - a.y) * t;
                p.x = a.x + (b.x - a.x) * t;
            }
            out.push(p);
        }
    }
}

/// 多边形绝对面积（鞋带公式）；顶点按裁剪顺序排列，凸多边形不会出现负面积抵消。
fn polygon_area(poly: &[Point]) -> f32 {
    if poly.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..poly.len() {
        let a = &poly[i];
        let b = &poly[(i + 1) % poly.len()];
        sum += a.x * b.y - b.x * a.y;
    }
    (sum * 0.5).abs()
}

/// SVG 轮廓级解析覆盖率。
///
/// 与 [`coverage_spans`] 的区别只在输入：那里是**已经三角化**的三角形汤，
/// 这里是**闭合轮廓**（`Segment` 展平后的折线）。渲染主路径仍然走三角形汤；本模块
/// 是图标几何的独立参照实现，用来验证填充规则 / 仿射变换在覆盖率层面的语义，
/// 并让以后把图标直接光栅化成覆盖率的改动有可对照的黄金值。
///
/// 量化与条合并**复用**本文件上方的 `QUANT` / `spans_from_coverage`，不存在第二份
/// AA 档数定义。纯 `std`，无 Skia / FreeType / 字体依赖。
pub mod svg_aa {
    use super::{clip_axis, spans_from_coverage, CoverageSpan, MAX_PIXELS};
    use crate::core::Point;

    /// SVG `fill-rule` 的覆盖率侧对应物。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SvgFillRule {
        /// 非零环绕：反向轮廓挖洞，同向重叠只算一次。
        NonZero,
        /// 奇偶：与轮廓方向无关，每穿过一条边翻转一次。
        EvenOdd,
    }

    /// 仿射变换 `[a, b, c, d, e, f]`：`x' = a·x + c·y + e`，`y' = b·x + d·y + f`。
    pub fn transform_point(t: [f32; 6], p: Point) -> Point {
        Point::new(
            t[0] * p.x + t[2] * p.y + t[4],
            t[1] * p.x + t[3] * p.y + t[5],
        )
    }

    /// 把若干闭合轮廓光栅化成解析覆盖率条。输入坐标是**像素空间**（变换之前）。
    ///
    /// 返回 `None` 只在几何非法（非有限坐标 / 超出单帧像素上限）时发生，语义与
    /// [`super::coverage_spans`] 一致：调用方应退回原几何。
    pub fn icon_coverage_spans(
        contours: &[Vec<Point>],
        rule: SvgFillRule,
        transform: [f32; 6],
    ) -> Option<Vec<CoverageSpan>> {
        let mapped: Vec<Vec<Point>> = contours
            .iter()
            .map(|c| c.iter().map(|&p| transform_point(transform, p)).collect())
            .collect();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for p in mapped.iter().flatten() {
            if !p.x.is_finite() || !p.y.is_finite() {
                return None;
            }
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        if !min_x.is_finite() {
            return Some(Vec::new());
        }
        let x0 = min_x.floor() as i32;
        let y0 = min_y.floor() as i32;
        let w = (max_x.ceil() as i32).saturating_sub(x0).max(0) as usize;
        let h = (max_y.ceil() as i32).saturating_sub(y0).max(0) as usize;
        if w == 0 || h == 0 || w.saturating_mul(h) > MAX_PIXELS {
            return None;
        }
        let mut cov = vec![0.0f32; w * h];
        match rule {
            SvgFillRule::NonZero => nonzero_area(&mapped, &mut cov, w, h, x0, y0),
            SvgFillRule::EvenOdd => evenodd_area(&mapped, &mut cov, w, h, x0, y0),
        }
        for v in &mut cov {
            // 有符号面积可能是负的（顺时针外轮廓）；取绝对值后钳到 [0,1]。
            // 多条同向轮廓重叠时 | winding | > 1，钳到 1 —— 与 GPU 上"填充一次"
            // 的视觉结果一致。
            *v = v.abs().clamp(0.0, 1.0);
        }
        Some(spans_from_coverage(&cov, w, h, x0, y0))
    }

    /// 非零环绕：逐轮廓、逐像素做 Sutherland–Hodgman 裁剪后取**有符号**面积。
    fn nonzero_area(
        contours: &[Vec<Point>],
        cov: &mut [f32],
        w: usize,
        h: usize,
        x0: i32,
        y0: i32,
    ) {
        let mut poly: Vec<Point> = Vec::with_capacity(16);
        let mut tmp: Vec<Point> = Vec::with_capacity(16);
        for contour in contours {
            if contour.len() < 3 {
                continue;
            }
            let (mut bx0, mut by0, mut bx1, mut by1) = (w as i32, h as i32, 0, 0);
            for p in contour {
                bx0 = bx0.min((p.x - x0 as f32).floor() as i32);
                by0 = by0.min((p.y - y0 as f32).floor() as i32);
                bx1 = bx1.max((p.x - x0 as f32).ceil() as i32);
                by1 = by1.max((p.y - y0 as f32).ceil() as i32);
            }
            for py in by0.max(0)..by1.min(h as i32) {
                for px in bx0.max(0)..bx1.min(w as i32) {
                    poly.clear();
                    poly.extend(
                        contour
                            .iter()
                            .map(|p| Point::new(p.x - x0 as f32, p.y - y0 as f32)),
                    );
                    clip_axis(&poly, &mut tmp, 0, px as f32, true);
                    clip_axis(&tmp, &mut poly, 0, (px + 1) as f32, false);
                    clip_axis(&poly, &mut tmp, 1, py as f32, true);
                    clip_axis(&tmp, &mut poly, 1, (py + 1) as f32, false);
                    let a = signed_area(&poly);
                    if a != 0.0 {
                        cov[py as usize * w + px as usize] += a;
                    }
                }
            }
        }
    }

    /// 奇偶：对每个像素的 y 区间按边端点切分，在中点求交点并按奇偶配对，
    /// 每段的宽度乘以 band 高度即为该像素的解析覆盖率（分段线性边在 band 内
    /// 交点顺序不变，因此结果是精确的，不是采样近似）。
    fn evenodd_area(
        contours: &[Vec<Point>],
        cov: &mut [f32],
        w: usize,
        h: usize,
        x0: i32,
        y0: i32,
    ) {
        let edges: Vec<(Point, Point)> = contours
            .iter()
            .filter(|c| c.len() >= 3)
            .flat_map(|c| {
                (0..c.len())
                    .map(|i| (c[i], c[(i + 1) % c.len()]))
                    .collect::<Vec<_>>()
            })
            .collect();
        for py in 0..h as i32 {
            for px in 0..w as i32 {
                let left = x0 as f32 + px as f32;
                let bottom = y0 as f32 + py as f32;
                let mut ys = vec![bottom, bottom + 1.0];
                for &(a, b) in &edges {
                    if (a.y - bottom).abs() < 1.0 {
                        if a.y > bottom && a.y < bottom + 1.0 {
                            ys.push(a.y);
                        }
                        if b.y > bottom && b.y < bottom + 1.0 {
                            ys.push(b.y);
                        }
                    }
                }
                ys.sort_by(|a, b| a.total_cmp(b));
                ys.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
                let mut area = 0.0f32;
                for band in ys.windows(2) {
                    let dy = band[1] - band[0];
                    if dy <= 0.0 {
                        continue;
                    }
                    let ym = (band[0] + band[1]) * 0.5;
                    let mut xs: Vec<f32> = Vec::new();
                    for &(a, b) in &edges {
                        let crosses = (a.y <= ym && b.y > ym) || (b.y <= ym && a.y > ym);
                        if crosses {
                            let t = (ym - a.y) / (b.y - a.y);
                            xs.push(a.x + (b.x - a.x) * t);
                        }
                    }
                    xs.sort_by(|a, b| a.total_cmp(b));
                    for pair in xs.chunks_exact(2) {
                        let lo = pair[0].max(left);
                        let hi = pair[1].min(left + 1.0);
                        if hi > lo {
                            area += (hi - lo) * dy;
                        }
                    }
                }
                cov[py as usize * w + px as usize] = area;
            }
        }
    }

    /// 多边形有符号面积（鞋带公式，符号保留 —— 非零环绕要靠它区分挖洞）。
    fn signed_area(poly: &[Point]) -> f32 {
        if poly.len() < 3 {
            return 0.0;
        }
        let mut sum = 0.0;
        for i in 0..poly.len() {
            let a = &poly[i];
            let b = &poly[(i + 1) % poly.len()];
            sum += a.x * b.y - b.x * a.y;
        }
        sum * 0.5
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn pt(x: f32, y: f32) -> Point {
            Point::new(x, y)
        }

        fn at(spans: &[CoverageSpan], x: i32, y: i32) -> f32 {
            spans
                .iter()
                .filter(|s| {
                    s.x as i32 <= x
                        && (s.x + s.width) as i32 > x
                        && s.y as i32 <= y
                        && (s.y + s.height) as i32 > y
                })
                .map(|s| s.coverage)
                .sum()
        }

        #[test]
        fn diagonal_contour_has_intermediate_levels_and_no_hard_jump() {
            // 斜率 3/8 的缓斜边：每一行穿过的像素覆盖率不同（45° 时全是 0.5，
            // 档数只有 1，测不出量化档是否被正确复用）；缓斜边也保证相邻像素
            // 之间没有"半像素直接跳到实色"的几何台阶。
            let c = vec![pt(0.0, 0.0), pt(8.0, 0.0), pt(8.0, 3.0)];
            let spans =
                icon_coverage_spans(&[c], SvgFillRule::NonZero, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
                    .expect("small geometry");
            let mid: Vec<f32> = spans
                .iter()
                .filter(|s| s.coverage > 0.02 && s.coverage < 0.98)
                .map(|s| s.coverage)
                .collect();
            assert!(mid.len() >= 7, "mid={mid:?}");
            let levels: std::collections::BTreeSet<i32> =
                mid.iter().map(|v| (v * 32.0).round() as i32).collect();
            assert!(levels.len() >= 7, "levels={levels:?}");
            // 斜边两侧逐行连续过渡：相邻像素覆盖率的最大台阶必须远小于 1。
            let mut max_step = 0.0f32;
            for y in 0..8 {
                for x in 0..7 {
                    let a = at(&spans, x, y);
                    let b = at(&spans, x + 1, y);
                    max_step = max_step.max((a - b).abs());
                }
            }
            assert!(max_step <= 0.6, "max_step={max_step}");
        }

        #[test]
        fn nonzero_hole_requires_opposite_winding_and_evenodd_does_not() {
            let outer = vec![pt(0.0, 0.0), pt(8.0, 0.0), pt(8.0, 8.0), pt(0.0, 8.0)];
            let hole_cw = vec![pt(2.0, 2.0), pt(2.0, 6.0), pt(6.0, 6.0), pt(6.0, 2.0)];
            let hole_ccw = vec![pt(2.0, 2.0), pt(6.0, 2.0), pt(6.0, 6.0), pt(2.0, 6.0)];
            let id = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            let nz = icon_coverage_spans(&[outer.clone(), hole_cw], SvgFillRule::NonZero, id)
                .expect("small geometry");
            assert!((at(&nz, 1, 4) - 1.0).abs() < 1e-6, "nz={nz:?}");
            assert!((at(&nz, 4, 4) - 0.0).abs() < 1e-6, "hole: {nz:?}");
            let nz_same =
                icon_coverage_spans(&[outer.clone(), hole_ccw.clone()], SvgFillRule::NonZero, id)
                    .expect("small geometry");
            assert!(
                (at(&nz_same, 4, 4) - 1.0).abs() < 1e-6,
                "same winding fills"
            );
            let eo = icon_coverage_spans(&[outer, hole_ccw], SvgFillRule::EvenOdd, id)
                .expect("small geometry");
            assert!((at(&eo, 1, 4) - 1.0).abs() < 1e-6);
            assert!((at(&eo, 4, 4) - 0.0).abs() < 1e-6, "evenodd hole: {eo:?}");
        }

        #[test]
        fn affine_transform_preserves_coverage_and_fill_rule() {
            let outer = vec![pt(0.0, 0.0), pt(8.0, 0.0), pt(8.0, 8.0), pt(0.0, 8.0)];
            let hole = vec![pt(2.0, 2.0), pt(2.0, 6.0), pt(6.0, 6.0), pt(6.0, 2.0)];
            let id = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            let base =
                icon_coverage_spans(&[outer.clone(), hole.clone()], SvgFillRule::NonZero, id)
                    .expect("small geometry");
            // 平移：覆盖率必须在平移后的像素上逐位相同。
            let moved = icon_coverage_spans(
                &[outer.clone(), hole.clone()],
                SvgFillRule::NonZero,
                [1.0, 0.0, 0.0, 1.0, 10.0, 7.0],
            )
            .expect("small geometry");
            assert_eq!(moved.len(), base.len());
            for (a, b) in base.iter().zip(moved.iter()) {
                assert_eq!((b.x - a.x, b.y - a.y), (10.0, 7.0));
                assert_eq!(b.coverage, a.coverage);
            }
            // 缩放 2×：内部像素仍是实色，洞仍然空。
            let scaled = icon_coverage_spans(
                &[outer, hole],
                SvgFillRule::NonZero,
                [2.0, 0.0, 0.0, 2.0, 0.0, 0.0],
            )
            .expect("small geometry");
            assert!((at(&scaled, 2, 8) - 1.0).abs() < 1e-6, "scaled={scaled:?}");
            assert!((at(&scaled, 8, 8) - 0.0).abs() < 1e-6);
        }

        #[test]
        fn triangle_soup_and_contour_entry_agree_on_a_triangle() {
            let tri = vec![pt(0.0, 0.0), pt(8.0, 0.0), pt(8.0, 8.0)];
            let via_triangles = super::super::coverage_spans(&tri).expect("small geometry");
            let via_contour =
                icon_coverage_spans(&[tri], SvgFillRule::NonZero, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
                    .expect("small geometry");
            assert_eq!(via_triangles, via_contour);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Point;

    fn tri(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> Vec<Point> {
        vec![
            Point::new(a[0], a[1]),
            Point::new(b[0], b[1]),
            Point::new(c[0], c[1]),
        ]
    }

    fn at(spans: &[CoverageSpan], x: i32, y: i32) -> f32 {
        spans
            .iter()
            .filter(|s| s.x as i32 == x && s.y as i32 == y)
            .map(|s| s.coverage)
            .sum()
    }

    #[test]
    fn empty_and_degenerate_inputs_are_empty() {
        assert_eq!(coverage_spans(&[]), Some(Vec::new()));
        let degenerate = tri([0.0, 0.0], [1.0, 1.0], [2.0, 2.0]);
        assert_eq!(coverage_spans(&degenerate), Some(Vec::new()));
    }

    #[test]
    fn unit_square_from_two_triangles_is_one_solid_span() {
        let mut t = tri([0.0, 0.0], [1.0, 0.0], [1.0, 1.0]);
        t.extend(tri([0.0, 0.0], [1.0, 1.0], [0.0, 1.0]));
        let spans = coverage_spans(&t).expect("small geometry");
        assert_eq!(spans.len(), 1, "two triangles tile one pixel");
        assert_eq!(spans[0].x, 0.0);
        assert_eq!(spans[0].y, 0.0);
        assert_eq!(spans[0].width, 1.0);
        assert_eq!(spans[0].height, 1.0);
        assert_eq!(spans[0].coverage, 1.0);
    }

    #[test]
    fn half_pixel_triangle_has_analytic_half_coverage() {
        let t = tri([0.0, 0.0], [1.0, 0.0], [0.0, 1.0]);
        let spans = coverage_spans(&t).expect("small geometry");
        assert_eq!(spans.len(), 1);
        assert!((spans[0].coverage - 0.5).abs() < 0.01, "{:?}", spans[0]);
    }

    #[test]
    fn diagonal_triangle_produces_many_intermediate_pixels() {
        // 8×8 方块的一半：旧 MSAA 路径只有 2–3 个中间覆盖像素；这里应当每个
        // 被对角线穿过的像素都有 0..1 之间的解析覆盖率。这就是图标边缘的等价输入。
        let t = tri([0.0, 0.0], [8.0, 0.0], [8.0, 8.0]);
        let spans = coverage_spans(&t).expect("small geometry");
        let mid = spans
            .iter()
            .filter(|s| s.coverage > 0.02 && s.coverage < 0.98)
            .count();
        assert!(
            mid >= 7,
            "expected >=7 intermediate spans, got {mid}: {spans:?}"
        );
    }

    #[test]
    fn union_of_overlapping_triangles_does_not_double_alpha() {
        let mut t = tri([0.0, 0.0], [1.0, 0.0], [1.0, 1.0]);
        t.extend(tri([0.0, 0.0], [1.0, 1.0], [0.0, 1.0]));
        t.extend(tri([0.25, 0.25], [0.75, 0.25], [0.5, 0.75]));
        let spans = coverage_spans(&t).expect("small geometry");
        assert!(spans.iter().all(|s| s.coverage <= 1.0));
        assert!((at(&spans, 0, 0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn output_is_deterministic_and_translation_equivariant() {
        let t = tri([0.0, 0.0], [6.0, 0.0], [3.0, 5.0]);
        let a = coverage_spans(&t).expect("small geometry");
        let b = coverage_spans(&t).expect("small geometry");
        assert_eq!(a, b);
        let shifted: Vec<Point> = t
            .iter()
            .map(|p| Point::new(p.x + 10.0, p.y + 7.0))
            .collect();
        let c = coverage_spans(&shifted).expect("small geometry");
        assert_eq!(c.len(), a.len());
        for (p, q) in a.iter().zip(c.iter()) {
            assert_eq!(q.x - p.x, 10.0);
            assert_eq!(q.y - p.y, 7.0);
            assert_eq!(q.coverage, p.coverage);
        }
    }

    #[test]
    fn huge_geometry_falls_back_to_msaa() {
        let t = tri([0.0, 0.0], [3000.0, 0.0], [0.0, 3000.0]);
        assert_eq!(coverage_spans(&t), None);
        let nan = tri([f32::NAN, 0.0], [1.0, 0.0], [0.0, 1.0]);
        assert_eq!(coverage_spans(&nan), None);
    }

    #[test]
    fn finite_coordinates_beyond_i32_fall_back_without_debug_overflow() {
        // 坐标全是有限数：截断到 i32 后 min = i32::MIN / max = i32::MAX，
        // 普通减法会溢出。必须走 None（回退 MSAA）而不是 panic / 回绕。
        let t = tri([-3.0e38, 0.0], [3.0e38, 0.0], [0.0, 3.0e38]);
        assert_eq!(coverage_spans(&t), None);
        let contour = vec![
            Point::new(-3.0e38, 0.0),
            Point::new(3.0e38, 0.0),
            Point::new(0.0, 3.0e38),
        ];
        assert_eq!(
            svg_aa::icon_coverage_spans(
                &[contour],
                svg_aa::SvgFillRule::NonZero,
                [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
            ),
            None
        );
    }

    #[test]
    fn interior_of_a_large_triangle_merges_into_few_spans() {
        let t = tri([0.0, 0.0], [20.0, 0.0], [0.0, 20.0]);
        let spans = coverage_spans(&t).expect("small geometry");
        // 斜边三角形没有可纵向合并的整块内部，但每条扫描行的实色部分仍合并成一条，
        // 所以总条数必须远小于 20×20 个像素。
        assert!(spans.len() < 80, "{spans:?}");
        assert!(spans.iter().any(|s| s.coverage > 0.99));
        assert!(spans.iter().any(|s| s.coverage > 0.02 && s.coverage < 0.98));
    }
}
