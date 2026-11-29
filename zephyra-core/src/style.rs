//! 样式：把 [`Node`] 的属性表 + [`Context`] 翻译成具体值。
//!
//! # 三层读取顺序
//!
//! 每个 getter 走同一条链（见 [`Node::value`]）：本地 → 样式 → 继承 → 默认，
//! 然后按当前主题解析其中的资源键。区别只在**缺省值**与**是否该解析**。
//!
//! # 为什么大部分 getter 是 `pub` 而不是 `pub(crate)`
//!
//! 它们是控件层的公共词汇表 —— `Button` 想知道 hover 背景色，宿主想读 `opacity`
//! 算合成，都直接调即可。把它们藏起来只会逼出"复制一份读取逻辑"的代码，那份副本
//! 会在资源键解析上与本模块产生细微不一致。

use std::any::Any;

use crate::context::Context;
use crate::node::Node;
use crate::property::{PropertyKey, PropertyValue, ValueSource};

impl Node {
    /// 是否被折叠（不占位、不绘制）。
    pub fn is_collapsed(&self, ctx: Context<'_>) -> bool {
        self.flag(&crate::props::COLLAPSED, ctx)
    }

    /// 定位方式（D1）。
    pub fn position(&self, ctx: Context<'_>) -> crate::layout::Position {
        match self.value(&crate::props::POSITION, ctx).as_deref() {
            Some(PropertyValue::Position(p)) => *p,
            _ => crate::layout::Position::Flow,
        }
    }

    /// 是否为手动定位（`parent` / `root`，脱离正常流）。
    pub fn is_manual(&self, ctx: Context<'_>) -> bool {
        self.position(ctx).is_manual()
    }

    /// 手动定位锚点（border box 9 点）。
    pub fn anchor(&self, ctx: Context<'_>) -> crate::layout::Anchor {
        match self.value(&crate::props::ANCHOR, ctx).as_deref() {
            Some(PropertyValue::Anchor(a)) => *a,
            _ => crate::layout::Anchor::TopLeft,
        }
    }

    /// 内边距（四边统一值）。
    pub fn padding(&self, ctx: Context<'_>) -> crate::core::Thickness {
        crate::core::Thickness::uniform(self.number(&crate::props::PADDING, ctx))
    }

    /// 文本内容（`None` = 无文本）。
    ///
    /// 接受 `StaticStr`（编译期常量）与 `Str`（运行期字符串）两种来源 —— 属性
    /// 默认值只能是前者，但真实文本几乎总是运行期构造的（来自应用状态）。
    ///
    /// # 刻意不走 `value()`
    ///
    /// 其它属性读法都经 [`Node::value`]，因为它们可能是**资源键**，需要在读取那一刻
    /// 按当前 `&Theme` 解析。文本不是设计令牌、永远不会解析成资源，所以直接用
    /// [`crate::property::resolve`] 拿属性表里的 `&PropertyValue`。
    ///
    /// 这么做同时解决了借用问题：`value()` 返回 `Cow<'_, PropertyValue>`，它内部
    /// 的 `Deref` 只能借到局部绑定，于是从里面取出的 `&str` 反而活得比属性表短。
    /// 直接拿 `&PropertyValue` 就得到指向 `Arc<str>` 的引用，**零拷贝**。
    pub fn text(&self) -> Option<&str> {
        let (raw, _source) = crate::property::resolve(self.props(), &crate::props::TEXT, None);
        let s: &str = match raw {
            PropertyValue::StaticStr(s) => s,
            PropertyValue::Str(s) => s.as_ref(),
            _ => return None,
        };
        (!s.is_empty()).then_some(s)
    }

    /// 字体族名（继承），空串表示未设置。
    pub fn font_family(&self) -> Option<&str> {
        let (raw, _source) =
            crate::property::resolve(self.props(), &crate::props::FONT_FAMILY, None);
        let s: &str = match raw {
            PropertyValue::StaticStr(s) => s,
            PropertyValue::Str(s) => s.as_ref(),
            _ => return None,
        };
        (!s.is_empty()).then_some(s)
    }

    /// 读取字符串属性；空串视为未设置。返回 owned，因为 `value()` 可能是 Cow。
    fn string_prop(&self, key: &PropertyKey, ctx: Context<'_>) -> Option<String> {
        let binding = self.value(key, ctx);
        let s: &str = match binding.as_deref() {
            Some(PropertyValue::StaticStr(s)) => s,
            Some(PropertyValue::Str(s)) => s.as_ref(),
            _ => return None,
        };
        (!s.is_empty()).then(|| s.to_string())
    }

    fn prop<T: Any + Clone + 'static>(&self, key: &PropertyKey, ctx: Context<'_>) -> Option<T> {
        self.value(key, ctx).and_then(|v| v.get::<T>())
    }

    fn num(&self, key: &PropertyKey, ctx: Context<'_>) -> Option<f32> {
        self.prop::<f32>(key, ctx).filter(|v| v.is_finite())
    }

    fn opt_num(&self, key: &PropertyKey, ctx: Context<'_>) -> Option<f32> {
        self.num(key, ctx)
    }

    fn num_or_default(&self, key: &PropertyKey, default: f32, ctx: Context<'_>) -> f32 {
        self.num(key, ctx).unwrap_or(default)
    }

    /// 绘制层序（P3 / G58，`z-index`）。`auto` 映射为中性 0。
    /// 只影响 `DisplayList` 的排序，不改布局盒，因此是 repaint-only 键。
    pub fn z_index(&self, ctx: Context<'_>) -> i32 {
        self.prop::<crate::layout_extra::ZIndex>(&crate::props::Z_INDEX, ctx)
            .map(|z| z.z())
            .unwrap_or(0)
    }

    /// 文字阴影：同时支持 `#hex` 载荷与 `@token` 载荷（P0 / G44）。
    ///
    /// `@token` 的颜色由当前主题解析；角色名拼错时返回 `None`（不静默回退成黑色）。
    pub fn text_shadow(&self, ctx: Context<'_>) -> Option<crate::text::TextShadow> {
        use crate::text::TextShadow;

        if let Some(shadow) = self.prop::<TextShadow>(&crate::props::TEXT_SHADOW, ctx) {
            return Some(shadow);
        }
        let token = self.prop::<crate::text::TextShadowToken>(&crate::props::TEXT_SHADOW, ctx)?;
        let resource = PropertyValue::Resource(token.color_token.clone());
        let resolved = crate::theme::resolve_resource(ctx.theme, &resource)?;
        let color = resolved.get::<crate::core::Color>()?;
        Some(TextShadow {
            color,
            offset: token.offset,
            blur_sigma: token.blur_sigma,
        })
    }

    /// `text-stroke` 的解析版本：字面颜色直接用，`@token` 走当前主题。
    ///
    /// 与 `text_shadow` 同构：拼错的角色名返回 `None`（不静默回退成黑色），
    /// 于是这一帧没有描边，而不是画出一圈错误的黑边。
    pub fn text_stroke_paint(&self, ctx: Context<'_>) -> Option<crate::text::TextStrokePaint> {
        use crate::text::{TextStroke, TextStrokeColor, TextStrokePaint};

        let stroke = self.prop::<TextStroke>(&crate::props::TEXT_STROKE, ctx)?;
        let color = match stroke.color {
            TextStrokeColor::Color(c) => c,
            TextStrokeColor::Token(token) => {
                let resource = PropertyValue::Resource(token.into());
                let resolved = crate::theme::resolve_resource(ctx.theme, &resource)?;
                resolved.get::<crate::core::Color>()?
            }
        };
        Some(TextStrokePaint {
            width: stroke.width.max(0.0),
            color,
        })
    }

    /// 文本样式（由本节点的文本属性合成，不含字体 —— 字体是宿主的事）。
    ///
    /// 所有新字段都通过 `PropertyValue::custom` 读取；结构化值由 `.zstyle` 解析器
    /// 构造，读到这里时已经是具体类型，未设置（默认 `Float(NaN)`）则回落 vector 默认。
    pub fn text_style(&self, ctx: Context<'_>) -> crate::text::TextStyle {
        use crate::props as p;
        use crate::text::{
            FontStyle, LcdOrder, OpticalSizing, StrutStyle, TextAlign, TextDecoration,
            TextDecorationMode, TextDecorationStyle, TextDirection, TextPath, TextTransform,
        };

        crate::text::TextStyle {
            // 字号缺省不写死：0.0 会被宿主当成"非法"，由宿主回落到自己的默认字号。
            size: self.number_or(&p::TEXT_SIZE, 14.0, ctx).max(1.0),
            weight: finite(self.number_or(&p::FONT_WEIGHT, f32::NAN, ctx))
                .map(|w| w.round().clamp(1.0, 1000.0) as u16)
                .unwrap_or(400),
            family: self.font_family().map(str::to_string),
            line_height: finite(self.number_or(&p::TEXT_LINE_HEIGHT, f32::NAN, ctx)),
            strut: self.prop::<StrutStyle>(&p::TEXT_STRUT, ctx),
            // 间距允许负值：必须用 num()（只滤非有限），不能用 finite()。
            letter_spacing: self.num_or_default(&p::TEXT_LETTER_SPACING, 0.0, ctx),
            word_spacing: self.num_or_default(&p::TEXT_WORD_SPACING, 0.0, ctx),
            rotation: self.opt_num(&p::TEXT_ROTATION, ctx),
            path: self.prop::<TextPath>(&p::TEXT_PATH, ctx),
            hyphens: self.prop::<bool>(&p::TEXT_HYPHENS, ctx).unwrap_or(false),
            palette: self
                .prop::<i32>(&p::TEXT_PALETTE, ctx)
                .map(|v| v.clamp(0, u16::MAX as i32) as u16)
                .unwrap_or(0),
            variations: self
                .prop::<Vec<([u8; 4], f32)>>(&p::TEXT_VARIATIONS, ctx)
                .unwrap_or_default(),
            max_lines: self
                .num(&p::TEXT_MAX_LINES, ctx)
                .map(|n| n.max(0.0) as usize),
            ellipsis: self.string_prop(&p::TEXT_ELLIPSIS, ctx),
            font_features: self
                .prop::<Vec<(u32, u32)>>(&p::FONT_FEATURES, ctx)
                .unwrap_or_default(),
            text_align: self
                .prop::<TextAlign>(&p::TEXT_ALIGN, ctx)
                .unwrap_or_default(),
            paragraph_spacing: self.num_or_default(&p::TEXT_PARAGRAPH_SPACING, 0.0, ctx),
            scale: self.num_or_default(&p::TEXT_SCALE, 1.0, ctx),
            direction: self
                .prop::<TextDirection>(&p::TEXT_DIRECTION, ctx)
                .unwrap_or_default(),
            decoration: self
                .prop::<TextDecoration>(&p::TEXT_DECORATION, ctx)
                .unwrap_or_default(),
            decoration_style: self
                .prop::<TextDecorationStyle>(&p::TEXT_DECORATION_STYLE, ctx)
                .unwrap_or_default(),
            decoration_mode: self
                .prop::<TextDecorationMode>(&p::TEXT_DECORATION_MODE, ctx)
                .unwrap_or_default(),
            decoration_thickness: self.opt_num(&p::TEXT_DECORATION_THICKNESS, ctx),
            decoration_thickness_multiplier: self.num_or_default(
                &p::TEXT_DECORATION_THICKNESS_MULTIPLIER,
                1.0,
                ctx,
            ),
            decoration_offset: self.opt_num(&p::TEXT_DECORATION_OFFSET, ctx),
            embolden: self.opt_num(&p::TEXT_EMBOLDEN, ctx),
            shadow: self.text_shadow(ctx),
            // G03 / G06 / G13 / G09：结构化值都通过同一个 prop::<T> 入口读，
            // 未设置时回落到 vector 的 `Default`（正体 / 不变换 / auto / 无描边）。
            font_style: self
                .prop::<FontStyle>(&p::FONT_STYLE, ctx)
                .unwrap_or_default(),
            text_transform: self
                .prop::<TextTransform>(&p::TEXT_TRANSFORM, ctx)
                .unwrap_or_default(),
            optical_sizing: match self.prop::<OpticalSizing>(&p::FONT_OPTICAL_SIZING, ctx) {
                Some(v) => v,
                // `.zstyle` 的语法层把 on/off/auto 存成 Bool；宿主也可以
                // 直接写结构化枚举。两条入口都接受，Bool(false) = Off。
                None => match self.prop::<bool>(&p::FONT_OPTICAL_SIZING, ctx) {
                    Some(true) => OpticalSizing::Auto,
                    Some(false) => OpticalSizing::Off,
                    None => OpticalSizing::default(),
                },
            },
            font_size_adjust: self.opt_num(&p::FONT_SIZE_ADJUST, ctx),
            text_stroke: self.text_stroke_paint(ctx),
            // #2.3：显式 Text.Lcd 优先；未显式且宿主在 DPI / 显示器变化时
            // 写入了 Text.LcdAuto，则按系统默认子像素顺序 RGB 开启 LCD。
            // 需要 BGR 的面板由宿主显式写 Text.Lcd: bgr 覆盖。
            lcd: match self.prop::<LcdOrder>(&p::TEXT_LCD, ctx) {
                Some(order) => Some(order),
                None if self.prop::<bool>(&p::TEXT_LCD_AUTO, ctx).unwrap_or(false) => {
                    Some(LcdOrder::Rgb)
                }
                None => None,
            },
        }
    }

    /// 文本的最大宽度（`None` = 不限宽，不换行）。
    pub(crate) fn text_max_width(&self, ctx: Context<'_>) -> Option<f32> {
        finite(self.number_or(&crate::props::TEXT_MAX_WIDTH, f32::NAN, ctx))
    }

    /// 文本块的尺寸（`None` = 本节点无文本，或本进程无文本引擎）。
    ///
    /// 测量走 [`crate::text::TextEngine`] —— 核心不认识字体，所以这一步必然要
    /// 问宿主。没有引擎时返回 `None`，于是文本节点按零尺寸参与布局。
    pub fn text_size(&self, ctx: Context<'_>) -> Option<crate::core::Size> {
        self.shape(ctx).map(|s| s.size)
    }

    /// 排版一次并返回**完整**结果（尺寸 + 字形位置）。
    ///
    /// # 为什么多一个入口而不是让 `text_size` 返回整个 `ShapedText`
    ///
    /// `text_size` 出现在**很多**地方，而其中绝大多数只关心 `size`。让它返回
    /// 整个 `ShapedText` 会逼每个调用方写 `.map(|s| s.size)`，那是噪音。
    /// 而绘制趟要的是完整的那个，于是单独给一个名字。
    ///
    /// 排版结果由**绘制趟**在 `glyph_quads` 未命中时按当前文本算一次（见
    /// [`crate::paint`] 的 `text_command`）。这里只给需要完整排版的调用方一个
    /// 入口；`text_size` 只取 `.size`。
    pub fn shape(&self, ctx: Context<'_>) -> Option<crate::text::ShapedText> {
        let text = self.text()?;
        let engine = ctx.engine?;
        let style = self.text_style(ctx);
        let max_width = self.text_max_width(ctx);
        Some(engine.borrow_mut().shape(text, &style, max_width))
    }

    /// 图像纹理（`None` = 无图像内容）。
    ///
    /// 接受 `StaticStr`（编译期常量）与 `Str`（运行期字符串）两种来源——属性定义
    /// 的默认值只能是前者，但真实纹理由宿主在运行时填入。
    pub fn image_texture(&self, ctx: Context<'_>) -> Option<crate::paint::TextureRef> {
        match self.value(&crate::props::IMAGE_TEXTURE, ctx).as_deref()? {
            PropertyValue::StaticStr(s) if !s.is_empty() => {
                Some(crate::paint::TextureRef(std::borrow::Cow::Borrowed(s)))
            }
            PropertyValue::Str(s) if !s.is_empty() => Some(crate::paint::TextureRef(
                std::borrow::Cow::Owned(s.as_ref().to_owned()),
            )),
            _ => None,
        }
    }

    /// 图标名（`None` = 无矢量图标内容）。
    ///
    /// 与 [`Self::image_texture`] 同一套取值方式：`StaticStr` 与 `Str` 都接受，
    /// 空串视为"没有"。
    ///
    /// ⚠ 返回的字符串是**借来的**，而 [`crate::paint::Command::Path`] 的顶点里
    /// 不含它 —— 名字只在本次降级里用来查图标集，之后就被丢掉。所以借用是安全的。
    pub fn icon_name(&self, ctx: Context<'_>) -> Option<std::borrow::Cow<'_, str>> {
        match self.value(&crate::props::ICON_NAME, ctx).as_deref()? {
            PropertyValue::StaticStr(s) if !s.is_empty() => Some(std::borrow::Cow::Borrowed(*s)),
            PropertyValue::Str(s) if !s.is_empty() => {
                Some(std::borrow::Cow::Owned(s.as_ref().to_owned()))
            }
            _ => None,
        }
    }

    /// 图标填充色。
    pub fn icon_color(&self, ctx: Context<'_>) -> crate::core::Color {
        self.color(&crate::props::ICON_COLOR, ctx)
            .unwrap_or(crate::core::Color::rgb(1.0, 1.0, 1.0))
    }

    /// 图像源裁剪（`None` = 整张纹理）。
    ///
    /// 返回 `None` 而不是 `FULL`，是为了让 `Command::Image.src` 保持 `None` 的
    /// 语义："没裁剪"。后端据此可以跳过 uv 计算，也便于断言"这条命令没裁剪"。
    ///
    /// 越界或零尺寸的 uv 一律退化成 `None`（即整张），而不是原样转发或钳正。
    /// 转发会让采样器取到相邻图块的像素，钳正会让"我本来就想取这一块"的意图与
    /// 实际取到的区域不一致 —— 而这两种错误的症状都出现在采样之后，无从定位。
    /// 退化成整张至少让画面保持正确，让 bug 表现为"裁剪没生效"而非"花屏"。
    pub fn image_src(&self, ctx: Context<'_>) -> Option<crate::core::UvRect> {
        let uv = self
            .value(&crate::props::IMAGE_SRC, ctx)
            .and_then(|v| v.get::<crate::core::UvRect>())?;
        (uv.is_in_range() && !uv.is_full()).then_some(uv)
    }

    /// 堆叠描述。
    pub fn stack(&self, ctx: Context<'_>) -> crate::layout::Stack {
        crate::layout::Stack {
            direction: match self.value(&crate::props::DIRECTION, ctx).as_deref() {
                Some(PropertyValue::Direction(d)) => *d,
                _ => crate::layout::Direction::Horizontal,
            },
            spacing: self.number(&crate::props::SPACING, ctx),
            main_align: match self.value(&crate::props::MAIN_ALIGN, ctx).as_deref() {
                Some(PropertyValue::MainAlign(a)) => *a,
                _ => crate::layout::MainAxisAlign::Start,
            },
        }
    }

    /// 交叉轴对齐。
    pub fn cross_align(&self, ctx: Context<'_>) -> crate::layout::AlignItems {
        match self.value(&crate::props::CROSS_ALIGN, ctx).as_deref() {
            Some(PropertyValue::CrossAlign(a)) => *a,
            _ => crate::layout::AlignItems::Start,
        }
    }

    /// Flex 容器描述；`None` = 本节点**没有声明** flex，布局走 [`crate::layout::Stack`]。
    ///
    /// # 为什么查属性**表**而不是查读到的值
    ///
    /// [`Self::value`] 永远回落到键的默认值，于是「没写」与「写了默认值」拿到
    /// 同一个结果 —— 分不开。而 flex 必须是显式声明才激活的：`lookup` 一次
    /// 线性扫几个 `usize`（见 `PropertyStore` 的实现说明），对**不写 flex 的
    /// 全部既有布局**来说这就是「两次比较后原路返回」，换它们各付一次
    /// 项表扫描是不划算的。
    ///
    /// 声明方式 = 二选一（本地 `.with(...)` 或样式表都算）：
    ///
    /// - `flex-direction: …` —— 同时声明「我是 flex」与「主轴是哪根」；
    /// - `flex-wrap: …` —— 「只想要换行」的容器不必再写方向。
    ///
    /// # 方向的回落顺序
    ///
    /// 写了 `flex-direction` 就以它为准（含反向）；只写了 `flex-wrap` 时主轴
    /// 沿用 Stack 的 `direction` —— 于是 `direction: vertical; flex-wrap: wrap;`
    /// 是一列换行，与 CSS 里 `flex-direction: column; flex-wrap: wrap;` 同义。
    pub fn flex(&self, ctx: Context<'_>) -> Option<crate::layout::Flex> {
        use crate::layout::{AlignContent, Direction, FlexWrap};

        let wrap_declared = self.props().lookup(&crate::props::FLEX_WRAP).is_some();
        let direction_declared = self.props().lookup(&crate::props::FLEX_DIRECTION).is_some();
        if !wrap_declared && !direction_declared {
            return None;
        }
        let (direction, reverse) = if direction_declared {
            match self.value(&crate::props::FLEX_DIRECTION, ctx).as_deref() {
                Some(PropertyValue::FlexDirection(d)) => (d.axis(), d.is_reverse()),
                _ => (Direction::Horizontal, false),
            }
        } else {
            match self.value(&crate::props::DIRECTION, ctx).as_deref() {
                Some(PropertyValue::Direction(d)) => (*d, false),
                _ => (Direction::Horizontal, false),
            }
        };
        Some(crate::layout::Flex {
            direction,
            reverse,
            wrap: match self.value(&crate::props::FLEX_WRAP, ctx).as_deref() {
                Some(PropertyValue::FlexWrap(w)) => *w,
                _ => FlexWrap::NoWrap,
            },
            // `gap` 的 CSS 名映射到同一个键（见 zstylec::props_map），这里读 `Spacing`。
            spacing: self.number(&crate::props::SPACING, ctx),
            justify: match self.value(&crate::props::MAIN_ALIGN, ctx).as_deref() {
                Some(PropertyValue::MainAlign(a)) => *a,
                _ => crate::layout::MainAxisAlign::Start,
            },
            align_items: match self.value(&crate::props::CROSS_ALIGN, ctx).as_deref() {
                Some(PropertyValue::CrossAlign(a)) => *a,
                _ => crate::layout::AlignItems::Start,
            },
            align_content: match self.value(&crate::props::ALIGN_CONTENT, ctx).as_deref() {
                Some(PropertyValue::AlignContent(a)) => *a,
                _ => AlignContent::Stretch,
            },
        })
    }

    /// 背景色。
    pub fn background(&self, ctx: Context<'_>) -> crate::core::Color {
        self.color(&crate::props::BACKGROUND, ctx)
            .unwrap_or(crate::core::Color::rgba(0.0, 0.0, 0.0, 0.0))
    }

    /// 圆角半径。
    pub fn corner_radius(&self, ctx: Context<'_>) -> f32 {
        self.number(&crate::props::CORNER_RADIUS, ctx)
    }

    /// 角形状（CSS `corner-shape`）。默认 [`crate::core::CornerShape::ROUND`]。
    pub fn corner_shape(&self, ctx: Context<'_>) -> crate::core::CornerShape {
        self.value(&crate::props::CORNER_SHAPE, ctx)
            .and_then(|v| v.get::<crate::core::CornerShape>())
            .unwrap_or(crate::core::CornerShape::ROUND)
    }

    /// 描边色。
    pub fn border_color(&self, ctx: Context<'_>) -> crate::core::Color {
        self.color(&crate::props::BORDER_COLOR, ctx)
            .unwrap_or(crate::core::Color::rgba(0.0, 0.0, 0.0, 0.0))
    }

    /// 描边宽度。
    pub fn border_width(&self, ctx: Context<'_>) -> f32 {
        self.number(&crate::props::BORDER_WIDTH, ctx)
    }

    /// 整体不透明度（声明为继承）。
    ///
    /// ⚠ 名字里的"继承"指的是 [`crate::props::OPACITY`] 声明成 `inheritable`，
    /// 而**属性系统尚未接线**：`property::resolve` 的 `inherited` 参数在生产代码里
    /// 一律收到 `None`（见本文件 `value()`），所以这里取到的是**本节点**的值。
    /// 绘制趟自己沿树累乘（见 `paint.rs::PaintState::descend`），
    /// 于是**画面上的行为**是对的；不对的只有这个 getter 的名字。
    /// 记账见 `docs/dev-log/task-anim-wire.md` §0。
    pub fn opacity(&self, ctx: Context<'_>) -> f32 {
        self.number_or(&crate::props::OPACITY, 1.0, ctx)
    }

    /// 绘制时 X 偏移（DIP）。
    ///
    /// 取本节点的值（不沿父链相加）—— 累加由绘制趟负责，理由同 [`Self::opacity`]。
    /// P4/G14: 若写了 `translate: dx dy`，先按节点尺寸把百分比解析掉，再走既有
    /// `TRANSLATE_X` 的权威路径；没有糖时行为与以前逐字节一致。
    pub fn translate_x(&self, ctx: Context<'_>) -> f32 {
        if let Some(v) =
            self.prop::<crate::transform_values::Translate2D>(&crate::props::TRANSLATE, ctx)
        {
            let rect = self.rect();
            return v.as_split_px((rect.width, rect.height)).0;
        }
        self.number_or(&crate::props::TRANSLATE_X, 0.0, ctx)
    }

    /// 绘制时 Y 偏移（DIP）。见 [`Self::translate_x`]。
    pub fn translate_y(&self, ctx: Context<'_>) -> f32 {
        if let Some(v) =
            self.prop::<crate::transform_values::Translate2D>(&crate::props::TRANSLATE, ctx)
        {
            let rect = self.rect();
            return v.as_split_px((rect.width, rect.height)).1;
        }
        self.number_or(&crate::props::TRANSLATE_Y, 0.0, ctx)
    }

    /// 绘制时 X 缩放（以元素中心为原点）。见 [`crate::props::SCALE_X`]。
    /// P4/G15: `scale: x y` 糖按 `as_split()` 展开，仍由同一处消毒。
    /// A3: 糖与长手共存时按**写入先后**定优先级 —— 后写的更具体声明胜出，
    /// 不再无条件让 `scale` 糖压掉更具体的 `scale-x`。
    pub fn scale_x(&self, ctx: Context<'_>) -> f32 {
        let short = self
            .prop::<crate::transform_values::Scale2D>(&crate::props::SCALE, ctx)
            .map(|v| v.as_split().0);
        let long = self.num(&crate::props::SCALE_X, ctx);
        let pick =
            if transform_key_written_later(self, &crate::props::SCALE_X, &crate::props::SCALE) {
                long.or(short)
            } else {
                short.or(long)
            };
        sanitized_scale(pick.unwrap_or(1.0))
    }

    /// 绘制时 Y 缩放。见 [`Self::scale_x`]。
    pub fn scale_y(&self, ctx: Context<'_>) -> f32 {
        let short = self
            .prop::<crate::transform_values::Scale2D>(&crate::props::SCALE, ctx)
            .map(|v| v.as_split().1);
        let long = self.num(&crate::props::SCALE_Y, ctx);
        let pick =
            if transform_key_written_later(self, &crate::props::SCALE_Y, &crate::props::SCALE) {
                long.or(short)
            } else {
                short.or(long)
            };
        sanitized_scale(pick.unwrap_or(1.0))
    }

    /// 合成层。
    pub fn layer(&self, ctx: Context<'_>) -> crate::paint::Layer {
        match self.value(&crate::props::LAYER, ctx).as_deref() {
            Some(PropertyValue::Layer(l)) => *l,
            _ => crate::paint::Layer::Content,
        }
    }

    /// 滤镜链（默认空链 = 恒等）。
    ///
    /// 走 `Clone` 而非引用：属性表里存的是 `PropertyValue`，而
    /// `FilterChain` 内部是 `Vec`，借不出`&[Filter]`——`value()` 返回的
    /// `Option<&PropertyValue>` 借到的是外层枚举。复制一条空链不分配，只有
    /// 真的有滤镜时才分配一次。
    ///
    /// # 与 `MATERIAL` 的合并
    ///
    /// `material:` 是高层表面选型，展开成一条滤镜链后**追加**到 `filter:` 的链
    /// 之后——两者读不同纹理（`filter` 的 `blur` 读元素自身、`material` 的
    /// `BackdropBlur`/`Refraction` 读背景 `g_dst`），顺序不影响结果。两者正交：
    /// 一个节点可以 `filter: drop-shadow(...)` + `material: glass`。
    ///
    /// [`crate::filter::Material::Solid`] 展开成**空链**，所以「只写了 filter」
    /// 与「没写 material」的节点，返回的链逐字节不变。
    pub fn filter(&self, ctx: Context<'_>) -> crate::filter::FilterChain {
        let mut chain = match self.value(&crate::props::FILTER, ctx).as_deref() {
            Some(PropertyValue::Filter(f)) => f.clone(),
            _ => crate::filter::FilterChain::none(),
        };
        // 材质展开成滤镜链，并进 filter 之后。Solid ⇒ 空，不进任何一项。
        if let Some(PropertyValue::Material(m)) =
            self.value(&crate::props::MATERIAL, ctx).as_deref()
        {
            // 参数是**独立**的属性（`material-params`）；没写时用种类默认值。
            let params = match self.value(&crate::props::MATERIAL_PARAMS, ctx).as_deref() {
                Some(PropertyValue::MaterialParams(p)) => *p,
                _ => crate::filter::MaterialParams::default(),
            };
            for f in m.filter_with(&params).filters() {
                chain = chain.then(*f);
            }
        }
        chain
    }

    /// 玻璃装饰（默认 [`crate::decoration::Decorations::none`]）。
    ///
    /// 与 [`Self::filter`] 同纪律：不继承、按值返回（三件全是 `Copy`）。
    /// `.zstyle` 写 `decoration: glass` / `control` / `none` 三档关键字。
    pub fn decorations(&self, ctx: Context<'_>) -> crate::decoration::Decorations {
        match self.value(&crate::props::DECORATIONS, ctx).as_deref() {
            Some(PropertyValue::Decorations(d)) => *d,
            _ => crate::decoration::Decorations::none(),
        }
    }

    /// 混合模式（默认 [`crate::filter::BlendMode::SrcOver`]）。
    pub fn blend_mode(&self, ctx: Context<'_>) -> crate::filter::BlendMode {
        match self.value(&crate::props::BLEND_MODE, ctx).as_deref() {
            Some(PropertyValue::BlendMode(b)) => *b,
            _ => crate::filter::BlendMode::default(),
        }
    }

    /// 外部渲染源（没挂时返回 `kind` 为空的「无」）。
    ///
    /// 载荷对样式系统不透明（[`PropertyValue::Custom`]）：主题解析跳过它，
    /// 这里只做本地→样式→默认的常规查找后整体取回。
    pub fn render_source(&self, ctx: Context<'_>) -> crate::paint::RenderSource {
        self.value(&crate::props::RENDER_SOURCE, ctx)
            .and_then(|v| v.get::<crate::paint::RenderSource>())
            .unwrap_or_else(crate::paint::RenderSource::none)
    }

    /// 宿主提供的动态路径（没挂时返回 `None`）。
    ///
    /// 与 `render_source` 同律：`Custom` 载荷对样式系统不透明，主题解析跳过。
    /// 默认值是空串占位，`get::<DynamicPath>()` 取不到即「无」。
    pub fn path_data(&self, ctx: Context<'_>) -> Option<crate::paint::DynamicPath> {
        self.value(&crate::props::PATH_DATA, ctx)
            .and_then(|v| v.get::<crate::paint::DynamicPath>())
    }

    /// 图像边长（`-1` = 撑满节点矩形）。
    pub fn image_size(&self, ctx: Context<'_>) -> f32 {
        self.number(&crate::props::IMAGE_SIZE, ctx)
    }

    /// 溢出处理方式（默认 [`crate::layout::Overflow::Visible`]）。
    ///
    /// 读 [`crate::props::OVERFLOW`]：样式表写 `overflow: hidden` 之类，
    /// 控件也可以直接写这个属性。
    pub fn overflow(&self, ctx: Context<'_>) -> crate::layout::Overflow {
        match self.value(&crate::props::OVERFLOW, ctx).as_deref() {
            Some(PropertyValue::Overflow(o)) => *o,
            _ => crate::layout::Overflow::Visible,
        }
    }

    /// 滚动偏移（DIP）：内容相对视口的偏移。
    ///
    /// # 方向约定
    ///
    /// `offset.y > 0` 表示内容**向上**平移（用户向下滚了），于是看到的是
    /// 内容的下半段。绘制趟按 `-offset` 平移子节点；命中测试按 `+offset`
    /// 反向平移指针位置（见 [`crate::hit`]）。
    ///
    /// 取自 [`crate::props::SCROLL_OFFSET_X`] / [`crate::props::SCROLL_OFFSET_Y`]
    /// —— 与 `translate-x` 同为**只重绘**属性：改滚动位置不该触发重排。
    pub fn scroll_offset(&self, ctx: Context<'_>) -> crate::core::Point {
        crate::core::Point::new(
            self.number_or(&crate::props::SCROLL_OFFSET_X, 0.0, ctx),
            self.number_or(&crate::props::SCROLL_OFFSET_Y, 0.0, ctx),
        )
    }

    /// 裁剪区（相对节点自身，DIP）。`None` = 不裁剪。
    ///
    /// 两个来源，**显式的优先**：
    ///
    /// 1. [`crate::props::CLIP_RECT`]（样式表 `clip-rect: x y w h`）；
    /// 2. `overflow: hidden / scroll / auto` ⇒ 裁到本节点的 border box。
    ///
    /// 宽或高为 0 视为「不裁剪」：[`crate::props::CLIP_RECT`] 的默认值就是
    /// 全零矩形，若把它当成真裁剪区，所有节点都会被裁成一条线。
    pub fn clip_rect(&self, ctx: Context<'_>) -> Option<crate::core::Rect> {
        if let Some(PropertyValue::Rect(r)) = self.value(&crate::props::CLIP_RECT, ctx).as_deref() {
            if r.width > 0.0 && r.height > 0.0 {
                return Some(*r);
            }
        }
        if self.overflow(ctx).clips() {
            let r = self.rect();
            return Some(crate::core::Rect::new(0.0, 0.0, r.width, r.height));
        }
        None
    }

    /// 图像着色。
    pub fn image_tint(&self, ctx: Context<'_>) -> crate::core::Color {
        self.color(&crate::props::IMAGE_TINT, ctx)
            .unwrap_or(crate::core::Color::rgb(1.0, 1.0, 1.0))
    }

    /// 是否可交互。
    pub fn is_interactive(&self, ctx: Context<'_>) -> bool {
        self.flag(&crate::props::INTERACTIVE, ctx)
    }

    /// 是否可聚焦（进入 Tab 顺序，能获得键盘焦点）。
    ///
    /// 与 [`Self::is_interactive`] 刻意分开：按钮可交互但不可聚焦（Tab 不该停在
    /// 按钮上），文本框可聚焦但命中测试靠它自己的 `INTERACTIVE` 子节点。
    pub fn is_focusable(&self, ctx: Context<'_>) -> bool {
        self.flag(&crate::props::FOCUSABLE, ctx)
    }

    /// 当前是否拥有键盘焦点（由 `zephyra_core::input::focus::FocusState` 写入）。
    pub fn is_focused(&self, ctx: Context<'_>) -> bool {
        self.flag(&crate::props::FOCUSED, ctx)
    }

    /// 是否**可激活**：拥有焦点时 Space / Enter 触发点击（见 [`crate::props::ACTIVATABLE`]）。
    pub fn is_activatable(&self, ctx: Context<'_>) -> bool {
        self.flag(&crate::props::ACTIVATABLE, ctx)
    }

    /// 是否禁用。禁用节点不响应指针点击，也不参与键盘激活（见 [`crate::props::DISABLED`]）。
    pub fn is_disabled(&self, ctx: Context<'_>) -> bool {
        self.flag(&crate::props::DISABLED, ctx)
    }

    /// 读一个颜色属性，解析其中的资源键。
    pub(crate) fn color(
        &self,
        key: &crate::property::PropertyKey,
        ctx: Context<'_>,
    ) -> Option<crate::core::Color> {
        self.value(key, ctx)
            .and_then(|v| v.get::<crate::core::Color>())
    }

    /// 读一个属性值（本地→样式→继承→默认），并按当前主题解析其中的资源键。
    ///
    /// 返回 `Cow`：非资源值直接借用（零分配），资源键才现场解析。资源键解析失败
    /// （角色名拼错）时返回 `None` ——调用方据此决定降级，而不是拿到一个黑色。
    pub fn value<'a>(
        &'a self,
        key: &'a crate::property::PropertyKey,
        ctx: Context<'_>,
    ) -> Option<std::borrow::Cow<'a, crate::property::PropertyValue>> {
        let (raw, _source) = crate::property::resolve(self.props(), key, None);
        match crate::theme::resolve_resource(ctx.theme, raw) {
            Some(resolved) => Some(resolved),
            None if raw.is_resource() => None,
            None => Some(std::borrow::Cow::Borrowed(raw)),
        }
    }

    /// 读一个数值属性，缺省 0。
    pub(crate) fn number(&self, key: &crate::property::PropertyKey, ctx: Context<'_>) -> f32 {
        self.number_or(key, 0.0, ctx)
    }

    /// 读一个数值属性，带缺省。
    ///
    /// 过滤非有限值：属性默认值用 `NaN` 表示"未设置"，若直接透传会让
    /// `NaN` 混进几何计算并污染整条布局链（下游全变 `NaN`，且不会报错）。
    pub(crate) fn number_or(
        &self,
        key: &crate::property::PropertyKey,
        fallback: f32,
        ctx: Context<'_>,
    ) -> f32 {
        self.value(key, ctx)
            .and_then(|v| v.get::<f32>())
            .filter(|v| v.is_finite())
            .unwrap_or(fallback)
    }

    /// 读一个布尔属性。
    pub(crate) fn flag(&self, key: &crate::property::PropertyKey, ctx: Context<'_>) -> bool {
        self.value(key, ctx)
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false)
    }
}

/// `NaN` 表示"未设置"，转成 `None`。
fn finite(v: f32) -> Option<f32> {
    (v.is_finite() && v >= 0.0).then_some(v)
}

/// A3：`a` 是否比 `b` 晚写入（晚写 = 层叠胜出）。
///
/// 规则按 `(specificity, order)` 升序应用，`apply` 又按该顺序把声明写进
/// `PropertyStore::styled`，所以同层内的 `iter_styled()` 下标就是层叠先后。
/// 本地值层高于样式层。缺失的键返回 `None`，与 `Some` 比较恒为「更弱」，
/// 于是只有单条声明时结果与旧实现逐字节一致。
fn transform_key_written_later(node: &Node, a: &PropertyKey, b: &PropertyKey) -> bool {
    fn priority(node: &Node, key: &PropertyKey) -> Option<(u8, usize)> {
        let (_, source) = node.props().lookup(key)?;
        let rank = match source {
            ValueSource::Local => 3,
            ValueSource::Styled => 2,
            ValueSource::Inherited => 1,
            ValueSource::Default => 0,
        };
        let pos = node
            .props()
            .iter_styled()
            .position(|(k, _)| std::ptr::eq(k, key))
            .unwrap_or(0);
        Some((rank, pos))
    }
    priority(node, a) > priority(node, b)
}

/// 绘制缩放的合法化：非有限值与 `<= 0` 一律按"不缩放"处理。
///
/// 理由见 [`crate::props::SCALE_X`]：负值是镜像，而四类图元都没有镜像语义；
/// 非有限值会让顶点变 NaN（"整块不画"，症状离病因很远）。
fn sanitized_scale(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        1.0
    }
}

#[cfg(test)]
#[path = "../tests/unit/style_value_tests.rs"]
mod style_value_tests;
