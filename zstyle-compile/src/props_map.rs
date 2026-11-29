//! CSS 属性名 → `&'static PropertyKey` 的映射表。
//!
//! # 为什么 CSS 名字和 Rust 里的不一样
//!
//! CSS 惯例是 kebab-case（`corner-radius`），而 `zephyra_core::props` 用的是
//! PascalCase + 点（`CornerRadius`、`Text.Size`）。
//!
//! **用 kebab-case**，不是把 Rust 名直接搬过来。理由：「CSS 的写法 + 我们的语义」
//! 这个边界值这个成本——前端经验直接能用，而映射表本身是集中管理，
//! 加新属性只加一行。
//!
//! # 拼错怎么办
//!
//! 一律**报错**，并给出最接近的几个（见 [`super::errors`]）。绝不静默忽略——
//! 静默忽略的样式表比没有样式表更糟：设计者以为生效了。

use zephyra_core::property::PropertyKey;
use zephyra_core::props;

/// 一条映射：CSS 名 + 对应的属性键 + 「改它要不要重排」的中文说明。
///
/// # 为什么要带说明
///
/// 因为**编译期就能算出**这条声明会不会触发重排，而这对写样式表的人是真信息：
/// 写了 `text-size` 意味着改它要重排，比 `background` 贵。编译时给出来，
/// 写的时候就知道。
pub(crate) struct Prop {
    /// CSS 里的写法（kebab-case）。
    pub css: &'static str,
    pub key: &'static PropertyKey,
}

/// 全部受支持的 CSS 属性名。
///
/// ⚠️ 这张表是**唯一**的入口。加新属性 = 这里加一行，别处不用动。
/// ⚠️ 反过来，`props.rs` 里加了属性但这里没有 → 那个属性**样式表设不了**，
/// 而这不会有任何提示。所以 B2 里那条「props 与映射表对齐」的测试会红。
pub(crate) const PROPS: &[Prop] = &[
    // ---- 尺寸 / 间距（影响布局）----
    Prop {
        css: "width",
        key: &props::WIDTH,
    },
    Prop {
        css: "height",
        key: &props::HEIGHT,
    },
    Prop {
        css: "padding",
        key: &props::PADDING,
    },
    Prop {
        css: "spacing",
        key: &props::SPACING,
    },
    Prop {
        css: "collapsed",
        key: &props::COLLAPSED,
    },
    // 溢出处理：`visible` / `hidden` / `scroll` / `auto`。
    Prop {
        css: "overflow",
        key: &props::OVERFLOW,
    },
    // ---- 定位（影响布局）----
    Prop {
        css: "position",
        key: &props::POSITION,
    },
    Prop {
        css: "anchor",
        key: &props::ANCHOR,
    },
    Prop {
        css: "left",
        key: &props::LEFT,
    },
    Prop {
        css: "top",
        key: &props::TOP,
    },
    // ---- Flexbox 容器（影响布局）----
    //
    // `align-items` / `justify-content` / `gap` 与既有名字是**同一个键的两套 CSS
    // 名字**（`cross-align` / `main-align` / `spacing`）—— 语义只有一个，见
    // `zephyra_core::props` 里那段说明。
    Prop {
        css: "flex-direction",
        key: &props::FLEX_DIRECTION,
    },
    Prop {
        css: "flex-wrap",
        key: &props::FLEX_WRAP,
    },
    Prop {
        css: "align-content",
        key: &props::ALIGN_CONTENT,
    },
    Prop {
        css: "align-items",
        key: &props::CROSS_ALIGN,
    },
    Prop {
        css: "justify-content",
        key: &props::MAIN_ALIGN,
    },
    Prop {
        css: "gap",
        key: &props::SPACING,
    },
    // ---- 既有名字（与上面的 CSS 名同键）----
    Prop {
        css: "direction",
        key: &props::DIRECTION,
    },
    Prop {
        css: "cross-align",
        key: &props::CROSS_ALIGN,
    },
    Prop {
        css: "main-align",
        key: &props::MAIN_ALIGN,
    },
    // ---- Flexbox 子项（影响布局）----
    Prop {
        css: "align-self",
        key: &props::ALIGN_SELF,
    },
    Prop {
        css: "flex-grow",
        key: &props::FLEX_GROW,
    },
    Prop {
        css: "flex-shrink",
        key: &props::FLEX_SHRINK,
    },
    Prop {
        css: "flex-basis",
        key: &props::FLEX_BASIS,
    },
    Prop {
        css: "order",
        key: &props::ORDER,
    },
    // ---- 文本（影响布局）----
    Prop {
        css: "text-size",
        key: &props::TEXT_SIZE,
    },
    Prop {
        css: "text-line-height",
        key: &props::TEXT_LINE_HEIGHT,
    },
    Prop {
        css: "text-max-width",
        key: &props::TEXT_MAX_WIDTH,
    },
    // ---- 高级文字：影响测量/断行/基线 ----
    Prop {
        css: "text-letter-spacing",
        key: &props::TEXT_LETTER_SPACING,
    },
    Prop {
        css: "text-word-spacing",
        key: &props::TEXT_WORD_SPACING,
    },
    Prop {
        css: "text-paragraph-spacing",
        key: &props::TEXT_PARAGRAPH_SPACING,
    },
    Prop {
        css: "text-direction",
        key: &props::TEXT_DIRECTION,
    },
    Prop {
        css: "text-scale",
        key: &props::TEXT_SCALE,
    },
    Prop {
        css: "text-max-lines",
        key: &props::TEXT_MAX_LINES,
    },
    Prop {
        css: "text-ellipsis",
        key: &props::TEXT_ELLIPSIS,
    },
    Prop {
        css: "text-hyphens",
        key: &props::TEXT_HYPHENS,
    },
    Prop {
        css: "text-palette",
        key: &props::TEXT_PALETTE,
    },
    Prop {
        css: "text-strut",
        key: &props::TEXT_STRUT,
    },
    Prop {
        css: "text-variations",
        key: &props::TEXT_VARIATIONS,
    },
    Prop {
        css: "font-features",
        key: &props::FONT_FEATURES,
    },
    Prop {
        css: "text-path",
        key: &props::TEXT_PATH,
    },
    // ---- 只重绘 ----
    Prop {
        css: "background",
        key: &props::BACKGROUND,
    },
    Prop {
        css: "corner-radius",
        key: &props::CORNER_RADIUS,
    },
    Prop {
        css: "corner-shape",
        key: &props::CORNER_SHAPE,
    },
    Prop {
        css: "border-color",
        key: &props::BORDER_COLOR,
    },
    Prop {
        css: "border-width",
        key: &props::BORDER_WIDTH,
    },
    Prop {
        css: "opacity",
        key: &props::OPACITY,
    },
    // 绘制时偏移。**只重绘**：声明成 `PropertyKey::new`（不是 `::layout`），
    // 所以每帧改它不会触发重排 —— 那正是"绘制时插值偏移"的定义。
    Prop {
        css: "translate-x",
        key: &props::TRANSLATE_X,
    },
    Prop {
        css: "translate-y",
        key: &props::TRANSLATE_Y,
    },
    // 绘制时缩放（以元素中心为原点，只作用于本节点自身外观）。
    // 与偏移同为 `PropertyKey::new`，改它只重绘。
    Prop {
        css: "scale-x",
        key: &props::SCALE_X,
    },
    Prop {
        css: "scale-y",
        key: &props::SCALE_Y,
    },
    Prop {
        css: "layer",
        key: &props::LAYER,
    },
    Prop {
        css: "filter",
        key: &props::FILTER,
    },
    Prop {
        css: "blend-mode",
        key: &props::BLEND_MODE,
    },
    // 材质：高层表面语义（solid / frosted / glass），与 filter 正交。
    Prop {
        css: "material",
        key: &props::MATERIAL,
    },
    // 材质参数：独立于 material，覆盖 σ/厚度/倒角/色散/折射率。
    Prop {
        css: "material-params",
        key: &props::MATERIAL_PARAMS,
    },
    // 裁剪矩形：`clip-rect: x y w h`（DIP）。只重绘，不触发重排。
    Prop {
        css: "clip-rect",
        key: &props::CLIP_RECT,
    },
    // 滚动偏移（内容相对视口的偏移，DIP）。只重绘，不触发重排 ——
    // 滚动位置变了但盒子没变，正是「只重绘」的定义。
    Prop {
        css: "scroll-offset-x",
        key: &props::SCROLL_OFFSET_X,
    },
    Prop {
        css: "scroll-offset-y",
        key: &props::SCROLL_OFFSET_Y,
    },
    // 动画引用 / 进度 / 播放态：只重绘，不触发重排（时钟归应用侧 driver）。
    Prop {
        css: "animation",
        key: &props::ANIMATION,
    },
    Prop {
        css: "animation-progress",
        key: &props::ANIMATION_PROGRESS,
    },
    Prop {
        css: "animation-play-state",
        key: &props::ANIMATION_PLAY_STATE,
    },
    // 玻璃装饰：高光 / 外投影 / 内阴影（写在哪一侧由契约定，不由样式表定）。
    Prop {
        css: "decoration",
        key: &props::DECORATIONS,
    },
    // ---- 图像 / 图标 ----
    Prop {
        css: "image-texture",
        key: &props::IMAGE_TEXTURE,
    },
    Prop {
        css: "image-size",
        key: &props::IMAGE_SIZE,
    },
    Prop {
        css: "image-tint",
        key: &props::IMAGE_TINT,
    },
    Prop {
        css: "image-src",
        key: &props::IMAGE_SRC,
    },
    Prop {
        css: "icon-name",
        key: &props::ICON_NAME,
    },
    Prop {
        css: "icon-color",
        key: &props::ICON_COLOR,
    },
    // ---- 文本内容 / 颜色 ----
    Prop {
        css: "text",
        key: &props::TEXT,
    },
    Prop {
        css: "text-color",
        key: &props::TEXT_COLOR,
    },
    // ---- 高级文字：只重绘 ----
    Prop {
        css: "text-align",
        key: &props::TEXT_ALIGN,
    },
    Prop {
        css: "text-decoration",
        key: &props::TEXT_DECORATION,
    },
    Prop {
        css: "text-decoration-style",
        key: &props::TEXT_DECORATION_STYLE,
    },
    Prop {
        css: "text-decoration-mode",
        key: &props::TEXT_DECORATION_MODE,
    },
    Prop {
        css: "text-decoration-thickness",
        key: &props::TEXT_DECORATION_THICKNESS,
    },
    Prop {
        css: "text-decoration-offset",
        key: &props::TEXT_DECORATION_OFFSET,
    },
    Prop {
        css: "text-decoration-thickness-multiplier",
        key: &props::TEXT_DECORATION_THICKNESS_MULTIPLIER,
    },
    Prop {
        css: "text-embolden",
        key: &props::TEXT_EMBOLDEN,
    },
    Prop {
        css: "text-shadow",
        key: &props::TEXT_SHADOW,
    },
    Prop {
        css: "text-lcd",
        key: &props::TEXT_LCD,
    },
    Prop {
        css: "text-rotation",
        key: &props::TEXT_ROTATION,
    },
    // ---- 状态（行为，不是外观）----
    // ⚠️ 这三个虽然**不改外观**，但允许出现在样式表里：`:disabled` 一类伪类
    // 需要它们作为「选择依据」。立规禁的是「源码里写样式」，不是「样式表里设状态」。
    Prop {
        css: "interactive",
        key: &props::INTERACTIVE,
    },
    Prop {
        css: "selected",
        key: &props::SELECTED,
    },
    Prop {
        css: "disabled",
        key: &props::DISABLED,
    },
    // ===================================================================
    // ZSTYLE CSS-COVERAGE 集成 (P0–P5)
    // ===================================================================
    // 名字必须唯一（门禁测试会检查）；别名允许指向同一键但 CSS 名不同。
    // P0 / WP4 — filter / blend / glass
    // A2：`box-shadow` 是 `filter: drop-shadow(…)` 的语法糖，但必须占**独立键**，
    // 否则同规则里后写的 `filter:` 会按地址 upsert 盖掉它（阴影丢失）。
    Prop {
        css: "box-shadow",
        key: &props::BOX_SHADOW,
    },
    // P1 / WP5 — 伪状态与 zstyle 原生运动词汇
    Prop {
        css: "hovered",
        key: &props::HOVERED,
    },
    Prop {
        css: "pressed",
        key: &props::PRESSED,
    },
    Prop {
        css: "motion",
        key: &props::MOTION,
    },
    Prop {
        css: "motion-step",
        key: &props::MOTION_STEP,
    },
    Prop {
        css: "motion-duration",
        key: &props::MOTION_DURATION,
    },
    Prop {
        css: "motion-delay",
        key: &props::MOTION_DELAY,
    },
    Prop {
        css: "motion-easing",
        key: &props::MOTION_EASING,
    },
    Prop {
        css: "motion-iterations",
        key: &props::MOTION_ITERATIONS,
    },
    // P2 / WP1 — 排版
    Prop {
        css: "font-family",
        key: &props::FONT_FAMILY,
    },
    Prop {
        css: "font-weight",
        key: &props::FONT_WEIGHT,
    },
    Prop {
        css: "font-style",
        key: &props::FONT_STYLE,
    },
    Prop {
        css: "font-stretch",
        key: &props::FONT_STRETCH,
    },
    Prop {
        css: "font-optical-sizing",
        key: &props::FONT_OPTICAL_SIZING,
    },
    Prop {
        css: "font-size-adjust",
        key: &props::FONT_SIZE_ADJUST,
    },
    // 以下四个是**同一键的第二套 CSS 名**（别名，ptr::eq 成立）。
    Prop {
        css: "font-variation-settings",
        key: &props::TEXT_VARIATIONS,
    },
    Prop {
        css: "font-feature-settings",
        key: &props::FONT_FEATURES,
    },
    Prop {
        css: "line-height",
        key: &props::TEXT_LINE_HEIGHT,
    },
    Prop {
        css: "letter-spacing",
        key: &props::TEXT_LETTER_SPACING,
    },
    Prop {
        css: "word-spacing",
        key: &props::TEXT_WORD_SPACING,
    },
    Prop {
        css: "text-transform",
        key: &props::TEXT_TRANSFORM,
    },
    Prop {
        css: "white-space",
        key: &props::WHITE_SPACE,
    },
    Prop {
        css: "text-indent",
        key: &props::TEXT_INDENT,
    },
    Prop {
        css: "text-stroke",
        key: &props::TEXT_STROKE,
    },
    Prop {
        css: "text-emphasis",
        key: &props::TEXT_EMPHASIS,
    },
    Prop {
        css: "tab-size",
        key: &props::TAB_SIZE,
    },
    Prop {
        css: "text-decoration-line",
        key: &props::TEXT_DECORATION,
    },
    Prop {
        css: "text-decoration-color",
        key: &props::TEXT_DECORATION_COLOR,
    },
    Prop {
        css: "text-align-last",
        key: &props::TEXT_ALIGN_LAST,
    },
    // P3 / WP6 — 布局 (37 行，名字与 HANDLED_KEY_NAMES 一一对应)
    Prop {
        css: "z-index",
        key: &props::Z_INDEX,
    },
    Prop {
        css: "outline",
        key: &props::OUTLINE,
    },
    Prop {
        css: "outline-width",
        key: &props::OUTLINE_WIDTH,
    },
    Prop {
        css: "outline-color",
        key: &props::OUTLINE_COLOR,
    },
    Prop {
        css: "outline-style",
        key: &props::OUTLINE_STYLE,
    },
    Prop {
        css: "outline-offset",
        key: &props::OUTLINE_OFFSET,
    },
    Prop {
        css: "margin",
        key: &props::MARGIN,
    },
    Prop {
        css: "margin-top",
        key: &props::MARGIN_TOP,
    },
    Prop {
        css: "margin-right",
        key: &props::MARGIN_RIGHT,
    },
    Prop {
        css: "margin-bottom",
        key: &props::MARGIN_BOTTOM,
    },
    Prop {
        css: "margin-left",
        key: &props::MARGIN_LEFT,
    },
    Prop {
        css: "grid-template-columns",
        key: &props::GRID_TEMPLATE_COLUMNS,
    },
    Prop {
        css: "grid-template-rows",
        key: &props::GRID_TEMPLATE_ROWS,
    },
    Prop {
        css: "grid-auto-flow",
        key: &props::GRID_AUTO_FLOW,
    },
    Prop {
        css: "grid-area",
        key: &props::GRID_AREA,
    },
    Prop {
        css: "mask-image",
        key: &props::MASK_IMAGE,
    },
    Prop {
        css: "mask-mode",
        key: &props::MASK_MODE,
    },
    Prop {
        css: "mask-composite",
        key: &props::MASK_COMPOSITE,
    },
    Prop {
        css: "padding-top",
        key: &props::PADDING_TOP,
    },
    Prop {
        css: "padding-right",
        key: &props::PADDING_RIGHT,
    },
    Prop {
        css: "padding-bottom",
        key: &props::PADDING_BOTTOM,
    },
    Prop {
        css: "padding-left",
        key: &props::PADDING_LEFT,
    },
    Prop {
        css: "overflow-x",
        key: &props::OVERFLOW_X,
    },
    Prop {
        css: "overflow-y",
        key: &props::OVERFLOW_Y,
    },
    Prop {
        css: "overflow-clip-margin",
        key: &props::OVERFLOW_CLIP_MARGIN,
    },
    Prop {
        css: "aspect-ratio",
        key: &props::ASPECT_RATIO,
    },
    Prop {
        css: "box-sizing",
        key: &props::BOX_SIZING,
    },
    Prop {
        css: "sticky-top",
        key: &props::STICKY_TOP,
    },
    Prop {
        css: "scroll-behavior",
        key: &props::SCROLL_BEHAVIOR,
    },
    Prop {
        css: "scroll-snap-type",
        key: &props::SCROLL_SNAP_TYPE,
    },
    Prop {
        css: "scrollbar-width",
        key: &props::SCROLLBAR_WIDTH,
    },
    Prop {
        css: "object-fit",
        key: &props::OBJECT_FIT,
    },
    Prop {
        css: "object-position",
        key: &props::OBJECT_POSITION,
    },
    Prop {
        css: "image-rendering",
        key: &props::IMAGE_RENDERING,
    },
    Prop {
        css: "stroke-width",
        key: &props::STROKE_WIDTH,
    },
    Prop {
        css: "stroke-color",
        key: &props::STROKE_COLOR,
    },
    Prop {
        css: "fill-rule",
        key: &props::FILL_RULE,
    },
    // P4 / WP2 — 变换（既有 translate-x/y、scale-x/y 不动）
    Prop {
        css: "translate",
        key: &props::TRANSLATE,
    },
    Prop {
        css: "scale",
        key: &props::SCALE,
    },
    Prop {
        css: "rotate",
        key: &props::ROTATE,
    },
    Prop {
        css: "skew-x",
        key: &props::SKEW_X,
    },
    Prop {
        css: "skew-y",
        key: &props::SKEW_Y,
    },
    Prop {
        css: "transform-origin",
        key: &props::TRANSFORM_ORIGIN,
    },
    Prop {
        css: "transform",
        key: &props::TRANSFORM,
    },
    // P5 / WP3 — 背景与渐变（全部 🔴 语法层；`background` 已有映射）
    Prop {
        css: "background-color",
        key: &props::BACKGROUND_COLOR,
    },
    Prop {
        css: "background-image",
        key: &props::BACKGROUND_IMAGE,
    },
    Prop {
        css: "background-position",
        key: &props::BACKGROUND_POSITION,
    },
    Prop {
        css: "background-size",
        key: &props::BACKGROUND_SIZE,
    },
    Prop {
        css: "background-repeat",
        key: &props::BACKGROUND_REPEAT,
    },
    Prop {
        css: "background-clip",
        key: &props::BACKGROUND_CLIP,
    },
    Prop {
        css: "background-origin",
        key: &props::BACKGROUND_ORIGIN,
    },
    Prop {
        css: "background-attachment",
        key: &props::BACKGROUND_ATTACHMENT,
    },
    Prop {
        css: "background-blend-mode",
        key: &props::BACKGROUND_BLEND_MODE,
    },
];

/// 按 CSS 名查属性键。
pub(crate) fn lookup(css_name: &str) -> Option<&'static PropertyKey> {
    PROPS.iter().find(|p| p.css == css_name).map(|p| p.key)
}

/// 全部 CSS 名（报错时列最接近的用）。
pub(crate) fn all_css_names() -> impl Iterator<Item = &'static str> {
    PROPS.iter().map(|p| p.css)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_maps_kebab_case_names_to_the_exact_static_keys() {
        assert!(std::ptr::eq(lookup("width").unwrap(), &props::WIDTH));
        assert!(std::ptr::eq(
            lookup("corner-radius").unwrap(),
            &props::CORNER_RADIUS
        ));
        assert!(std::ptr::eq(
            lookup("text-size").unwrap(),
            &props::TEXT_SIZE
        ));
        // 三个别名指向**同一个**键，不能各开一个新键。
        assert!(std::ptr::eq(lookup("gap").unwrap(), &props::SPACING));
        assert!(std::ptr::eq(lookup("spacing").unwrap(), &props::SPACING));
        assert!(std::ptr::eq(
            lookup("align-items").unwrap(),
            &props::CROSS_ALIGN
        ));
        assert!(std::ptr::eq(
            lookup("cross-align").unwrap(),
            &props::CROSS_ALIGN
        ));
        assert!(std::ptr::eq(
            lookup("justify-content").unwrap(),
            &props::MAIN_ALIGN
        ));
        assert!(std::ptr::eq(
            lookup("main-align").unwrap(),
            &props::MAIN_ALIGN
        ));
        // P2 新增别名：CSS 名不同，键必须仍是同一个地址。
        for (alias, canonical) in [
            ("font-variation-settings", "text-variations"),
            ("font-feature-settings", "font-features"),
            ("line-height", "text-line-height"),
            ("letter-spacing", "text-letter-spacing"),
            ("word-spacing", "text-word-spacing"),
            ("text-decoration-line", "text-decoration"),
        ] {
            assert!(
                std::ptr::eq(lookup(alias).unwrap(), lookup(canonical).unwrap()),
                "{alias} must alias {canonical}"
            );
        }
        // A2: box-shadow 有独立键，不再与 filter 共用 FILTER 槽。
        assert!(std::ptr::eq(
            lookup("box-shadow").unwrap(),
            &props::BOX_SHADOW
        ));
        assert!(!std::ptr::eq(lookup("box-shadow").unwrap(), &props::FILTER));
    }

    #[test]
    fn lookup_is_exact_and_rejects_unknown_or_misspelled_names() {
        for name in [
            "Width",
            "WIDTH",
            "cornerRadius",
            "corner_radius",
            "coner-radius",
            "backgrund-color",
            "display",
            "color",
            "",
        ] {
            assert!(lookup(name).is_none(), "name={name}");
        }
    }

    #[test]
    fn all_css_names_covers_every_mapping_and_agrees_with_lookup() {
        let names: Vec<&'static str> = all_css_names().collect();
        assert_eq!(names.len(), PROPS.len());
        for prop in PROPS {
            assert!(names.contains(&prop.css), "missing name {}", prop.css);
            assert!(
                std::ptr::eq(lookup(prop.css).unwrap(), prop.key),
                "lookup disagrees for {}",
                prop.css
            );
        }
        // 名字是唯一入口：表里不该有重复的 CSS 名。
        for (i, name) in names.iter().enumerate() {
            assert!(!names[i + 1..].contains(name), "duplicate css name {name}");
        }
    }

    /// A2：同一条规则里的 `box-shadow` 与 `filter` 必须落成两个不同的键，
    /// 否则 apply 按地址 upsert 会让后写的 filter 盖掉 drop-shadow。
    #[test]
    fn box_shadow_and_filter_share_a_rule_without_colliding_keys() {
        let src = "box.hero { box-shadow: 0 4px 8px #00000080; filter: blur(2px); }\n";
        let parsed = crate::parse::parse("a2.zstyle", src);
        assert!(parsed.is_ok(), "errors: {:?}", parsed.errors);
        let decls = &parsed.sheet.rules()[0].declarations;
        assert_eq!(decls.len(), 2, "两个声明都要保留");
        assert!(!std::ptr::eq(decls[0].key, decls[1].key), "键必须不同");
        assert!(std::ptr::eq(decls[0].key, &props::BOX_SHADOW));
        assert!(std::ptr::eq(decls[1].key, &props::FILTER));
        for d in decls {
            assert!(
                d.value.get::<zephyra_core::filter::FilterChain>().is_some(),
                "两条都应是滤镜链"
            );
        }
        // 新键必须在 core 注册表里，否则 ZST1 编码按 by_name + 指针相等会拒绝它。
        assert!(
            crate::encode::encode(&parsed.sheet).is_ok(),
            "BOX_SHADOW must be ZST1-encodable"
        );
    }
}
