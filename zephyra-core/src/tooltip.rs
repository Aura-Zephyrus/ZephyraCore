//! 原生提示气泡（tooltip）：把「悬停某个元素 + 短延迟」降成一条浮层绘制命令。
//!
//! # 为什么住在 core
//!
//! 「这一帧画什么」只能由 [`crate::frame::RenderFrame`] 决定（见
//! `crate::frame` 模块文档的契约）。tooltip 最终要进 [`crate::paint::DisplayList`]，
//! 而 DisplayList 是 core 与后端的唯一接口 —— 宿主不认识 `ElementKey`，也不认识
//! 属性表。所以这里只做**纯数据**：按名字取属性、算气泡矩形、产出 `Command`。
//! 后端无需改动，也不需要新的 overlay pass。

use std::time::Duration;

use crate::context::Context;
use crate::core::{Color, CornerRadius, Point, Rect};
use crate::decoration::Decorations;
use crate::filter::{BlendMode, FilterChain};
use crate::node::Node;
use crate::paint::{Command, DisplayList, Layer, SortKey};
use crate::property::PropertyValue;
use crate::text::TextStyle;
use crate::theme::roles;

/// tooltip 属性的规范名字。
///
/// # 为什么按名字而不是按 [`crate::property::PropertyKey`] 地址读取
///
/// `PropertyKey` 的身份是**地址**（见 `PropertyStore` 的文档），所以应用自己
/// 定义的 `PropertyKey::new("Accessibility.Tooltip", …)` 与本 crate 定义的
/// [`TOOLTIP`] 是两个不同的键。为了让现有应用「设了就生效」，这里按名字读。
pub const TOOLTIP_PROPERTY_NAME: &str = "Accessibility.Tooltip";

/// 框架规范的 tooltip 属性键。
///
/// 新代码可以用它；既有代码用自己的同名键也照样生效（见 [`TOOLTIP_PROPERTY_NAME`]）。
pub static TOOLTIP: crate::property::PropertyKey =
    crate::property::PropertyKey::new(TOOLTIP_PROPERTY_NAME, PropertyValue::StaticStr(""));

/// 默认悬停延迟。与 ViewStage 原 JS 的 tooltip 节奏同量级。
pub const DEFAULT_TOOLTIP_DELAY: Duration = Duration::from_millis(350);

/// 一条已解析的 tooltip：文字 + 锚点矩形（DIP，已布局）。
#[derive(Debug, Clone, PartialEq)]
pub struct TooltipTarget {
    /// 气泡里显示的文字。
    pub text: String,
    /// 触发元素的矩形，气泡挂在它下方（空间不够时翻到上方）。
    pub anchor: Rect,
}

/// 从一个节点读 tooltip 文字。
///
/// 本地值优先于样式值；空串等同于「没设」。
pub fn tooltip_text(node: &Node) -> Option<&str> {
    node.props()
        .iter_local()
        .chain(node.props().iter_styled())
        .find(|(key, _)| key.name() == TOOLTIP_PROPERTY_NAME)
        .and_then(|(_, value)| match value {
            PropertyValue::StaticStr(s) => Some(*s),
            PropertyValue::Str(s) => Some(s.as_ref()),
            _ => None,
        })
        .filter(|s| !s.is_empty())
}

/// `tooltip_text(node).is_some()` 的函数形式，供 `Option::is_some_and` 直接用。
pub fn tooltip_text_is_some(node: &Node) -> bool {
    tooltip_text(node).is_some()
}

/// 若节点带 tooltip，解析出气泡目标（文字 + 已布局矩形）。
pub fn target_for(node: &Node) -> Option<TooltipTarget> {
    Some(TooltipTarget {
        text: tooltip_text(node)?.to_string(),
        anchor: node.rect(),
    })
}

/// 把 tooltip 追加到 `DisplayList` 的 `Popup` 层（永远盖在内容之上）。
///
/// 没有文本引擎时什么都不画（与文本节点的降级语义一致）。
/// `viewport` 是 DIP 尺寸，用来把气泡夹回窗口内。
pub fn append(
    list: &mut DisplayList,
    target: &TooltipTarget,
    ctx: Context<'_>,
    viewport: (f32, f32),
) {
    let Some(engine) = ctx.engine else {
        return;
    };
    let style = TextStyle {
        size: 12.0,
        ..TextStyle::default()
    };
    let mut engine = engine.borrow_mut();
    let shaped = engine.shape(&target.text, &style, None);
    if shaped.size.width <= 0.0 || shaped.size.height <= 0.0 {
        return;
    }
    let (pad_x, pad_y, gap, edge) = (8.0_f32, 6.0_f32, 6.0_f32, 4.0_f32);
    let width = shaped.size.width + pad_x * 2.0;
    let height = shaped.size.height + pad_y * 2.0;
    let mut x = target.anchor.x.max(edge);
    let mut y = target.anchor.bottom() + gap;
    if x + width > viewport.0 - edge {
        x = (viewport.0 - width - edge).max(edge);
    }
    if y + height > viewport.1 - edge {
        let above = target.anchor.y - height - gap;
        y = if above >= edge {
            above
        } else {
            (viewport.1 - height - edge).max(edge)
        };
    }
    let Some((atlas, glyphs)) =
        engine.glyph_quads(&shaped, Point::new(x + pad_x, y + pad_y), &style)
    else {
        return;
    };
    let glyphs: std::sync::Arc<[crate::paint::GlyphQuad]> = glyphs.into();
    let fill = ctx
        .theme
        .role(roles::SURFACE_ALT)
        .unwrap_or_else(|| Color::rgba(0.12, 0.12, 0.14, 0.96));
    let stroke_color = ctx
        .theme
        .role(roles::STROKE)
        .unwrap_or_else(|| Color::rgba(0.5, 0.5, 0.5, 0.6));
    let text_color = ctx
        .theme
        .role(roles::CONTENT)
        .unwrap_or_else(|| Color::rgb(1.0, 1.0, 1.0));
    let bubble = Rect::new(x, y, width, height);
    let key = |order: u32| SortKey {
        layer: Layer::Popup,
        z: i32::MAX,
        order,
    };
    list.push(
        key(u32::MAX - 1),
        Command::Quad {
            rect: bubble,
            radius: CornerRadius { radius: 6.0 },
            shape: Default::default(),
            fill,
            stroke: Some((stroke_color, 1.0)),
            filter: FilterChain::none(),
            blend: BlendMode::default(),
            decorations: Decorations::none(),
        },
    );
    list.push(
        key(u32::MAX),
        Command::Text {
            atlas,
            glyphs,
            offset: Point::new(x + pad_x, y + pad_y),
            color: text_color,
            filter: FilterChain::none(),
            blend: BlendMode::default(),
        },
    );
}
