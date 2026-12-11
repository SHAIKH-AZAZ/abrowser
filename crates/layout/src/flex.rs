//! Flex and grid containers (Blink: `core/layout/flex/`, `core/layout/grid/`), laid out by
//! taffy. Each outermost container gets one taffy tree: flex/grid items that are containers
//! themselves are taffy nodes too, and every other item is a leaf that our block and inline
//! code measures and lays out.

use style::{
    Align, AutoFlow, BoxSizing, Breadth, ComputedStyle, Direction, Display, FlexDirection,
    FlexWrap, GridLine, Length, Repeat, Track, TrackItem,
};
use taffy as tf;

use crate::box_tree::{BlockBox, Content};
use crate::{Cx, Fragment, Rect, Used};

/// Lay out a container's `items` in its content box: `width` wide, `height` tall if definite,
/// else between the `bounds` (min- and max-height), with its top-left at `origin`. Returns
/// the content height.
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout(
    cx: &mut Cx,
    container: &BlockBox,
    items: &[BlockBox],
    width: f32,
    height: Option<f32>,
    (min, max): (f32, f32),
    origin: (f32, f32),
    out: &mut Vec<Fragment>,
) -> f32 {
    let mut tree: tf::TaffyTree<usize> = tf::TaffyTree::new();
    // Our block layout is fractional too: rounding only here would disagree at the edges.
    tree.disable_rounding();
    let mut leaves = Vec::new();
    let style = cx.style(container.style_node);
    let row = matches!(
        style.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    );
    let item_bases = Bases {
        width: Some(width),
        height,
        main: if row { Some(width) } else { height },
        ..Bases::default()
    };
    let children: Vec<tf::NodeId> = items
        .iter()
        .map(|item| add(cx, &mut tree, item, &mut leaves, item_bases))
        .collect();
    // The root is the container's content box: its own edges are already laid out.
    let bases = Bases {
        inner_width: Some(width),
        inner_height: height,
        ..Bases::default()
    };
    let mut root = to_taffy(style, true, bases);
    root.margin = tf::Rect::length(0.0);
    root.padding = tf::Rect::length(0.0);
    root.border = tf::Rect::length(0.0);
    root.box_sizing = tf::BoxSizing::ContentBox;
    root.size = tf::Size {
        width: tf::Dimension::length(width),
        height: height.map_or(tf::Dimension::auto(), tf::Dimension::length),
    };
    // An auto height between min- and max-height: free space for stretched grid tracks and
    // growing column flex items (Grid §11.8, Flexbox §9.2).
    root.min_size = tf::Size {
        width: tf::LengthPercentageAuto::auto(),
        height: tf::LengthPercentageAuto::length(min),
    };
    root.max_size = tf::Size {
        width: tf::LengthPercentageAuto::auto(),
        height: if max.is_finite() {
            tf::LengthPercentageAuto::length(max)
        } else {
            tf::LengthPercentageAuto::auto()
        },
    };
    let root = tree.new_with_children(root, &children).expect("valid tree");
    let available = tf::Size {
        width: tf::AvailableSpace::Definite(width),
        height: height.map_or(tf::AvailableSpace::MaxContent, tf::AvailableSpace::Definite),
    };
    tree.compute_layout_with_measure(root, available, |input, _, leaf, style| {
        // A container without items is a childless node too, with no context: empty.
        let item = leaf.map(|&mut i| leaves[i]);
        tf::compute_leaf_layout(
            input,
            style,
            |_, _| 0.0,
            |known, space| {
                let Some(item) = item else {
                    return known.unwrap_or(tf::Size::ZERO);
                };
                let width = known.width.unwrap_or_else(|| {
                    let (min, max) = cx.intrinsic(item);
                    match space.width {
                        tf::AvailableSpace::MinContent => min,
                        tf::AvailableSpace::MaxContent => max,
                        tf::AvailableSpace::Definite(w) => w.min(max).max(min),
                    }
                });
                let height = known
                    .height
                    .unwrap_or_else(|| cx.content_height(item, width));
                tf::Size { width, height }
            },
        )
    })
    .expect("layout");
    for (item, node) in items.iter().zip(children) {
        out.push(place(cx, &tree, item, node, origin, (width, height)));
    }
    tree.layout(root).expect("laid out").size.height
}

/// What a box's percentages resolve against, where known before taffy runs. Taffy resolves
/// plain percentages itself; these are for `calc()` mixing px and %, which it can't.
#[derive(Clone, Copy, Default)]
struct Bases {
    /// The parent's content box: sizes, and margins and padding (both of the width).
    width: Option<f32>,
    height: Option<f32>,
    /// The parent's main size, for `flex-basis`.
    main: Option<f32>,
    /// The box's own content box: grid tracks and gaps.
    inner_width: Option<f32>,
    inner_height: Option<f32>,
}

/// Add `item` (and, for a nested container, its items) to `tree`.
fn add<'b>(
    cx: &Cx,
    tree: &mut tf::TaffyTree<usize>,
    item: &'b BlockBox,
    leaves: &mut Vec<&'b BlockBox>,
    bases: Bases,
) -> tf::NodeId {
    let container = matches!(item.content, Content::Items(_));
    let style = match item.node {
        Some(node) => to_taffy(cx.style(node), container, bases),
        None => tf::Style {
            display: tf::Display::Block,
            ..tf::Style::DEFAULT
        },
    };
    match &item.content {
        Content::Items(children) => {
            let children: Vec<_> = children
                .iter()
                .map(|c| add(cx, tree, c, leaves, Bases::default()))
                .collect();
            tree.new_with_children(style, &children)
        }
        _ => {
            leaves.push(item);
            tree.new_leaf_with_context(style, leaves.len() - 1)
        }
    }
    .expect("valid tree")
}

/// The fragment for `item`, whose parent's border box is at `origin` and whose content box
/// (its containing block) is `cb` in size.
fn place(
    cx: &mut Cx,
    tree: &tf::TaffyTree<usize>,
    item: &BlockBox,
    node: tf::NodeId,
    origin: (f32, f32),
    cb: (f32, Option<f32>),
) -> Fragment {
    let l = tree.layout(node).expect("laid out");
    let (x, y) = (origin.0 + l.location.x, origin.1 + l.location.y);
    let rect = Rect {
        x,
        y,
        width: l.size.width,
        height: l.size.height,
    };
    let sides = |r: tf::Rect<f32>| [r.top, r.right, r.bottom, r.left];
    let (border, padding) = (sides(l.border), sides(l.padding));
    let edges = |a: usize, b: usize| border[a] + border[b] + padding[a] + padding[b];
    let mut fragment = match &item.content {
        Content::Items(items) => {
            let content = (
                (rect.width - edges(1, 3)).max(0.0),
                Some((rect.height - edges(0, 2)).max(0.0)),
            );
            let nodes = tree.children(node).expect("laid out");
            let children = items
                .iter()
                .zip(nodes)
                .map(|(c, n)| place(cx, tree, c, n, (x, y), content))
                .collect();
            let content_origin = (x + border[3] + padding[3], y + border[0] + padding[0]);
            for (_, oof) in &item.out_of_flow {
                cx.statics
                    .insert(oof.node.expect("elements"), content_origin);
            }
            Fragment {
                node: item.node,
                rect,
                children,
                text: None,
            }
        }
        _ => {
            let used = Used {
                margin: [0.0; 4],
                border,
                padding,
                width: (rect.width - edges(1, 3)).max(0.0),
            };
            let height = (rect.height - edges(0, 2)).max(0.0);
            // A flex or grid item establishes a new formatting context: no margin collapsing
            // through it, which taffy wouldn't know about.
            cx.lay_out(item, &used, x, y, Some(height), crate::UNBOUNDED, true)
        }
    };
    cx.finish(item, &mut fragment, cb.0, cb.1);
    fragment
}

/// `style` as taffy sees it. `container`: does this box lay out its items with taffy?
fn to_taffy(style: &ComputedStyle, container: bool, bases: Bases) -> tf::Style {
    let dim = |l: Length, basis| match resolve(l, basis) {
        Some(Ok(px)) => tf::Dimension::length(px),
        Some(Err(p)) => tf::Dimension::percent(p / 100.0),
        None => tf::Dimension::auto(),
    };
    let lpa = |l: Length, basis| match resolve(l, basis) {
        Some(Ok(px)) => tf::LengthPercentageAuto::length(px),
        Some(Err(p)) => tf::LengthPercentageAuto::percent(p / 100.0),
        None => tf::LengthPercentageAuto::auto(),
    };
    let lp = |l: Length, basis| match resolve(l, basis) {
        Some(Ok(px)) => tf::LengthPercentage::length(px),
        Some(Err(p)) => tf::LengthPercentage::percent(p / 100.0),
        None => tf::LengthPercentage::length(0.0),
    };
    let [t, r, b, l] = [0, 1, 2, 3];
    let rect = |v: [Length; 4]| tf::Rect {
        top: v[t],
        right: v[r],
        bottom: v[b],
        left: v[l],
    };
    let bw = style.border_width;
    tf::Style {
        display: match style.display {
            Display::Flex | Display::InlineFlex if container => tf::Display::Flex,
            Display::Grid | Display::InlineGrid if container => tf::Display::Grid,
            _ => tf::Display::Block,
        },
        box_sizing: match style.box_sizing {
            BoxSizing::ContentBox => tf::BoxSizing::ContentBox,
            BoxSizing::BorderBox => tf::BoxSizing::BorderBox,
        },
        direction: match style.direction {
            Direction::Ltr => tf::Direction::Ltr,
            Direction::Rtl => tf::Direction::Rtl,
        },
        size: tf::Size {
            width: dim(style.width, bases.width),
            height: dim(style.height, bases.height),
        },
        min_size: tf::Size {
            width: lpa(style.min_width, bases.width),
            height: lpa(style.min_height, bases.height),
        },
        max_size: tf::Size {
            width: style
                .max_width
                .map_or(tf::LengthPercentageAuto::auto(), |l| lpa(l, bases.width)),
            height: style
                .max_height
                .map_or(tf::LengthPercentageAuto::auto(), |l| lpa(l, bases.height)),
        },
        margin: rect(style.margin).map(|l| lpa(l, bases.width)),
        padding: rect(style.padding).map(|l| lp(l, bases.width)),
        border: tf::Rect {
            top: tf::LengthPercentage::length(bw[t]),
            right: tf::LengthPercentage::length(bw[r]),
            bottom: tf::LengthPercentage::length(bw[b]),
            left: tf::LengthPercentage::length(bw[l]),
        },
        align_items: items_alignment(style.align_items).unwrap_or(tf::AlignItems::NORMAL),
        justify_items: items_alignment(style.justify_items).unwrap_or(tf::AlignItems::NORMAL),
        align_self: items_alignment(style.align_self),
        justify_self: items_alignment(style.justify_self),
        align_content: content_alignment(style.align_content),
        justify_content: content_alignment(style.justify_content),
        gap: tf::Size {
            width: lp(style.column_gap, bases.inner_width),
            height: lp(style.row_gap, bases.inner_height),
        },
        flex_direction: match style.flex_direction {
            FlexDirection::Row => tf::FlexDirection::Row,
            FlexDirection::RowReverse => tf::FlexDirection::RowReverse,
            FlexDirection::Column => tf::FlexDirection::Column,
            FlexDirection::ColumnReverse => tf::FlexDirection::ColumnReverse,
        },
        flex_wrap: match style.flex_wrap {
            FlexWrap::Nowrap => tf::FlexWrap::NoWrap,
            FlexWrap::Wrap => tf::FlexWrap::Wrap,
            FlexWrap::WrapReverse => tf::FlexWrap::WrapReverse,
        },
        flex_basis: dim(style.flex_basis, bases.main),
        flex_grow: style.flex_grow,
        flex_shrink: style.flex_shrink,
        grid_template_columns: style
            .grid_template_columns
            .iter()
            .map(|i| template(i, bases.inner_width))
            .collect(),
        grid_template_rows: style
            .grid_template_rows
            .iter()
            .map(|i| template(i, bases.inner_height))
            .collect(),
        grid_auto_columns: style
            .grid_auto_columns
            .iter()
            .map(|t| track(t, bases.inner_width))
            .collect(),
        grid_auto_rows: style
            .grid_auto_rows
            .iter()
            .map(|t| track(t, bases.inner_height))
            .collect(),
        grid_auto_flow: match style.grid_auto_flow {
            AutoFlow {
                column: false,
                dense: false,
            } => tf::GridAutoFlow::Row,
            AutoFlow {
                column: false,
                dense: true,
            } => tf::GridAutoFlow::RowDense,
            AutoFlow {
                column: true,
                dense: false,
            } => tf::GridAutoFlow::Column,
            AutoFlow {
                column: true,
                dense: true,
            } => tf::GridAutoFlow::ColumnDense,
        },
        grid_row: tf::Line {
            start: placement(style.grid_row[0]),
            end: placement(style.grid_row[1]),
        },
        grid_column: tf::Line {
            start: placement(style.grid_column[0]),
            end: placement(style.grid_column[1]),
        },
        ..tf::Style::DEFAULT
    }
}

/// px (`Ok`), a percentage (`Err`), or `None` for `auto`. Mixed `calc()`, `min()` and
/// `max()` need the basis.
/// TODO(spec): those where the basis isn't known here (taffy resolves calc to 0), and
/// content-based sizes (taffy sizes `auto` items by content anyway).
fn resolve(l: Length, basis: Option<f32>) -> Option<Result<f32, f32>> {
    match l {
        Length::Percent(p) => Some(Err(p)),
        _ => l.px(basis).map(Ok),
    }
}

/// `align-items`, `align-self` and the `justify-` ones; `None` for `auto` and the rest.
fn items_alignment(a: Align) -> Option<tf::AlignItems> {
    Some(match a {
        Align::Normal => tf::AlignItems::NORMAL,
        Align::Start | Align::Left => tf::AlignItems::START,
        Align::End | Align::Right => tf::AlignItems::END,
        Align::FlexStart => tf::AlignItems::FLEX_START,
        Align::FlexEnd => tf::AlignItems::FLEX_END,
        Align::SelfStart => tf::AlignItems::SELF_START,
        Align::SelfEnd => tf::AlignItems::SELF_END,
        Align::Center => tf::AlignItems::CENTER,
        Align::Stretch => tf::AlignItems::STRETCH,
        Align::Baseline => tf::AlignItems::BASELINE,
        Align::Auto | Align::SpaceBetween | Align::SpaceAround | Align::SpaceEvenly => {
            return None;
        }
    })
}

fn content_alignment(a: Align) -> tf::AlignContent {
    match a {
        Align::Start | Align::Left => tf::AlignContent::START,
        Align::End | Align::Right => tf::AlignContent::END,
        Align::FlexStart => tf::AlignContent::FLEX_START,
        Align::FlexEnd => tf::AlignContent::FLEX_END,
        Align::Center => tf::AlignContent::CENTER,
        Align::Stretch => tf::AlignContent::STRETCH,
        Align::SpaceBetween => tf::AlignContent::SPACE_BETWEEN,
        Align::SpaceAround => tf::AlignContent::SPACE_AROUND,
        Align::SpaceEvenly => tf::AlignContent::SPACE_EVENLY,
        _ => tf::AlignContent::NORMAL,
    }
}

fn template(item: &TrackItem<Length>, basis: Option<f32>) -> tf::GridTemplateComponent<String> {
    match item {
        TrackItem::Track(t) => tf::GridTemplateComponent::Single(track(t, basis)),
        TrackItem::Repeat(count, tracks) => {
            tf::GridTemplateComponent::Repeat(tf::GridTemplateRepetition {
                count: match *count {
                    Repeat::Count(n) => tf::RepetitionCount::Count(n),
                    Repeat::AutoFill => tf::RepetitionCount::AutoFill,
                    Repeat::AutoFit => tf::RepetitionCount::AutoFit,
                },
                tracks: tracks.iter().map(|t| track(t, basis)).collect(),
                line_names: Vec::new(),
            })
        }
    }
}

fn track(t: &Track<Length>, basis: Option<f32>) -> tf::TrackSizingFunction {
    let min = |b: &Breadth<Length>| match b {
        Breadth::Length(l) => match resolve(*l, basis) {
            Some(Ok(px)) => tf::MinTrackSizingFunction::length(px),
            Some(Err(p)) => tf::MinTrackSizingFunction::percent(p / 100.0),
            None => tf::MinTrackSizingFunction::auto(),
        },
        Breadth::MinContent => tf::MinTrackSizingFunction::min_content(),
        Breadth::MaxContent => tf::MinTrackSizingFunction::max_content(),
        Breadth::Auto | Breadth::Fr(_) => tf::MinTrackSizingFunction::auto(),
    };
    let max = |b: &Breadth<Length>| match b {
        Breadth::Length(l) => match resolve(*l, basis) {
            Some(Ok(px)) => tf::MaxTrackSizingFunction::length(px),
            Some(Err(p)) => tf::MaxTrackSizingFunction::percent(p / 100.0),
            None => tf::MaxTrackSizingFunction::auto(),
        },
        &Breadth::Fr(f) => tf::MaxTrackSizingFunction::fr(f),
        Breadth::MinContent => tf::MaxTrackSizingFunction::min_content(),
        Breadth::MaxContent => tf::MaxTrackSizingFunction::max_content(),
        Breadth::Auto => tf::MaxTrackSizingFunction::auto(),
    };
    match t {
        Track::Single(b) => tf::MinMax {
            min: min(b),
            max: max(b),
        },
        Track::MinMax(a, b) => tf::MinMax {
            min: min(a),
            max: max(b),
        },
        Track::FitContent(l) => tf::MinMax {
            min: tf::MinTrackSizingFunction::auto(),
            max: match resolve(*l, basis) {
                Some(Err(p)) => tf::MaxTrackSizingFunction::fit_content_percent(p / 100.0),
                Some(Ok(px)) => tf::MaxTrackSizingFunction::fit_content_px(px),
                None => tf::MaxTrackSizingFunction::auto(),
            },
        },
    }
}

fn placement(line: GridLine) -> tf::GridPlacement<String> {
    match line {
        GridLine::Auto => tf::GridPlacement::Auto,
        GridLine::Line(n) => tf::style_helpers::line(n),
        GridLine::Span(n) => tf::style_helpers::span(n),
    }
}
