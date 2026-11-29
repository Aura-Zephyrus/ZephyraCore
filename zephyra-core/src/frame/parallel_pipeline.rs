//! 真正的两阶段帧管线（WP3-CORE）。
//!
//! # 为什么需要这个文件
//!
//! [`crate::paint::render`] 不能在 worker 线程里跑：它沿树递归时会借到
//! `Node::glyph_quads`（`RefCell`），而 [`crate::context::Context`] 持有
//! `&RefCell<dyn TextRender>`（字形图集写入）。两者都 `!Sync`，把它们挪进
//! `rayon` 闭包连编译都过不了。
//!
//! 于是这里把绘制趟切成三段：
//!
//! 1. **Prepare（主线程，串行）**：复刻绘制趟的遍历顺序，在**主线程**完成所有
//!    需要 `!Sync` 访问的工作——文本整形 + 字形图集写入、tooltip 浮层整形、
//!    图集 revision 收敛。产出只读、跨线程安全的 [`FramePlan`]。
//! 2. **Parallel（rayon，严格有序）**：worker 只读 `&FramePlan`，按计划顺序把
//!    几何 / 装饰 / 图标三角化 / 字形四边形组装成 [`Fragment`]。worker 不碰
//!    图集、不碰 `Node`、不碰 `Context`。
//! 3. **Commit（主线程，串行）**：按计划顺序拼接片段、清脏、产出 FrameOutcome。
//!
//! # 为什么逐字复刻而不是调用 `paint::render`
//!
//! 字节等价是本模块的硬契约：`set_debug_paint_oracle(true)` 会把并行结果和
//! 一次全新的全量串行重绘逐字节比较。因此这里的算术顺序、命令产生顺序、
//! `order` 递增时机都必须与 `paint::render_rec` **逐行对齐**——任何一处
//! “看起来等价”的改写都会被 oracle 当场抓住。
//!
//! 反过来，`paint.rs` 里的那些私有机制（每帧整形缓存、渐进栅格化预算）不能
//! 从本模块直接调用，所以这里用完全相同的输入与算法在 `local` 子模块里
//! 重建了一份；它们的可见行为一致，因而两条路径产出同一份 DisplayList。

use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::context::Context;
use crate::core::{Color, Point, Rect};
use crate::decoration::Decorations;
use crate::filter::{BlendMode, FilterChain};
use crate::icon::IconSet;
use crate::node::Node;
use crate::paint::{Command, DisplayList, GlyphQuad, Item, Layer, SortKey, TextureRef, Vertex};
use crate::text::{ShapedText, TextRender, TextStyle};
use crate::tooltip::TooltipTarget;

/// 曲线展平容差（DIP）。与 `paint.rs` 的 `FLATTEN_TOLERANCE` 同值——两者必须
/// 同步修改，否则并行路径的图标顶点会与串行路径逐位不同。
const FLATTEN_TOLERANCE: f32 = 0.25;

/// 图集 revision 收敛的最大重跑次数。与 `paint::render_stable` 的上限一致。
const MAX_STABLE_PASSES: usize = 4;

/// 调试用故障注入，用来证明 oracle 与 panic 回退真的会生效。
///
/// 注入入口只在 `debug_assertions` 下由 `RenderFrame` 暴露；正式构建里走
/// [`Self::None`]，相关分支被优化掉。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ParallelFault {
    /// 不注入。
    #[default]
    None,
    /// 第 `task` 个片段在 worker 里 panic 一次（验证串行回退）。
    PanicOnce { task: usize },
    /// 第 `task` 个片段被改坏一次（验证 oracle 硬门）。
    CorruptOnce { task: usize },
}

/// 绘制趟沿树传递的状态快照（对应 `paint::PaintState`）。
#[derive(Debug, Clone, Copy, PartialEq)]
struct StateSnapshot {
    opacity: f32,
    translate: Point,
    layer: Layer,
}

impl StateSnapshot {
    const ROOT: Self = Self {
        opacity: 1.0,
        translate: Point::ZERO,
        layer: Layer::Content,
    };

    fn descend(&self, node: &Node, ctx: Context<'_>) -> Self {
        let own = node.opacity(ctx);
        let own = if own.is_finite() { own } else { 1.0 };
        let opacity = self.opacity * own;
        let base_translate = if node.position(ctx) == crate::layout::Position::Root {
            Point::ZERO
        } else {
            self.translate
        };
        let (tx, ty) = (
            base_translate.x + node.translate_x(ctx),
            base_translate.y + node.translate_y(ctx),
        );
        let layer = crate::visual::effective_layer(node, ctx).unwrap_or(self.layer);
        Self {
            opacity: if opacity.is_finite() {
                opacity.clamp(0.0, 1.0)
            } else {
                1.0
            },
            translate: if tx.is_finite() && ty.is_finite() {
                Point::new(tx, ty)
            } else {
                base_translate
            },
            layer,
        }
    }

    fn descend_children(&self, node: &Node, ctx: Context<'_>) -> Self {
        let scroll = node.scroll_offset(ctx);
        if scroll.x == 0.0 && scroll.y == 0.0 {
            return *self;
        }
        Self {
            translate: Point::new(self.translate.x - scroll.x, self.translate.y - scroll.y),
            ..*self
        }
    }
}

/// 节点自身的绘制变换快照（对应 `paint::NodeDraw`）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DrawSnapshot {
    offset: Point,
    scale: Point,
    center: Point,
}

impl DrawSnapshot {
    fn new(node: &Node, offset: Point, ctx: Context<'_>) -> Self {
        let r = node.rect();
        Self {
            offset,
            scale: Point::new(node.scale_x(ctx), node.scale_y(ctx)),
            center: Point::new(r.x + r.width * 0.5, r.y + r.height * 0.5),
        }
    }

    fn is_identity(&self) -> bool {
        self.offset.x == 0.0 && self.offset.y == 0.0 && self.scale.x == 1.0 && self.scale.y == 1.0
    }

    fn point(&self, p: Point) -> Point {
        if self.is_identity() {
            return p;
        }
        Point::new(
            (p.x - self.center.x) * self.scale.x + self.center.x + self.offset.x,
            (p.y - self.center.y) * self.scale.y + self.center.y + self.offset.y,
        )
    }

    fn rect(&self, r: Rect) -> Rect {
        if self.is_identity() {
            return r;
        }
        let p = self.point(Point::new(r.x, r.y));
        Rect::new(p.x, p.y, r.width * self.scale.x, r.height * self.scale.y)
    }

    fn scalar(&self, v: f32) -> f32 {
        if self.is_identity() {
            v
        } else {
            v * self.scale.x.min(self.scale.y)
        }
    }
}

/// 一个已准备好的绘制步骤。
///
/// 所有字段都是拥有所有权或 `Copy` 的 `Send + Sync` 数据：worker 只借 `&self`。
/// `order` 已经在 prepare 阶段按 `paint::render_rec` 的顺序分配好，因此并行
/// 展开后拼接起来的列表与串行列表逐字节一致。
#[derive(Debug, Clone)]
pub(crate) enum PlanStep {
    /// 背景 / 描边 / 滤镜 / 装饰合成的一条 Quad。
    Quad {
        key: SortKey,
        rect: Rect,
        radius: f32,
        shape: crate::core::CornerShape,
        fill: Color,
        stroke: Option<(Color, f32)>,
        filter: FilterChain,
        blend: BlendMode,
        decorations: Decorations,
    },
    /// 位图。
    Image {
        key: SortKey,
        texture: TextureRef,
        src: Option<crate::core::UvRect>,
        dst: Rect,
        radius: f32,
        shape: crate::core::CornerShape,
        tint: Color,
        filter: FilterChain,
        blend: BlendMode,
    },
    /// 图标：worker 线程做 viewBox 映射、展平、三角化与顶点变换。
    Icon {
        key: SortKey,
        name: String,
        rect: Rect,
        draw: DrawSnapshot,
        fill: Color,
        filter: FilterChain,
        blend: BlendMode,
    },
    /// 动态路径：不再有独立的 worker 步骤 —— prepare 阶段直接调用共享的
    /// `paint::line_coverage::premultiplied_path_commands` 预烘焙，并以 `Ready`
    /// 步骤承载每条覆盖率分组命令（见 `plan_rec`）。这样每条命令都占一个
    /// 独立 order 槽，与串行 `render_rec` 的 `next_order` 次数严格对齐。
    /// 文本：整形与图集写入已在主线程完成，worker 只组装命令。
    Text {
        key: SortKey,
        atlas: TextureRef,
        glyphs: Arc<[GlyphQuad]>,
        offset: Point,
        color: Color,
        filter: FilterChain,
        blend: BlendMode,
    },
    /// 外部渲染源。
    Custom {
        key: SortKey,
        bounds: Rect,
        source: crate::paint::RenderSource,
        filter: FilterChain,
        blend: BlendMode,
    },
    /// 裁剪进入。
    PushClip { key: SortKey, rect: Rect },
    /// 裁剪退出。
    PopClip { key: SortKey },
    /// 浮层（tooltip）等已经在主线程生成好的命令。
    Ready(Item),
}

impl PlanStep {
    /// 在 worker 线程展开为一条绘制命令。
    fn expand(&self, icons: Option<&'static IconSet>) -> Option<Item> {
        let item = match self {
            Self::Quad {
                key,
                rect,
                radius,
                shape,
                fill,
                stroke,
                filter,
                blend,
                decorations,
            } => Item {
                key: *key,
                command: Command::Quad {
                    rect: *rect,
                    radius: crate::core::CornerRadius { radius: *radius },
                    shape: *shape,
                    fill: *fill,
                    stroke: *stroke,
                    filter: filter.clone(),
                    blend: *blend,
                    decorations: *decorations,
                },
            },
            Self::Image {
                key,
                texture,
                src,
                dst,
                radius,
                shape,
                tint,
                filter,
                blend,
            } => Item {
                key: *key,
                command: Command::Image {
                    texture: texture.clone(),
                    src: *src,
                    dst: *dst,
                    radius: crate::core::CornerRadius { radius: *radius },
                    shape: *shape,
                    tint: *tint,
                    filter: filter.clone(),
                    blend: *blend,
                },
            },
            Self::Icon {
                key,
                name,
                rect,
                draw,
                fill,
                filter,
                blend,
            } => {
                let set = icons?;
                let cmd = expand_icon(name, *rect, *draw, *fill, filter, *blend, set)?;
                Item {
                    key: *key,
                    command: cmd,
                }
            }
            Self::Text {
                key,
                atlas,
                glyphs,
                offset,
                color,
                filter,
                blend,
            } => Item {
                key: *key,
                command: Command::Text {
                    atlas: atlas.clone(),
                    glyphs: glyphs.clone(),
                    offset: *offset,
                    color: *color,
                    filter: filter.clone(),
                    blend: *blend,
                },
            },
            Self::Custom {
                key,
                bounds,
                source,
                filter,
                blend,
            } => Item {
                key: *key,
                command: Command::Custom {
                    bounds: *bounds,
                    source: source.clone(),
                    resource_key: None,
                    filter: filter.clone(),
                    blend: *blend,
                },
            },
            Self::PushClip { key, rect } => Item {
                key: *key,
                command: Command::PushClip(*rect),
            },
            Self::PopClip { key } => Item {
                key: *key,
                command: Command::PopClip,
            },
            Self::Ready(item) => item.clone(),
        };
        Some(item)
    }
}

/// worker 产出的有序片段。
#[derive(Debug, Default)]
pub(crate) struct Fragment {
    items: Vec<Item>,
}

/// 不可变的帧计划快照。
///
/// `FramePlan` 只在 prepare 阶段构造一次，随后被所有 worker 以 `&self` 共享。
/// 它不含 `Node`、`Context`、`RefCell`、`Cell` 或任何图集句柄的可变引用。
pub(crate) struct FramePlan {
    steps: Vec<PlanStep>,
    icons: Option<&'static IconSet>,
    ranges: Vec<Range<usize>>,
    /// prepare 结束时的图集版本；commit 阶段只记录、不人为推进。
    atlas_revision: u64,
    /// 工作量低于上层的 `min_nodes` 阈值：本帧展开走串行（与 fx 顶点展开
    /// 的回退口径一致），但 prepare / commit 三段结构不变。
    use_serial: bool,
    fault: ParallelFault,
    fault_armed: Arc<AtomicUsize>,
}

impl std::fmt::Debug for FramePlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FramePlan")
            .field("steps", &self.steps.len())
            .field("tasks", &self.ranges.len())
            .field("icons", &self.icons.is_some())
            .field("atlas_revision", &self.atlas_revision)
            .field("use_serial", &self.use_serial)
            .field("fault", &self.fault)
            .finish()
    }
}

impl FramePlan {
    /// 片段数量（也就是交给 `par_map_ordered` 的任务数）。
    pub(crate) fn task_count(&self) -> usize {
        self.ranges.len()
    }

    /// prepare 结束时的图集修订号。
    pub(crate) fn atlas_revision(&self) -> u64 {
        self.atlas_revision
    }

    /// 工作量不足阈值时本帧展开是否走串行。
    pub(crate) fn use_serial(&self) -> bool {
        self.use_serial
    }
}

/// 复制 `paint::transform_vertices` 的顶点变换。
#[inline]
fn transform_vertices(vertices: &Arc<[Vertex]>, draw: DrawSnapshot) -> Arc<[Vertex]> {
    if draw.is_identity() {
        return vertices.clone();
    }
    Arc::from(
        vertices
            .iter()
            .map(|v| Vertex {
                position: draw.point(v.position),
                uv: v.uv,
            })
            .collect::<Vec<Vertex>>(),
    )
}

/// 复制 `paint::icon_command` 的整个几何链（worker 侧执行）。
fn expand_icon(
    name: &str,
    rect: Rect,
    draw: DrawSnapshot,
    fill: Color,
    filter: &FilterChain,
    blend: BlendMode,
    set: &'static IconSet,
) -> Option<Command> {
    let icon = set.get(name);
    if icon.is_empty() {
        return None;
    }
    let (vx, vy, vw, vh) = icon.view_box;
    if vw <= 0.0 || vh <= 0.0 {
        return None;
    }
    if let Some((vertices, _triangles)) = set.cached_mesh(icon, rect) {
        if vertices.is_empty() {
            return None;
        }
        return Some(Command::Path {
            vertices: transform_vertices(&vertices, draw),
            fill,
            filter: filter.clone(),
            blend,
        });
    }
    let scale = (rect.width / vw).min(rect.height / vh);
    let w = vw * scale;
    let h = vh * scale;
    let ox = rect.x + (rect.width - w) * 0.5 - vx * scale;
    let oy = rect.y + (rect.height - h) * 0.5 - vy * scale;
    let map = |p: Point| Point::new(ox + p.x * scale, oy + p.y * scale);
    let flat = crate::geom::flatten(&icon.segments, FLATTEN_TOLERANCE);
    if flat.is_empty() {
        return None;
    }
    let contours: Vec<crate::geom::Contour> = flat
        .into_iter()
        .map(|c| crate::geom::Contour::new(c.points().iter().copied().map(map).collect()))
        .filter(|c| c.is_fillable())
        .collect();
    if contours.is_empty() {
        return None;
    }
    let rule = match icon.paint.rule {
        crate::icon::FillRule::NonZero => crate::geom::FillRule::NonZero,
        crate::icon::FillRule::EvenOdd => crate::geom::FillRule::EvenOdd,
    };
    let mesh = crate::geom::triangulate(&contours, rule).ok()?;
    if mesh.vertices.is_empty() {
        return None;
    }
    let vertices = set.cache_mesh(icon, rect, mesh);
    Some(Command::Path {
        vertices: transform_vertices(&vertices, draw),
        fill,
        filter: filter.clone(),
        blend,
    })
}

/// 为一次 `par_map_ordered` 准备「连续片段」分区。
///
/// 计划步骤的天然顺序就是绘制趟的 DFS 顺序，因此按连续区间切分既满足“任务按
/// 独立子树 / 连续区间划分”，又能保证拼接后与串行顺序完全一致。
fn partition(len: usize, workers: usize) -> Vec<Range<usize>> {
    if len == 0 {
        return Vec::new();
    }
    let chunk = (len / workers.max(1).saturating_mul(4)).max(1);
    (0..len)
        .step_by(chunk)
        .map(|start| start..(start + chunk).min(len))
        .collect()
}

/// 展开单个连续片段。worker 只会调用这个函数，且只读 `&FramePlan`。
pub(crate) fn expand_one(plan: &FramePlan, index: usize) -> Fragment {
    let mut fragment = Fragment::default();
    let range = &plan.ranges[index];
    for step in &plan.steps[range.clone()] {
        if let Some(item) = step.expand(plan.icons) {
            fragment.items.push(item);
        }
    }
    match plan.fault {
        ParallelFault::None => {}
        ParallelFault::PanicOnce { task } => {
            if task == index && plan.fault_armed.swap(0, Ordering::SeqCst) == 1 {
                panic!("WP3-CORE: injected worker panic (test fault)");
            }
        }
        ParallelFault::CorruptOnce { task } => {
            if task == index && plan.fault_armed.swap(0, Ordering::SeqCst) == 1 {
                corrupt(&mut fragment);
            }
        }
    }
    fragment
}

/// 把某个片段的第一条命令改坏（仅用于证明 oracle 是硬门）。
fn corrupt(fragment: &mut Fragment) {
    if let Some(item) = fragment.items.first_mut() {
        if let Command::Quad { fill, .. } = &mut item.command {
            *fill = Color::rgba(1.0, 0.0, 1.0, 1.0);
        }
    }
}

/// 提交阶段：按计划顺序把片段拼回 `DisplayList`。
pub(crate) fn commit(list: &mut DisplayList, fragments: Vec<Fragment>) {
    list.clear();
    for fragment in fragments {
        for item in fragment.items {
            list.push(item.key, item.command);
        }
    }
}

/// 准备阶段：从已布局的树构造不可变计划。
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_plan(
    node: &Node,
    ctx: Context<'_>,
    tooltip_target: Option<&TooltipTarget>,
    viewport: (f32, f32),
    min_nodes: usize,
    workers: usize,
    fault: ParallelFault,
) -> FramePlan {
    let icons = ctx.icon_set();
    // paint::begin_render 在每次 render() 调用里做一次；这里对齐它的生命周期。
    local::begin_frame(icons.is_some() && local::deferral_enabled());
    let mut shapes = local::ShapeCache::new();
    let engine_id = ctx
        .engine
        .map(|e| std::ptr::from_ref(e) as *const () as usize)
        .unwrap_or(0);

    let mut steps = Vec::new();
    let mut order;
    let mut atlas_revision = ctx.engine.map(|e| e.borrow().atlas_revision()).unwrap_or(0);

    for _pass in 0..=MAX_STABLE_PASSES {
        let rev_before = ctx.engine.map(|e| e.borrow().atlas_revision()).unwrap_or(0);
        steps.clear();
        order = 0;
        plan_rec(
            node,
            ctx,
            StateSnapshot::ROOT,
            &mut order,
            &mut steps,
            engine_id,
            &mut shapes,
        );
        // tooltip 和图集收敛走同一趟：浮层的字形也在本趟整形（见 paint.rs 的
        // `render_with_overlay` 文档）。这里必须在主线程做。
        if let Some(target) = tooltip_target {
            let mut overlay = DisplayList::new();
            crate::tooltip::append(&mut overlay, target, ctx, viewport);
            for item in overlay.iter() {
                steps.push(PlanStep::Ready(item.clone()));
            }
        }
        let rev_after = ctx.engine.map(|e| e.borrow().atlas_revision()).unwrap_or(0);
        atlas_revision = rev_after;
        // 与 `paint::render_stable` 一致：浮层里的 Text 命令同样会让 uv 受
        // 图集重排影响，不能只看主树步骤。
        let has_text = steps.iter().any(|s| match s {
            PlanStep::Text { .. } => true,
            PlanStep::Ready(item) => matches!(item.command, Command::Text { .. }),
            _ => false,
        });
        if !has_text || rev_after == rev_before {
            break;
        }
    }

    // 工作量不足 min_nodes 时整段串行展开（与 fx 顶点展开的回退口径一致）；
    // 其余情况才交给 rayon。区间划分在两种情况下都保留，commit 按序拼接。
    let use_serial = steps.len() < min_nodes;
    let ranges = partition(steps.len(), workers.max(1));

    FramePlan {
        steps,
        icons,
        ranges,
        atlas_revision,
        use_serial,
        fault,
        fault_armed: Arc::new(AtomicUsize::new(1)),
    }
}

/// 复刻 `paint::render_rec` 的 DFS 顺序与全部算术。
#[allow(clippy::too_many_arguments)]
fn plan_rec(
    node: &Node,
    ctx: Context<'_>,
    state: StateSnapshot,
    order: &mut u32,
    steps: &mut Vec<PlanStep>,
    engine_id: usize,
    shapes: &mut local::ShapeCache,
) {
    if node.is_collapsed(ctx) {
        return;
    }
    let state = state.descend(node, ctx);
    let offset = state.translate;
    let draw = DrawSnapshot::new(node, offset, ctx);
    let rect = draw.rect(node.rect());
    let opacity = state.opacity;
    let layer = state.layer;
    let filter = node.filter(ctx);
    let blend = node.blend_mode(ctx);
    let z = node.z_index(ctx);

    let fill = node.background(ctx).with_alpha(opacity);
    let stroke_color = node.border_color(ctx).with_alpha(opacity);
    let stroke_width = draw.scalar(node.border_width(ctx));
    let radius = draw.scalar(node.corner_radius(ctx));
    let has_stroke = stroke_color.a > 0.0 && stroke_width > 0.0;
    let decorations = node.decorations(ctx);
    let has_own_content = node.image_texture(ctx).is_some()
        || node.icon_name(ctx).is_some_and(|n| !n.is_empty())
        || node.path_data(ctx).is_some_and(|p| !p.is_empty())
        || node.text().is_some()
        || !node.render_source(ctx).is_none();
    let filter_needs_quad = !filter.is_identity() && !has_own_content;
    let decorations_need_quad = !decorations.is_identity();
    if fill.a > 0.0 || has_stroke || filter_needs_quad || decorations_need_quad {
        steps.push(PlanStep::Quad {
            key: next_key(order, layer, z),
            rect,
            radius,
            shape: node.corner_shape(ctx),
            fill,
            stroke: has_stroke.then_some((stroke_color, stroke_width)),
            filter: filter.clone(),
            blend,
            decorations,
        });
    }

    if let Some(texture) = node.image_texture(ctx) {
        let size = draw.scalar(node.image_size(ctx));
        let dst = if size > 0.0 {
            let dx = rect.x + (rect.width - size) * 0.5;
            let dy = rect.y + (rect.height - size) * 0.5;
            Rect::new(dx, dy, size, size)
        } else {
            rect
        };
        steps.push(PlanStep::Image {
            key: next_key(order, layer, z),
            texture,
            src: node.image_src(ctx),
            dst,
            radius: draw.scalar(node.corner_radius(ctx)),
            shape: node.corner_shape(ctx),
            tint: node.image_tint(ctx).with_alpha(opacity),
            filter: filter.clone(),
            blend,
        });
    }

    if node.image_texture(ctx).is_none() {
        if let Some(name) = node.icon_name(ctx) {
            if !name.is_empty() {
                steps.push(PlanStep::Icon {
                    key: next_key(order, layer, z),
                    name: name.into_owned(),
                    rect: node.rect(),
                    draw,
                    fill: node.icon_color(ctx).with_alpha(opacity),
                    filter: filter.clone(),
                    blend,
                });
            }
        }
    }

    if node.image_texture(ctx).is_none() && node.icon_name(ctx).is_none_or(|n| n.is_empty()) {
        if let Some(data) = node.path_data(ctx) {
            if !data.is_empty() {
                let placed: Arc<[Vertex]> = if data.local {
                    Arc::from(
                        data.vertices
                            .iter()
                            .map(|v| Vertex {
                                position: Point::new(v.position.x + rect.x, v.position.y + rect.y),
                                uv: v.uv,
                            })
                            .collect::<Vec<_>>(),
                    )
                } else {
                    data.vertices.clone()
                };
                // 与串行 `paint::render_rec` 同律：先套绘制变换，再调用**共享**的
                // 预烘焙 helper。串行发 N 条覆盖率分组 `Command::Path`，并调用
                // N 次 `next_order`；这里必须以 `Ready` 步骤发同样 N 条命令、各占
                // 一个 `next_key` 槽，否则后续命令的 order 会整体错位。
                // 非 PATH_DATA 路径完全不经过这里，逐字节不变。
                let vertices = transform_vertices(&placed, draw);
                let fill = node.icon_color(ctx).with_alpha(opacity);
                let prebaked = crate::paint::line_coverage::premultiplied_path_commands(
                    &vertices,
                    fill,
                    filter.clone(),
                    blend,
                );
                match prebaked {
                    Some(cmds) => {
                        for cmd in cmds {
                            steps.push(PlanStep::Ready(Item {
                                key: next_key(order, layer, z),
                                command: cmd,
                            }));
                        }
                    }
                    None => steps.push(PlanStep::Ready(Item {
                        key: next_key(order, layer, z),
                        command: Command::Path {
                            vertices,
                            fill,
                            filter: filter.clone(),
                            blend,
                        },
                    })),
                }
            }
        }
    }

    if let Some(text) = prepare_text(node, ctx, offset, opacity, engine_id, shapes) {
        steps.push(PlanStep::Text {
            key: next_key(order, layer, z),
            atlas: text.atlas,
            glyphs: text.glyphs,
            offset: text.offset,
            color: text.color,
            filter: text.filter,
            blend: text.blend,
        });
    }

    let source = node.render_source(ctx);
    if !source.is_none() {
        steps.push(PlanStep::Custom {
            key: next_key(order, layer, z),
            bounds: rect,
            source,
            filter: filter.clone(),
            blend,
        });
    }

    let clip = node.clip_rect(ctx);
    if let Some(clip) = clip {
        let abs_clip = draw.rect(Rect::new(
            node.rect().x + clip.x,
            node.rect().y + clip.y,
            clip.width,
            clip.height,
        ));
        steps.push(PlanStep::PushClip {
            key: next_key(order, layer, z),
            rect: abs_clip,
        });
    }

    let child_state = state.descend_children(node, ctx);
    for child in node.children() {
        plan_rec(child, ctx, child_state, order, steps, engine_id, shapes);
    }

    if clip.is_some() {
        steps.push(PlanStep::PopClip {
            key: next_key(order, layer, z),
        });
    }
}

#[inline]
fn next_key(order: &mut u32, layer: Layer, z: i32) -> SortKey {
    let key = SortKey {
        layer,
        z,
        order: *order,
    };
    *order += 1;
    key
}

/// 已整形文本的可移动载荷，等待被分配 `SortKey`。
struct PreparedText {
    atlas: TextureRef,
    glyphs: Arc<[GlyphQuad]>,
    offset: Point,
    color: Color,
    filter: FilterChain,
    blend: BlendMode,
}

/// 复刻 `paint::text_command`：整形与图集写入都在主线程完成。
fn prepare_text(
    node: &Node,
    ctx: Context<'_>,
    offset: Point,
    opacity: f32,
    engine_id: usize,
    shapes: &mut local::ShapeCache,
) -> Option<PreparedText> {
    let text = node.text()?;
    let engine = ctx.engine?;
    let style = node.text_style(ctx);
    let max_width = node.text_max_width(ctx);
    let base = node.rect();
    let origin = Point::new(base.x + offset.x, base.y + offset.y);
    let mut engine = engine.borrow_mut();
    let revision = engine.atlas_revision();
    let style_fp = crate::paint::text_style_fingerprint(&style);
    let cached = {
        let slot = node.glyph_quads.borrow();
        match slot.as_ref() {
            Some(c)
                if c.revision == revision
                    && c.text.as_ref() == text
                    && c.style_fingerprint == style_fp
                    && c.max_width == max_width =>
            {
                Some((c.atlas.clone(), Arc::clone(&c.glyphs)))
            }
            _ => None,
        }
    };
    let (atlas, glyphs) = match cached {
        Some(hit) => hit,
        None => {
            let glyph_estimate = text.chars().count() as u32;
            if !local::try_charge(glyph_estimate) {
                return None;
            }
            let key = (
                engine_id,
                text.to_owned(),
                style_fp,
                max_width.map(f32::to_bits),
            );
            let shaped = shapes.get_or_insert(key, &mut *engine, text, &style, max_width);
            let (atlas, v) = engine.glyph_quads(shaped, Point::new(0.0, 0.0), &style)?;
            let revision_after = engine.atlas_revision();
            let g: Arc<[GlyphQuad]> = v.into();
            *node.glyph_quads.borrow_mut() = Some(Box::new(crate::node::GlyphQuadCache {
                text: text.into(),
                style: style.clone(),
                style_fingerprint: style_fp,
                max_width,
                revision: revision_after,
                atlas: atlas.clone(),
                glyphs: Arc::clone(&g),
            }));
            (atlas, g)
        }
    };
    Some(PreparedText {
        atlas,
        glyphs,
        offset: origin,
        color: node
            .color(&crate::props::TEXT_COLOR, ctx)
            .unwrap_or(Color::rgb(1.0, 1.0, 1.0))
            .with_alpha(opacity),
        filter: FilterChain::none(),
        blend: BlendMode::default(),
    })
}

/// 与 `paint` 私有机制等价的本地实现。
mod local {
    use std::cell::Cell;
    use std::collections::hash_map::Entry;
    use std::collections::HashMap;
    use std::sync::OnceLock;

    use super::{ShapedText, TextRender, TextStyle};

    /// 基准对照开关，与 paint 侧使用同一个环境变量。
    pub(super) fn shape_cache_enabled() -> bool {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var_os("ZEPHYRA_PAINT_OPT_DISABLE").is_none())
    }

    /// 首帧渐进栅格化是否开启，与 paint 侧使用同一个环境变量。
    pub(super) fn deferral_enabled() -> bool {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var_os("ZEPHYRA_FAST_STARTUP").is_some())
    }

    thread_local! {
        static STATE: BudgetState = const {
            BudgetState {
                frame: Cell::new(0),
                budget: Cell::new(u32::MAX),
                enabled: Cell::new(false),
            }
        };
    }

    struct BudgetState {
        frame: Cell<u32>,
        budget: Cell<u32>,
        enabled: Cell<bool>,
    }

    pub(super) fn begin_frame(enabled: bool) {
        STATE.with(|s| {
            let frame = s.frame.get().saturating_add(1);
            s.frame.set(frame);
            let active = enabled && frame <= 24;
            s.enabled.set(active);
            let budget = if active {
                std::env::var("ZEPHYRA_FIRST_FRAME_GLYPH_BUDGET")
                    .ok()
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or(64)
                    .max(1)
            } else {
                u32::MAX
            };
            s.budget.set(budget);
        });
    }

    pub(super) fn try_charge(glyphs: u32) -> bool {
        if glyphs == 0 {
            return true;
        }
        STATE.with(|s| {
            if !s.enabled.get() {
                return true;
            }
            let b = s.budget.get();
            if b >= glyphs {
                s.budget.set(b - glyphs);
                true
            } else {
                false
            }
        })
    }

    /// 每帧整形缓存：与 paint 侧一样按（引擎、文本、样式指纹、最大宽度）去重。
    pub(super) struct ShapeCache {
        entries: HashMap<(usize, String, u64, Option<u32>), ShapedText>,
    }

    impl ShapeCache {
        pub(super) fn new() -> Self {
            Self {
                entries: HashMap::new(),
            }
        }

        pub(super) fn get_or_insert(
            &mut self,
            key: (usize, String, u64, Option<u32>),
            engine: &mut dyn TextRender,
            text: &str,
            style: &TextStyle,
            max_width: Option<f32>,
        ) -> &ShapedText {
            if !shape_cache_enabled() {
                // 关闭缓存时也必须返回借用；用一个专用槽存单次结果。
                self.entries.remove(&key);
            }
            match self.entries.entry(key) {
                Entry::Occupied(slot) => slot.into_mut(),
                Entry::Vacant(slot) => slot.insert(engine.shape(text, style, max_width)),
            }
        }
    }
}
