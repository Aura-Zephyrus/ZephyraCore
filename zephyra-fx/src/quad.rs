//! `DisplayList` → 顶点流的**有序并行**展开层。
//!
//! # 职责
//!
//! 本模块按原路径再导出 [`zephyra_vector::quad`] 的全部公开项，唯一新增的是
//! [`crate::quad::expand_parallel`] / [`crate::quad::expand_translated_parallel`]：
//! 把命令流切成**互不相交**的连续区间，交给
//! [`zephyra_core::parallel::ParallelRuntime::par_map_ordered`] 展开，再**严格按
//! 区间顺序**合并。
//!
//! # 两条硬约束
//!
//! 1. **逐字节相等**：并行展开的 [`crate::quad::QuadBatch`] 与串行
//!    `zephyra_vector::quad::expand` 的每一段顶点、每一条 [`crate::quad::DrawRun`]、
//!    每一笔 [`crate::quad::RenderReport`] 统计都完全一致。合批 / run 的相邻
//!    合并状态在边界上会「接上」，见 `merge` 里的注释。
//! 2. **worker 绝不碰 atlas**：闭包只拿到 `&DisplayList`、尺寸、平移、一个
//!    只读的 `is_registered` 谓词和一段下标区间。worker 把顶点写进**私有**
//!    `Scratch`，纹理绑定 / 图集上传全部留给后端 commit 阶段（单线程）。
//!
//! 兼容入口 [`crate::quad::expand`] / [`crate::quad::expand_translated`] 保持原
//! 签名（不要求 `Sync`），直接委托给串行实现，因此现有宿主无需改动。要启用
//! 并行，由框架的帧管线持有 [`zephyra_core::parallel::ParallelRuntime`] 并调用
//! [`crate::quad::expand_translated_parallel`]。

use std::ops::Range;
use std::rc::Rc;

use zephyra_core::parallel::ParallelRuntime;
use zephyra_vector::core::Point;
use zephyra_vector::filter::BlendMode;
use zephyra_vector::paint::DisplayList;

pub use zephyra_vector::quad::{
    expand_indices, expand_indices_with_paths, expand_indices_with_paths_into, expand_into,
    expand_range_translated_into, expand_translated_into, intersect, kind, kind_thresholds,
    shift_rect, shrink, DrawRun, QuadBatch, RenderReport, Scratch, ScratchCaps, Vertex, AA_BAND,
    INDICES, SKIA_A8_MODE, SKIA_LCD16_MODE,
};

/// 兼容串行入口：与 `zephyra_vector::quad::expand` 逐字节相同。
///
/// 不在这里起线程池 —— 并行是**显式选择**（[`expand_parallel`]），默认路径
/// 的语义与时序必须一字不变。
pub fn expand(
    list: &DisplayList,
    size: (u32, u32),
    is_registered: impl Fn(&str) -> bool,
) -> QuadBatch {
    zephyra_vector::quad::expand(list, size, is_registered)
}

/// [`expand`] 的平移版本（兼容串行入口）。
pub fn expand_translated(
    list: &DisplayList,
    size: (u32, u32),
    is_registered: impl Fn(&str) -> bool,
    translate: Point,
) -> QuadBatch {
    zephyra_vector::quad::expand_translated(list, size, is_registered, translate)
}

/// [`expand`] 的并行版本：`list` 被切成互不相交的连续区间，按序展开、按序合并。
///
/// `rt` 由宿主 / 帧管线持有（见 `render_frame.set_parallel(options)`）。未启用
/// 并行、节点数不足 [`ParallelRuntime::min_nodes`]、或列表里出现
/// `PushClip` / `PopClip`（裁剪状态跨命令、无法安全切开）时，自动退化为串行
/// `zephyra_vector::quad::expand_translated` —— 结果同样逐字节相同。
///
/// `is_registered` 是只读谓词，worker 只调用它、不写任何纹理 / 图集状态。
/// 因此它必须 `Sync`（会被多个线程同时借用）。
pub fn expand_parallel(
    list: &DisplayList,
    size: (u32, u32),
    is_registered: &(dyn Fn(&str) -> bool + Sync),
    translate: Point,
    rt: &ParallelRuntime,
) -> QuadBatch {
    let len = list.len();
    // 串行走同一份权威实现：任何一个未能覆盖的状态（裁剪栈）或太小的工作量
    // 都不进并行路径，既保证字节相等，也避免小帧白付调度成本。
    if !rt.enabled() || len < rt.min_nodes() || has_clip_commands(list) {
        return zephyra_vector::quad::expand_translated(list, size, is_registered, translate);
    }

    let ranges = disjoint_ranges(len, rt.workers());
    let parts = rt.par_map_ordered(ranges.len(), |i| {
        expand_range(list, size, is_registered, translate, ranges[i].clone())
    });
    merge(parts)
}

/// [`expand_parallel`] 的零平移常用入口。
pub fn expand_translated_parallel(
    list: &DisplayList,
    size: (u32, u32),
    is_registered: &(dyn Fn(&str) -> bool + Sync),
    translate: Point,
    rt: &ParallelRuntime,
) -> QuadBatch {
    expand_parallel(list, size, is_registered, translate, rt)
}

/// 把 `[0, len)` 切成 `count` 段**连续、互不相交、恰好铺满**的区间。
///
/// `count <= len` 时每段至少一个下标；尾段多分若干个余数，长度最多差 1。
fn disjoint_ranges(len: usize, count: usize) -> Vec<Range<usize>> {
    if len == 0 {
        return Vec::new();
    }
    let count = count.max(1).min(len);
    let base = len / count;
    let rem = len % count;
    let mut out = Vec::with_capacity(count);
    let mut start = 0usize;
    for i in 0..count {
        let end = start + base + usize::from(i < rem);
        out.push(start..end);
        start = end;
    }
    debug_assert_eq!(start, len);
    out
}

/// `PushClip` / `PopClip` 会维护一个跨命令的裁剪栈，而
/// `expand_range_translated_into` 只展开区间内的命令（区间外的命令连状态更新
/// 一并跳过）。切开这类列表会丢裁剪状态，所以整帧退回串行。
fn has_clip_commands(list: &DisplayList) -> bool {
    use zephyra_vector::paint::Command;
    list.iter()
        .any(|item| matches!(item.command, Command::PushClip(_) | Command::PopClip))
}

/// 一个区间展开后的**可跨线程搬运**结果。
///
/// `Rc<str>` 不是 `Send`，所以 worker 里的纹理名先降级成 `String`，合并阶段
/// 在主线程上重新驻留成 `Rc<str>`（与串行 `Scratch::intern` 出的值逐字节相同）。
#[derive(Debug, Default)]
struct RangeBatch {
    solid: Vec<Vertex>,
    images: Vec<Vertex>,
    paths: Vec<Vertex>,
    /// `(纹理名, 顶点数)`，顺序与串行 `QuadBatch::batches` 一致。
    batches: Vec<(String, u32)>,
    /// 每一批的混合模式（用于跨区间边界接力合批）。
    batch_blends: Vec<BlendMode>,
    runs: Vec<RangeRun>,
    /// 本区间内 solid / images 段的终点（`scratch.runs()` 里的 `first_vertex`
    /// 已经加过这两个局部基址，合并时必须先减掉再换全局基址）。
    image_first: u32,
    path_first: u32,
    report: RenderReport,
}

/// 段内偏移的 run（`first` 相对本区间的同类顶点段）。
#[derive(Debug)]
struct RangeRun {
    /// 0 = solid，1 = image，2 = path。
    class: u8,
    first: u32,
    count: u32,
    texture: Option<String>,
    blend: BlendMode,
    commands: u32,
}

/// worker 主体：一段连续区间 → 私有缓冲，绝不接触共享状态。
fn expand_range(
    list: &DisplayList,
    size: (u32, u32),
    is_registered: &(dyn Fn(&str) -> bool + Sync),
    translate: Point,
    range: Range<usize>,
) -> RangeBatch {
    let mut scratch = Scratch::new();
    let report = expand_range_translated_into(
        list,
        size,
        is_registered,
        translate,
        Some(range),
        &mut scratch,
    );

    // `DrawRun` 不存 class，但顶点段是 append-only 的：用段内起点即可反推。
    let image_first = scratch.image_first;
    let path_first = scratch.path_first;
    let runs = scratch
        .runs()
        .iter()
        .map(|r| {
            let class = if r.first_vertex < image_first {
                0
            } else if r.first_vertex < path_first {
                1
            } else {
                2
            };
            RangeRun {
                class,
                first: r.first_vertex,
                count: r.vertex_count,
                texture: r.texture.as_deref().map(str::to_owned),
                blend: r.blend,
                commands: r.commands,
            }
        })
        .collect();

    // 批边界只在「image run 的纹理 / 混合模式变化」时推进；solid / path run
    // 不打断串行 `open` 状态，所以这里也跳过它们。
    let mut batch_blends = Vec::new();
    let mut current: Option<(&str, BlendMode)> = None;
    for run in scratch.runs() {
        let Some(name) = run.texture.as_deref() else {
            continue;
        };
        if current != Some((name, run.blend)) {
            current = Some((name, run.blend));
            batch_blends.push(run.blend);
        }
    }

    RangeBatch {
        solid: scratch.solid,
        images: scratch.images,
        paths: scratch.paths,
        batches: scratch
            .batches
            .iter()
            .map(|(name, count)| (name.to_string(), *count))
            .collect(),
        batch_blends,
        runs,
        image_first,
        path_first,
        report,
    }
}

/// 与 [`zephyra_vector::quad`] 里的 `push_run` 同规则：只合并**相邻**且同类、
/// 同纹理、同混合模式的段。class 不能省 —— solid 段尾与 image 段首在合并流
/// 里可能恰好相邻，但绘制顺序不同，合进去会让图像盖住后画的实心。
fn push_run(
    out: &mut Vec<(u8, DrawRun)>,
    class: u8,
    first: u32,
    count: u32,
    texture: Option<Rc<str>>,
    blend: BlendMode,
    commands: u32,
) {
    if count == 0 {
        return;
    }
    if let Some((last_class, last)) = out.last_mut() {
        if *last_class == class
            && last.end() == first
            && last.blend == blend
            && last.texture.as_deref() == texture.as_deref()
        {
            last.vertex_count += count;
            last.commands += commands;
            return;
        }
    }
    out.push((
        class,
        DrawRun {
            first_vertex: first,
            vertex_count: count,
            texture,
            blend,
            commands,
        },
    ));
}

/// 严格按区间顺序合并，产出与串行 `expand` 逐字节相同的 `QuadBatch`。
fn merge(parts: Vec<RangeBatch>) -> QuadBatch {
    let n = parts.len();
    let total_solid: usize = parts.iter().map(|p| p.solid.len()).sum();
    let total_images: usize = parts.iter().map(|p| p.images.len()).sum();

    // 段内各类的累计前缀：第 k 段的顶点要加它才算合并流里的偏移。
    let mut cum_solids = Vec::with_capacity(n);
    let mut cum_images = Vec::with_capacity(n);
    let mut cum_paths = Vec::with_capacity(n);
    let (mut cs, mut ci, mut cp) = (0usize, 0usize, 0usize);
    for p in &parts {
        cum_solids.push(cs);
        cum_images.push(ci);
        cum_paths.push(cp);
        cs += p.solid.len();
        ci += p.images.len();
        cp += p.paths.len();
    }

    let mut solid = Vec::with_capacity(total_solid);
    let mut images = Vec::with_capacity(total_images);
    let mut paths: Vec<Vertex> = Vec::with_capacity(cp);
    for p in &parts {
        solid.extend_from_slice(&p.solid);
        images.extend_from_slice(&p.images);
        paths.extend_from_slice(&p.paths);
    }

    // 图像分批：跨区间边界时，只有**本段第一批**可能接上前一段的最后一批
    // （段内后续批在段内已经因纹理 / 混合模式变化切开）。串行 `open` 不因
    // 实心 / 路径命令而重置，所以中间隔了别的图元也照样接。
    let mut merged_batches: Vec<(Rc<str>, u32, BlendMode)> = Vec::new();
    for p in &parts {
        for (bi, (name, count)) in p.batches.iter().enumerate() {
            let blend = p.batch_blends.get(bi).copied().unwrap_or_default();
            let name: Rc<str> = Rc::from(name.as_str());
            if bi == 0 {
                if let Some(last) = merged_batches.last_mut() {
                    if last.0.as_ref() == name.as_ref() && last.2 == blend {
                        last.1 += *count;
                        continue;
                    }
                }
            }
            merged_batches.push((name, *count, blend));
        }
    }
    let batches: Vec<(Rc<str>, u32)> = merged_batches
        .into_iter()
        .map(|(name, count, _)| (name, count))
        .collect();

    // runs：先按类基址 + 前缀换算到合并流坐标，再用与串行一致的相邻规则合并。
    // 合并流的三段布局是 solid → images → paths，基址与 `QuadBatch::flatten`
    // 相同，否则 backend 按 runs 定位会画错段。
    let mut merged_runs: Vec<(u8, DrawRun)> = Vec::new();
    for (k, p) in parts.iter().enumerate() {
        for r in &p.runs {
            // `scratch.runs()` 的偏移已经含本区间的类基址；先还原成段内偏移，
            // 再换成合并流的全局基址 + 同类前缀。直接加全局基址会重复计算。
            let (local_first, base, prefix) = match r.class {
                0 => (r.first, 0usize, cum_solids[k]),
                1 => (r.first - p.image_first, total_solid, cum_images[k]),
                _ => (
                    r.first - p.path_first,
                    total_solid + total_images,
                    cum_paths[k],
                ),
            };
            let first = local_first + (base + prefix) as u32;
            let texture = r.texture.as_deref().map(Rc::from);
            push_run(
                &mut merged_runs,
                r.class,
                first,
                r.count,
                texture,
                r.blend,
                r.commands,
            );
        }
    }
    let runs = merged_runs.into_iter().map(|(_, r)| r).collect();

    // 报告：逐项求和；`image_batches` 取合并后的批数（跨边界合批后必须比各段
    // 之和少），`vertex_bytes` / `reallocated` / `atlas_revision` 沿用 `absorb`
    // 的语义；顶点上传发生在后端 commit 阶段，这里恒为 0。
    let mut report = RenderReport::default();
    for p in &parts {
        let r = p.report;
        report.quads += r.quads;
        report.skipped += r.skipped;
        report.unimplemented_filters += r.unimplemented_filters;
        report.unimplemented_blends += r.unimplemented_blends;
        report.offscreen_passes += r.offscreen_passes;
        report.refraction_passes += r.refraction_passes;
        report.lens_passes += r.lens_passes;
        report.backdrop_blur_passes += r.backdrop_blur_passes;
        report.reallocated |= r.reallocated;
        report.vertex_bytes = report.vertex_bytes.max(r.vertex_bytes);
        report.atlas_revision = r.atlas_revision;
        report.missing_textures += r.missing_textures;
        report.path_triangles += r.path_triangles;
        report.unhandled_custom += r.unhandled_custom;
        report.custom_passes += r.custom_passes;
    }
    report.image_batches = batches.len();

    QuadBatch {
        solid,
        images,
        paths,
        batches,
        runs,
        report,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disjoint_ranges_cover_exactly_once() {
        for len in 1..40 {
            for workers in 1..12 {
                let ranges = disjoint_ranges(len, workers);
                assert!(ranges.len() <= workers.max(1));
                assert_eq!(ranges.first().map(|r| r.start), Some(0));
                assert_eq!(ranges.last().map(|r| r.end), Some(len));
                for pair in ranges.windows(2) {
                    assert_eq!(pair[0].end, pair[1].start, "区间必须首尾相接、不重不漏");
                    assert!(pair[0].start < pair[0].end);
                }
                let mut seen = vec![0usize; len];
                for r in &ranges {
                    for i in r.clone() {
                        seen[i] += 1;
                    }
                }
                assert!(seen.iter().all(|&n| n == 1));
            }
        }
    }

    #[test]
    fn push_run_merges_only_adjacent_same_class_and_key() {
        let mut out = Vec::new();
        let tex: Rc<str> = Rc::from("t");
        push_run(&mut out, 0, 0, 4, None, BlendMode::default(), 1);
        push_run(&mut out, 0, 4, 4, None, BlendMode::default(), 1);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].1.vertex_count, 8);
        assert_eq!(out[0].1.commands, 2);

        // 跨类即使顶点相邻也不能合并（solid 尾恰接 image 首）。
        push_run(
            &mut out,
            1,
            8,
            4,
            Some(tex.clone()),
            BlendMode::default(),
            1,
        );
        assert_eq!(out.len(), 2);

        // 同类、同纹理、同混合但中间断开 → 新段。
        push_run(
            &mut out,
            1,
            16,
            4,
            Some(tex.clone()),
            BlendMode::default(),
            1,
        );
        assert_eq!(out.len(), 3);

        // 同类、相邻、同纹理但混合模式不同 → 新段。
        push_run(&mut out, 1, 20, 4, Some(tex), BlendMode::Multiply, 1);
        assert_eq!(out.len(), 4);
    }
}
