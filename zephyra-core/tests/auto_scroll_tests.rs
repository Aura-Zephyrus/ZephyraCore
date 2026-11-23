//! Engine-level tests for the document (root) scroller.
//!
//! Chrome's `LayoutView` is the document scroller **by construction**: its box is
//! the initial containing block (`layout_view.h:52-60`), it is laid out at a fixed
//! size equal to that block (`layout_view.cc:894-901`), and the full descendant
//! overflow is accumulated separately (`paint_layer_scrollable_area.cc:971-985`).
//! Our `MeasureResult { size, content }` is exactly that client/content split.
//!
//! Ordinary containers only become scrollers when they explicitly say
//! `overflow: auto|scroll` (`paint_layer_scrollable_area.cc:1788-1804`); the root
//! is the single unconditional case. These tests pin both halves of that rule.

use zephyra_core::context::{dark_context, Context};
use zephyra_core::core::{Rect, Size};
use zephyra_core::element::Element;
use zephyra_core::id::NodeTag;
use zephyra_core::layout::{layout, measure, Constraints, Direction, LayoutEnv, Overflow};
use zephyra_core::node::Node;
use zephyra_core::paint::{render, Command, DisplayList};
use zephyra_core::property::PropertyValue;
use zephyra_core::props;

const VIEWPORT: f32 = 800.0;

fn ctx() -> Context<'static> {
    dark_context()
}

fn bounds() -> Rect {
    Rect::new(0.0, 0.0, VIEWPORT, VIEWPORT)
}

fn column(children: Vec<Element>) -> Element {
    Element::new(NodeTag::Box)
        .with(
            &props::DIRECTION,
            PropertyValue::direction(Direction::Vertical),
        )
        .with_children(children)
}

/// `count` fixed-height boxes stacked vertically: total intrinsic height is
/// `count * height` (the engine's vertical stack gives children an unbounded
/// main-axis constraint, so they keep their declared height).
fn tall_children(count: usize, height: f32) -> Vec<Element> {
    (0..count)
        .map(|_| {
            Element::new(NodeTag::Box)
                .with(&props::HEIGHT, PropertyValue::float(height))
                .with(
                    &props::BACKGROUND,
                    PropertyValue::color(zephyra_core::core::Color::rgb(0.2, 0.4, 0.6)),
                )
        })
        .collect()
}

fn laid_out(element: &Element) -> Node {
    let mut node = Node::from_element(element);
    layout(&mut node, bounds(), ctx());
    node
}

/// Put the element under test inside a viewport-sized wrapper and return it.
/// The root itself is always laid out to `bounds`, so assertions about a node's
/// own measured size must be made on a child.
fn as_child(element: Element) -> Node {
    let root = column(vec![element]);
    let mut wrapper = Node::from_element(&root);
    layout(&mut wrapper, bounds(), ctx());
    wrapper.take_only_child()
}

/// The root is a viewport-sized `overflow: auto` container with no explicit
/// size and 1400px of content. Its client box must stop at the 800px window,
/// while its content box keeps the full 1400px so it can be scrolled.
#[test]
fn viewport_sized_auto_scroll_container_measures_to_window_height() {
    let element = column(tall_children(7, 200.0))
        .with(&props::OVERFLOW, PropertyValue::overflow(Overflow::Auto));
    let node = laid_out(&element);

    assert_eq!(
        node.rect(),
        bounds(),
        "the root's client box is the window viewport (Chrome LayoutView = ICB)"
    );
    assert_eq!(
        node.content_size().height,
        1400.0,
        "full descendant content must survive unbounded measurement"
    );
    assert!(
        node.content_size().height > node.rect().height,
        "content must exceed the client box, otherwise there is nothing to scroll"
    );

    // Children are laid out at their full intrinsic height, not compressed into
    // the viewport. The last 200px box starts at y=1200, well below y=800.
    let last = &node.children()[6];
    assert_eq!(last.rect().height, 200.0);
    assert!(
        last.rect().y > VIEWPORT,
        "content below the fold must keep its full rect (got y={})",
        last.rect().y
    );

    // The measured size (not just the arranged rect) is capped to the window.
    let mut measured = Node::from_element(&element);
    let size = measure(
        &mut measured,
        Constraints {
            min: Size::new(0.0, 0.0),
            max: Size::new(VIEWPORT, VIEWPORT),
        },
        &LayoutEnv::new(Size::new(VIEWPORT, VIEWPORT)),
        ctx(),
    );
    assert_eq!(
        size.height, VIEWPORT,
        "a 1400px content measured under an 800px viewport must report 800px"
    );
}

/// An explicit `height: 568px` scroll container is an ordinary container, not
/// the document scroller: its own height must remain 568px and its content must
/// remain larger than that box. This is the gallery `scroll` demo's contract.
#[test]
fn explicit_height_scroll_container_is_unchanged() {
    let element = column(tall_children(7, 200.0))
        .with(&props::HEIGHT, PropertyValue::float(568.0))
        .with(&props::OVERFLOW, PropertyValue::overflow(Overflow::Scroll));
    let node = as_child(element);

    assert_eq!(
        node.rect().height,
        568.0,
        "explicit height must win over the window viewport"
    );
    assert_eq!(
        node.content_size().height,
        1400.0,
        "the scroll content keeps its unbounded height"
    );
    assert!(
        node.content_size().height > node.rect().height,
        "explicit-size scroll containers still have scrollable overflow"
    );
}

/// `visible` and `hidden` never create a scroller: `visible` clips nothing and
/// `hidden` clips but is not scrollable. Only the root is unconditional.
#[test]
fn visible_and_hidden_overflow_never_scroll() {
    for overflow in [Overflow::Visible, Overflow::Hidden] {
        let element = column(tall_children(7, 200.0))
            .with(&props::OVERFLOW, PropertyValue::overflow(overflow));
        let node = as_child(element);

        assert!(
            !node.overflow(ctx()).scrollable(),
            "{overflow:?} must not be a scroll container"
        );
        assert_eq!(
            node.content_size().height,
            1400.0,
            "content is still measured to its full height for {overflow:?}"
        );
        match overflow {
            Overflow::Visible => assert_eq!(node.clip_rect(ctx()), None, "visible must not clip"),
            Overflow::Hidden => assert!(
                node.clip_rect(ctx()).is_some(),
                "hidden clips to its border box but does not scroll"
            ),
            _ => unreachable!(),
        }
    }
}

/// A small `overflow: auto` box with no explicit size must stay at its content
/// height. It must not inherit the root's window-sized client box: only the
/// root is a scroller by construction.
#[test]
fn small_non_viewport_container_does_not_become_scrollable() {
    let element = column(tall_children(1, 120.0))
        .with(&props::WIDTH, PropertyValue::float(200.0))
        .with(&props::OVERFLOW, PropertyValue::overflow(Overflow::Auto));
    let node = as_child(element);

    assert_eq!(
        node.rect(),
        Rect::new(0.0, 0.0, 200.0, 120.0),
        "a 200x120 auto-overflow box must keep its own size, not become viewport-sized"
    );
    assert_eq!(node.content_size().height, 120.0);
}

/// `scroll-offset-y` translates the children of the document scroller by
/// `-offset` while the scroller's own box stays put (paint's `descend_children`).
#[test]
fn scroll_offset_translates_scrolled_content() {
    let make = |offset: f32| {
        column(tall_children(7, 200.0))
            .with(&props::OVERFLOW, PropertyValue::overflow(Overflow::Auto))
            .with(&props::SCROLL_OFFSET_Y, PropertyValue::float(offset))
    };

    let first_quad_y = |offset: f32| {
        let node = laid_out(&make(offset));
        let mut list = DisplayList::new();
        render(&node, ctx(), &mut list);
        let found = list
            .iter()
            .find_map(|item| match &item.command {
                Command::Quad { rect, .. } if rect.height == 200.0 => Some(rect.y),
                _ => None,
            })
            .expect("the tall children emit quads");
        found
    };

    let at_zero = first_quad_y(0.0);
    let at_100 = first_quad_y(100.0);
    assert_eq!(
        at_zero - at_100,
        100.0,
        "scroll-offset-y=100 must move a child 100px up (got {at_zero} vs {at_100})"
    );
}
