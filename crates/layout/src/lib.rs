//! blink/core/layout: box tree, block layout (CSS 2.1 §10), inline layout, and flex/grid
//! through taffy, producing a fragment tree (LayoutNG's physical fragments) in page
//! coordinates.

mod box_tree;
mod flex;
mod inline;
mod positioned;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

pub use cosmic_text::{Buffer, FontSystem};
use dom::{Document, NodeId};
use style::{BoxSizing, ComputedStyle, Display, Length, Overflow, Sizing};

use box_tree::{BlockBox, Content};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// A laid-out block box.
pub struct Fragment {
    /// The element, or `None` for an anonymous block.
    pub node: Option<NodeId>,
    /// The border box.
    pub rect: Rect,
    pub children: Vec<Fragment>,
    /// The paragraph, for a block holding inline content.
    pub text: Option<Arc<Paragraph>>,
}

pub use inline::{TextRun, is_placeholder};

/// Shaped, line-broken text. Each glyph's `metadata` is the `NodeId` it takes style from.
#[derive(Clone)]
pub struct Paragraph {
    /// Top-left of the content box the lines sit in.
    pub x: f32,
    pub y: f32,
    pub runs: Vec<TextRun>,
    pub first_text: String,
    /// The first `atomic_count` children of the owning fragment are atomic inlines.
    pub atomic_count: usize,
    /// Inline boxes that paint a background or border: the element, and its border box on a
    /// line, relative to (`x`, `y`). One per line it is on.
    pub boxes: Vec<(NodeId, Rect)>,
}

/// Lay out the document in a `width` x `height` viewport. `None` if nothing renders.
pub fn layout(
    doc: &Document,
    styles: &[Option<ComputedStyle>],
    fonts: &mut FontSystem,
    (width, height): (f32, f32),
) -> Option<Fragment> {
    let root = box_tree::build(doc, styles)?;
    let mut cx = Cx {
        styles,
        fonts,
        statics: HashMap::new(),
    };
    // The root's margins never collapse; the viewport is its containing block.
    let top = cx.used(&root, width).margin[0];
    let mut fragment = cx.block(&root, 0.0, width, Some(height), top, true);
    let viewport = Rect {
        x: 0.0,
        y: 0.0,
        width,
        height,
    };
    cx.finish_root(&root, &mut fragment, viewport);
    Some(fragment)
}

/// A font system with `fonts` and the placeholder face, with generics mapped to the first input.
/// Deterministic across machines: tests use it with Ahem, as Chromium's web tests do.
pub fn fonts_from_data(fonts: Vec<Vec<u8>>) -> FontSystem {
    let mut db = fontdb::Database::new();
    for data in fonts {
        db.load_font_data(data);
    }
    let first = db
        .faces()
        .next()
        .and_then(|f| f.families.first())
        .map(|(n, _)| n.clone());
    if let Some(family) = first {
        db.set_serif_family(&family);
        db.set_sans_serif_family(&family);
        db.set_monospace_family(&family);
        db.set_cursive_family(&family);
        db.set_fantasy_family(&family);
    }
    let mut fonts = FontSystem::new_with_locale_and_db("en-US".into(), db);
    add_placeholder_font(&mut fonts);
    fonts
}

/// Register the zero-advance face used for inline placeholders.
pub fn add_placeholder_font(fonts: &mut FontSystem) {
    let query = fontdb::Query {
        families: &[fontdb::Family::Name(inline::PLACEHOLDER_FAMILY)],
        ..fontdb::Query::default()
    };
    if fonts.db().query(&query).is_none() {
        fonts
            .db_mut()
            .load_font_data(include_bytes!("../fonts/placeholder.ttf").to_vec());
    }
    debug_assert!(fonts.db().query(&query).is_some());
}

pub(crate) struct Cx<'a> {
    styles: &'a [Option<ComputedStyle>],
    pub(crate) fonts: &'a mut FontSystem,
    /// Where each out-of-flow box would have been in flow: its static position.
    statics: HashMap<NodeId, (f32, f32)>,
}

/// No min- or max-height: `lay_out` bounds for a box whose height is not clamped here.
pub(crate) const UNBOUNDED: (f32, f32) = (0.0, f32::INFINITY);

/// Used box metrics in px. Sides are top, right, bottom, left.
pub(crate) struct Used {
    pub(crate) margin: [f32; 4],
    pub(crate) border: [f32; 4],
    pub(crate) padding: [f32; 4],
    /// Content-box width.
    pub(crate) width: f32,
}

impl<'a> Cx<'a> {
    /// The computed style of an element the box tree was built from.
    pub(crate) fn style(&self, node: NodeId) -> &'a ComputedStyle {
        self.styles[node]
            .as_ref()
            .expect("box tree only refers to styled elements")
    }

    /// The style a box's own margins, borders and padding come from (`None`: anonymous).
    fn box_style(&self, b: &BlockBox) -> Option<&'a ComputedStyle> {
        b.node.map(|n| self.style(n))
    }

    /// Widths and margins, CSS 2.1 §10.3.3 and §10.3.9.
    fn used(&mut self, b: &BlockBox, cb_width: f32) -> Used {
        self.used_with_basis(b, cb_width, Some(cb_width))
    }

    fn used_with_basis(&mut self, b: &BlockBox, cb_width: f32, basis: Option<f32>) -> Used {
        let Some(style) = self.box_style(b) else {
            return Used {
                margin: [0.0; 4],
                border: [0.0; 4],
                padding: [0.0; 4],
                width: cb_width,
            };
        };
        // Atomic inlines with an auto width shrink to fit (CSS 2.1 §10.3.9).
        let atomic = matches!(
            style.display,
            Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable
        );
        let resolve = |l: Length| l.px(basis);
        let shrink =
            atomic && !matches!(style.width, Length::Content(_)) && resolve(style.width).is_none();
        let by_content = [Some(style.width), style.max_width, Some(style.min_width)]
            .iter()
            .any(|l| matches!(l, Some(Length::Content(_))));
        let intrinsic = (by_content || shrink).then(|| self.intrinsic(b));
        let padding = style.padding.map(|p| resolve(p).unwrap_or(0.0));
        let border = style.border_width;
        let edges = border[1] + border[3] + padding[1] + padding[3];
        let content_width = |w: f32| match style.box_sizing {
            BoxSizing::ContentBox => w,
            BoxSizing::BorderBox => (w - edges).max(0.0),
        };
        let (left, right) = (resolve(style.margin[3]), resolve(style.margin[1]));

        let solve = |width: Option<f32>| match width {
            None => {
                let (l, r) = (left.unwrap_or(0.0), right.unwrap_or(0.0));
                let fill = (cb_width - l - r - edges).max(0.0);
                match intrinsic {
                    Some((min, max)) if shrink => (fill.min(max).max(min), l, r),
                    _ => (fill, l, r),
                }
            }
            Some(w) if atomic => (w, left.unwrap_or(0.0), right.unwrap_or(0.0)),
            Some(w) => {
                let rest = cb_width - w - edges;
                match (left, right) {
                    // Too wide: auto margins count as zero, then over-constrained.
                    _ if rest < 0.0 => (w, left.unwrap_or(0.0), rest - left.unwrap_or(0.0)),
                    (None, None) => (w, rest / 2.0, rest / 2.0),
                    (None, Some(r)) => (w, rest - r, r),
                    // Over-constrained: margin-right gives way (left-to-right text).
                    (Some(l), _) => (w, l, rest - l),
                }
            }
        };
        // A content-box width for `l`, `None` for `auto`.
        let size = |l: Length| match (l, intrinsic) {
            (Length::Content(kind), Some((min, max))) => Some(match kind {
                Sizing::MinContent => min,
                Sizing::MaxContent => max,
                Sizing::FitContent => {
                    let margins = left.unwrap_or(0.0) + right.unwrap_or(0.0);
                    (cb_width - margins - edges).min(max).max(min)
                }
            }),
            _ => resolve(l).map(content_width),
        };
        let (mut width, mut ml, mut mr) = solve(size(style.width));
        if let Some(max) = style.max_width.and_then(size)
            && width > max
        {
            (width, ml, mr) = solve(Some(max));
        }
        // §10.4: min-width wins over max-width.
        if let Some(min) = size(style.min_width)
            && width < min
        {
            (width, ml, mr) = solve(Some(min));
        }
        let vertical = |l| resolve(l).unwrap_or(0.0); // auto vertical margins are 0
        Used {
            margin: [vertical(style.margin[0]), mr, vertical(style.margin[2]), ml],
            border,
            padding,
            width,
        }
    }

    /// Specified height of the content box, if definite. `%` needs a definite `cb_height`.
    fn specified_height(&self, b: &BlockBox, used: &Used, cb_height: Option<f32>) -> Option<f32> {
        let style = self.box_style(b)?;
        let height = style.height.px(cb_height)?;
        Some(match style.box_sizing {
            BoxSizing::ContentBox => height,
            BoxSizing::BorderBox => {
                let edges = used.border[0] + used.border[2] + used.padding[0] + used.padding[2];
                (height - edges).max(0.0)
            }
        })
    }

    /// A content height clamped by `min-height` and `max-height` (§10.7; min wins).
    fn clamp_height(&self, b: &BlockBox, used: &Used, h: f32, cb_height: Option<f32>) -> f32 {
        let Some(style) = self.box_style(b) else {
            return h;
        };
        let content = |l: Length| {
            let v = l.px(cb_height)?;
            Some(match style.box_sizing {
                BoxSizing::ContentBox => v,
                BoxSizing::BorderBox => {
                    v - used.border[0] - used.border[2] - used.padding[0] - used.padding[2]
                }
            })
        };
        let h = style
            .max_height
            .and_then(content)
            .map_or(h, |max| h.min(max));
        content(style.min_height).map_or(h, |min| h.max(min))
    }

    /// Min- and max-content widths of `b`'s content box (CSS Sizing §5).
    /// TODO(perf): cache; text is reshaped on every call.
    pub(crate) fn intrinsic(&mut self, b: &BlockBox) -> (f32, f32) {
        match &b.content {
            Content::Inline(items) => (
                inline::widest(self, items, b.style_node, 0.0),
                inline::widest(self, items, b.style_node, 1e7),
            ),
            Content::Blocks(children) => children
                .iter()
                .map(|c| self.outer_intrinsic(c))
                .fold((0.0, 0.0), |(a, b), (c, d)| {
                    (f32::max(a, c), f32::max(b, d))
                }),
            // TODO(spec): approximate for a flex/grid container inside a leaf: a row adds
            // its items up, anything else stacks them.
            Content::Items(children) => {
                let style = self.style(b.style_node);
                let row = matches!(
                    style.display,
                    style::Display::Flex | style::Display::InlineFlex
                ) && matches!(
                    style.flex_direction,
                    style::FlexDirection::Row | style::FlexDirection::RowReverse
                );
                let wraps = style.flex_wrap != style::FlexWrap::Nowrap;
                let gap = match style.column_gap {
                    Length::Px(g) if row => g * children.len().saturating_sub(1) as f32,
                    _ => 0.0,
                };
                let sizes: Vec<_> = children.iter().map(|c| self.outer_intrinsic(c)).collect();
                let max_of = |f: fn(&(f32, f32)) -> f32| sizes.iter().map(f).fold(0.0, f32::max);
                let sum_of = |f: fn(&(f32, f32)) -> f32| sizes.iter().map(f).sum::<f32>();
                match (row, wraps) {
                    (true, false) => (sum_of(|s| s.0) + gap, sum_of(|s| s.1) + gap),
                    (true, true) => (max_of(|s| s.0), sum_of(|s| s.1) + gap),
                    _ => (max_of(|s| s.0), max_of(|s| s.1)),
                }
            }
        }
    }

    /// `b`'s intrinsic widths plus its own fixed margins, borders and padding.
    fn outer_intrinsic(&mut self, b: &BlockBox) -> (f32, f32) {
        let Some(style) = self.box_style(b) else {
            return self.intrinsic(b);
        };
        let fixed = |l: Length| if let Length::Px(v) = l { v } else { 0.0 };
        let edges = fixed(style.padding[1]) + fixed(style.padding[3]);
        let edges = edges + style.border_width[1] + style.border_width[3];
        let (min, max) = match style.width {
            Length::Px(w) if style.box_sizing == BoxSizing::BorderBox => {
                ((w - edges).max(0.0), (w - edges).max(0.0))
            }
            Length::Px(w) => (w, w),
            _ => self.intrinsic(b),
        };
        let edges = edges + fixed(style.margin[1]) + fixed(style.margin[3]);
        (min + edges, max + edges)
    }

    /// The content height of `b` laid out with a content box `width` wide.
    pub(crate) fn content_height(&mut self, b: &BlockBox, width: f32) -> f32 {
        let used = Used {
            margin: [0.0; 4],
            border: [0.0; 4],
            padding: [0.0; 4],
            width,
        };
        self.lay_out(b, &used, 0.0, 0.0, None, UNBOUNDED, true)
            .rect
            .height
    }

    /// Does `b` start a new block formatting context, so no margins collapse through it?
    /// TODO(spec): `display: flow-root`, floats.
    fn establishes_bfc(&self, b: &BlockBox) -> bool {
        self.box_style(b).is_some_and(|s| {
            s.overflow
                .iter()
                .any(|o| !matches!(o, Overflow::Visible | Overflow::Clip))
        })
    }

    /// Does `b`'s bottom margin collapse with its last child's?
    fn collapses_bottom(&self, b: &BlockBox, used: &Used, new_bfc: bool) -> bool {
        !new_bfc
            && matches!(b.content, Content::Blocks(_))
            && used.border[2] == 0.0
            && used.padding[2] == 0.0
            && self.box_style(b).is_none_or(|s| s.height == Length::Auto)
    }

    /// `b`'s top margin after collapsing with its first descendants'.
    fn margin_top(&mut self, b: &BlockBox, cb_width: f32) -> f32 {
        let used = self.used(b, cb_width);
        let own = used.margin[0];
        let bfc = self.establishes_bfc(b);
        match &b.content {
            Content::Blocks(children) if collapses_top(&used, bfc) => children
                .first()
                .map_or(own, |c| collapse(own, self.margin_top(c, used.width))),
            _ => own,
        }
    }

    /// `b`'s bottom margin after collapsing with its last descendants'.
    fn margin_bottom(&mut self, b: &BlockBox, cb_width: f32) -> f32 {
        let used = self.used(b, cb_width);
        let own = used.margin[2];
        let bfc = self.establishes_bfc(b);
        match &b.content {
            Content::Blocks(children) if self.collapses_bottom(b, &used, bfc) => children
                .last()
                .map_or(own, |c| collapse(own, self.margin_bottom(c, used.width))),
            _ => own,
        }
    }

    /// Lay out `b` with its border box top at `y`, in a containing block whose content box
    /// starts at `cb_x` and is `cb_width` wide (and `cb_height` tall, if definite).
    /// `new_bfc`: `b` starts a block formatting context, so no margins collapse through it.
    fn block(
        &mut self,
        b: &BlockBox,
        cb_x: f32,
        cb_width: f32,
        cb_height: Option<f32>,
        y: f32,
        new_bfc: bool,
    ) -> Fragment {
        let used = self.used(b, cb_width);
        let x = cb_x + used.margin[3];
        self.place(b, &used, (x, y), cb_width, cb_height, new_bfc)
    }

    /// Lay out atomic inline `b` on a line `available` px wide, its margin box's top-left at
    /// (0, 0). Returns it and its margin box's size.
    /// TODO(spec): absolutely positioned boxes inside get static positions from (0, 0).
    pub(crate) fn atomic(
        &mut self,
        b: &BlockBox,
        available: f32,
        basis: Option<f32>,
    ) -> (Fragment, (f32, f32)) {
        let used = self.used_with_basis(b, available, basis);
        let origin = (used.margin[3], used.margin[0]);
        let fragment = self.place(b, &used, origin, available, None, true);
        let [top, right, bottom, left] = used.margin;
        let size = (
            left + fragment.rect.width + right,
            top + fragment.rect.height + bottom,
        );
        (fragment, size)
    }

    /// Lay out `b`, sized by `used`, with its border box at `(x, y)`: then its height is
    /// clamped, and its absolutely positioned descendants and relative offset dealt with.
    fn place(
        &mut self,
        b: &BlockBox,
        used: &Used,
        (x, y): (f32, f32),
        cb_width: f32,
        cb_height: Option<f32>,
        new_bfc: bool,
    ) -> Fragment {
        let height = self
            .specified_height(b, used, cb_height)
            .map(|h| self.clamp_height(b, used, h, cb_height));
        let bounds = (
            self.clamp_height(b, used, 0.0, cb_height).max(0.0),
            self.clamp_height(b, used, f32::INFINITY, cb_height),
        );
        let mut fragment = self.lay_out(b, used, x, y, height, bounds, new_bfc);
        if height.is_none() {
            // Auto height: clamping only moves the bottom edge, nothing inside.
            let edges = used.border[0] + used.border[2] + used.padding[0] + used.padding[2];
            let content = fragment.rect.height - edges;
            fragment.rect.height = edges + self.clamp_height(b, used, content, cb_height);
        }
        self.finish(b, &mut fragment, cb_width, cb_height);
        fragment
    }

    /// Lay out `b`'s contents with its border box at (`x`, `y`), sized by `used` and, if
    /// definite, a content `height`. Otherwise `bounds` are its content-box min- and
    /// max-height, which a flex or grid container lays its items out within.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lay_out(
        &mut self,
        b: &BlockBox,
        used: &Used,
        x: f32,
        y: f32,
        height: Option<f32>,
        bounds: (f32, f32),
        new_bfc: bool,
    ) -> Fragment {
        let content_x = x + used.border[3] + used.padding[3];
        let content_y = y + used.border[0] + used.padding[0];
        let new_bfc = new_bfc || self.establishes_bfc(b);
        // Out-of-flow boxes start where the in-flow box they precede does (CSS 2.1 §10.3.7).
        let statics = |cx: &mut Self, index: usize, y: f32| {
            for (_, oof) in b.out_of_flow.iter().filter(|(i, _)| *i == index) {
                cx.statics
                    .insert(oof.node.expect("elements"), (content_x, y));
            }
        };

        let mut children = Vec::new();
        let mut text = None;
        if !matches!(b.content, Content::Blocks(_)) {
            statics(self, 0, content_y);
        }
        let content_height = match &b.content {
            Content::Inline(items) => match inline::layout(self, items, b.style_node, used.width) {
                Some(lines) => {
                    let h = lines
                        .runs
                        .last()
                        .map_or(0.0, |r| r.line_top + r.line_height);
                    for mut atomic in lines.atomics {
                        positioned::translate(&mut atomic, content_x, content_y);
                        children.push(atomic);
                    }
                    text = Some(Arc::new(Paragraph {
                        x: content_x,
                        y: content_y,
                        runs: lines.runs,
                        first_text: lines.first_text,
                        atomic_count: children.len(),
                        boxes: lines.boxes,
                    }));
                    h
                }
                None => 0.0,
            },
            Content::Items(items) => {
                let origin = (content_x, content_y);
                flex::layout(
                    self,
                    b,
                    items,
                    used.width,
                    height,
                    bounds,
                    origin,
                    &mut children,
                )
            }
            Content::Blocks(blocks) => {
                let collapse_top = collapses_top(used, new_bfc);
                let collapse_bottom = self.collapses_bottom(b, used, new_bfc);
                // `cursor` is the last child's bottom border edge; `pending` its bottom margin.
                let (mut cursor, mut pending) = (content_y, 0.0);
                for (i, child) in blocks.iter().enumerate() {
                    statics(self, i, if i == 0 { content_y } else { cursor + pending });
                    // A first child whose margin collapsed into ours sits at our content top.
                    let gap = if i == 0 && collapse_top {
                        0.0
                    } else {
                        collapse(pending, self.margin_top(child, used.width))
                    };
                    let fragment =
                        self.block(child, content_x, used.width, height, cursor + gap, false);
                    // Not the fragment's y: a relative offset doesn't move what follows.
                    cursor += gap + fragment.rect.height;
                    pending = self.margin_bottom(child, used.width);
                    children.push(fragment);
                }
                for i in blocks.len()..=b.out_of_flow.iter().map(|(i, _)| *i).max().unwrap_or(0) {
                    statics(self, i, cursor + pending);
                }
                // TODO(spec): margins collapsing through empty blocks.
                let trailing = if collapse_bottom { 0.0 } else { pending };
                cursor + trailing - content_y
            }
        };

        let height = height.unwrap_or(content_height);
        Fragment {
            node: b.node,
            rect: Rect {
                x,
                y,
                width: used.border[1]
                    + used.padding[1]
                    + used.width
                    + used.padding[3]
                    + used.border[3],
                height: used.border[0]
                    + used.padding[0]
                    + height
                    + used.padding[2]
                    + used.border[2],
            },
            children,
            text,
        }
    }
}

/// Does a box's top margin collapse with its first child's? (CSS 2.1 §8.3.1)
fn collapses_top(used: &Used, new_bfc: bool) -> bool {
    !new_bfc && used.border[0] == 0.0 && used.padding[0] == 0.0
}

/// Two adjoining margins as one: the largest positive plus the most negative.
fn collapse(a: f32, b: f32) -> f32 {
    a.max(b).max(0.0) + a.min(b).min(0.0)
}

/// The fragment tree: boxes with their border boxes, and each line of text.
pub fn dump(doc: &Document, root: &Fragment) -> String {
    let mut out = String::new();
    dump_fragment(doc, root, 0, &mut out);
    out
}

fn dump_fragment(doc: &Document, fragment: &Fragment, depth: usize, out: &mut String) {
    let pad = "  ".repeat(depth);
    let name = fragment
        .node
        .and_then(|n| doc.tag(n))
        .map_or("anonymous".to_string(), |tag| format!("<{tag}>"));
    let r = fragment.rect;
    let _ = writeln!(out, "| {pad}{name} {}", rect(r.x, r.y, r.width, r.height));
    if let Some(p) = &fragment.text {
        for line in &p.runs {
            let run = line.as_layout_run();
            let r = rect(
                p.x + line.left,
                p.y + run.line_top,
                run.line_w,
                run.line_height,
            );
            let _ = writeln!(out, "| {pad}  line {r} {:?}", run.text);
        }
        for (node, r) in &p.boxes {
            let tag = doc.tag(*node).unwrap_or("?");
            let r = rect(p.x + r.x, p.y + r.y, r.width, r.height);
            let _ = writeln!(out, "| {pad}  inline <{tag}> {r}");
        }
    }
    for child in &fragment.children {
        dump_fragment(doc, child, depth + 1, out);
    }
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> String {
    let n = |v: f32| (v * 100.0).round() / 100.0;
    format!("{},{} {}x{}", n(x), n(y), n(width), n(height))
}

#[cfg(test)]
mod tests {
    fn page(html: &str) -> (dom::Document, super::Fragment) {
        let doc = dom::parse(html);
        let sheets = style::author_sheets(&doc, |_| None);
        let styles = style::compute(&doc, &sheets, &style::Device::default());
        let ahem = include_bytes!("../../../tests/fonts/Ahem.ttf").to_vec();
        let mut fonts = super::fonts_from_data(vec![ahem]);
        let root = super::layout(&doc, &styles, &mut fonts, (800.0, 600.0)).unwrap();
        (doc, root)
    }

    #[test]
    fn auto_height_containers_fill_their_min_height() {
        let (doc, root) = page(
            "<style>body { margin: 0 } * { box-sizing: border-box }
             #g { display: grid; grid-template-columns: 1fr 1fr; align-items: center;
                  min-height: 400px; padding: 100px 0 }
             #f { display: flex; flex-direction: column; min-height: 300px; max-height: 50px }
             #a { height: 100px } #b { height: 50px } #grow { flex-grow: 1 }</style>\
             <div id=g><div id=a></div><div id=b></div></div>\
             <div id=f><div id=grow></div></div>",
        );
        let dump = super::dump(&doc, &root);
        // The 200px row stretches to the content box and centres both items in it.
        assert!(dump.contains("<div> 0,0 800x400"), "{dump}");
        assert!(dump.contains("<div> 0,150 400x100"), "{dump}");
        assert!(dump.contains("<div> 400,175 400x50"), "{dump}");
        // Min wins over max; the item grows into it.
        assert!(dump.contains("<div> 0,400 800x300"), "{dump}");
        assert!(
            dump.contains("<div> 0,400 800x300\n|       <div> 0,400 800x300"),
            "{dump}"
        );
    }

    #[test]
    fn restyle_and_layout_follow_dom_mutations() {
        let (mut doc, root) = page(
            "<style>body { font: 20px Ahem } p { color: red }</style>\
             <body id=body><div id=old><span id=old-child>old content</span></div>",
        );
        assert!(super::dump(&doc, &root).contains("old content"));
        let body = doc.get_element_by_id("body").unwrap();
        let old = doc.get_element_by_id("old").unwrap();
        let old_child = doc.get_element_by_id("old-child").unwrap();
        let paragraph = doc.create_element("p").unwrap();
        let text = doc.create_text("new paragraph");
        doc.append_child(paragraph, text).unwrap();
        doc.append_child(body, paragraph).unwrap();
        doc.remove_child(body, old).unwrap();

        let sheets = style::author_sheets(&doc, |_| None);
        let styles = style::compute(&doc, &sheets, &style::Device::default());
        assert!(styles[paragraph].is_some());
        assert!(styles[old].is_none());
        assert!(styles[old_child].is_none());
        let ahem = include_bytes!("../../../tests/fonts/Ahem.ttf").to_vec();
        let mut fonts = super::fonts_from_data(vec![ahem]);
        let root = super::layout(&doc, &styles, &mut fonts, (800.0, 600.0)).unwrap();
        let dump = super::dump(&doc, &root);
        assert!(dump.contains("<p>"), "{dump}");
        assert!(dump.contains("new paragraph"), "{dump}");
        assert!(!dump.contains("<div>"), "{dump}");
        assert!(!dump.contains("old content"), "{dump}");
    }

    fn paragraphs<'a>(
        doc: &dom::Document,
        fragment: &'a super::Fragment,
        out: &mut Vec<&'a super::Fragment>,
    ) {
        if fragment.node.and_then(|node| doc.tag(node)) == Some("p") {
            out.push(fragment);
        }
        for child in &fragment.children {
            paragraphs(doc, child, out);
        }
    }

    #[test]
    fn inline_fixture_geometry() {
        let (doc, root) = page(include_str!("../../../tests/pages/inline.html"));
        let mut ps = Vec::new();
        paragraphs(&doc, &root, &mut ps);

        let first = ps[0].text.as_ref().unwrap();
        assert_eq!(first.runs.len(), 1);
        assert_eq!(first.runs[0].line_height, 20.0);
        assert_eq!(ps[0].children[0].rect.x, 30.0);
        assert_eq!(ps[0].children[0].rect.y, ps[0].rect.y);
        assert_eq!(ps[1].children[0].rect.width, 54.0);

        let decorated = ps[2].text.as_ref().unwrap();
        let border = decorated.boxes[0].1;
        assert_eq!((border.x, border.width), (13.0, 64.0));
        let glyphs = decorated.runs[0].as_layout_run();
        assert_eq!(glyphs.glyphs.last().unwrap().x, 80.0);
        assert_eq!(
            ps[3].text.as_ref().unwrap().runs[0].as_layout_run().line_w,
            36.0
        );

        let wrapped = ps[7].text.as_ref().unwrap();
        assert_eq!(wrapped.runs.len(), 2);
        let positions: Vec<_> = ps[7]
            .children
            .iter()
            .map(|f| (f.rect.x, f.rect.y - ps[7].rect.y))
            .collect();
        assert_eq!(positions, [(0.0, 0.0), (130.0, 0.0), (0.0, 10.0)]);
    }

    #[test]
    fn atomic_breaks_and_overflow() {
        let (doc, root) = page(
            "<body style='margin:0;width:40px;font-size:10px;line-height:10px'>\
             <p>x<span style='display:inline-block;width:60px;height:10px'></span>y</p>\
             <p style='white-space:nowrap'>x<span style='display:inline-block;width:60px;height:10px'></span>y</p>\
             <p>x <span style='border:2px solid;padding:0 3px'>abc</span></p>\
             <p>&#xfffc;<span style='display:inline-block;width:10px;height:10px'></span>y</p>\
             <p><span style='display:inline-block;width:60px;min-width:30px;max-width:20px;\
             height:30px;margin:0 auto'></span><br><br>z</p>",
        );
        let mut ps = Vec::new();
        paragraphs(&doc, &root, &mut ps);

        let runs = &ps[0].text.as_ref().unwrap().runs;
        let widths: Vec<_> = runs.iter().map(|r| r.as_layout_run().line_w).collect();
        assert_eq!(widths, [10.0, 60.0, 10.0], "{}", super::dump(&doc, &root));
        let child = ps[0].children[0].rect;
        assert_eq!(
            (child.x, child.y - ps[0].rect.y, child.width),
            (0.0, 10.0, 60.0)
        );

        let runs = &ps[1].text.as_ref().unwrap().runs;
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].as_layout_run().line_w, 80.0);
        assert_eq!(runs[0].text, "xy");
        assert_eq!(runs[0].as_layout_run().glyphs[1].x, 70.0);
        assert_eq!(ps[1].children[0].rect.x, 10.0);

        let decorated = ps[2].text.as_ref().unwrap();
        assert_eq!(decorated.runs.len(), 2);
        assert_eq!(decorated.runs[0].text, "x");
        assert_eq!(
            (decorated.boxes[0].1.x, decorated.boxes[0].1.width),
            (0.0, 40.0)
        );

        let real_marker = ps[3].text.as_ref().unwrap();
        assert_eq!(real_marker.first_text, "\u{fffc}y");
        assert_eq!(real_marker.runs[0].as_layout_run().glyphs.len(), 2);

        let clamped = ps[4].children[0].rect;
        assert_eq!((clamped.x, clamped.width), (0.0, 30.0));
        let runs = &ps[4].text.as_ref().unwrap().runs;
        let heights: Vec<_> = runs.iter().map(|r| r.line_height).collect();
        assert_eq!(heights, [30.0, 10.0, 10.0], "{}", super::dump(&doc, &root));
    }

    #[test]
    fn atomic_percentages_use_the_final_width_after_shrink_to_fit() {
        for (available, expected) in [(800, 50.0), (10, 20.0)] {
            let (doc, root) = page(&format!(
                "<p style='width:{available}px;font-size:10px;line-height:10px'>\
                 <span style='display:inline-block'><span style='display:inline-block;\
                 width:50%;padding:0 10%;margin:0 10%'>ab cd</span></span></p>"
            ));
            let mut ps = Vec::new();
            paragraphs(&doc, &root, &mut ps);
            let outer = &ps[0].children[0];
            let inner = &outer.children[0];
            assert_eq!(outer.rect.width, expected);
            assert_eq!(inner.rect.width, expected * 0.7);
            assert_eq!(inner.rect.x - outer.rect.x, expected * 0.1);
        }
    }

    #[test]
    fn bidi_and_margins_keep_atomic_and_edge_positions() {
        let (doc, root) = page(
            "<body style='margin:0;width:40px;font-size:10px;line-height:10px'>\
             <p dir=rtl>א<span style='display:inline-block;width:10px;height:10px;margin:0 2px 0 3px'></span>ב</p>\
             <p>x <span style='border:2px solid;padding:0 3px'>אבג</span></p>\
             <p dir=rtl>א<span style='padding:0 2px 0 5px;margin:0 3px 0 4px;background:black'>ב</span></p>",
        );
        let mut ps = Vec::new();
        paragraphs(&doc, &root, &mut ps);

        let rtl = ps[0].text.as_ref().unwrap();
        assert_eq!(rtl.runs.len(), 1);
        assert_eq!(rtl.runs[0].as_layout_run().line_w, 35.0);
        assert_eq!(ps[0].children[0].rect.x, 18.0);

        let mixed = ps[1].text.as_ref().unwrap();
        assert_eq!(mixed.runs.len(), 2);
        assert_eq!(mixed.runs[0].text.trim_end(), "\u{200e}x");
        assert_eq!(mixed.boxes.len(), 1);
        assert_eq!(mixed.boxes[0].1.width, 40.0);

        let edge = ps[2].text.as_ref().unwrap().boxes[0].1;
        assert_eq!(
            (edge.x, edge.width),
            (10.0, 17.0),
            "{}",
            super::dump(&doc, &root)
        );
    }

    /// The x of each glyph of the first paragraph in `body`, keyed by its character.
    fn glyph_xs(body: &str) -> Vec<(char, f32)> {
        let html = format!("<body style='margin:0; width:200px; font-size:10px'>{body}");
        let (_, root) = page(&html);
        let mut stack = vec![&root];
        while let Some(f) = stack.pop() {
            if let Some(p) = &f.text {
                let run = p.runs[0].as_layout_run();
                return run
                    .glyphs
                    .iter()
                    .filter_map(|g| Some((run.text[g.start..].chars().next()?, p.x + g.x)))
                    .filter(|(c, _)| !matches!(c, '\u{200E}' | '\u{200F}'))
                    .collect();
            }
            stack.extend(f.children.iter().rev());
        }
        panic!("no text in {body}");
    }

    fn x(glyphs: &[(char, f32)], ch: char) -> f32 {
        glyphs.iter().find(|(c, _)| *c == ch).unwrap().1
    }

    #[test]
    fn calc_widths_resolve_against_the_containing_block() {
        // body is 200px wide (see glyph_xs): 100% - 50px = 150px, pushed right by margin-left: auto.
        let glyphs =
            glyph_xs("<div style='width: calc(100% - 50px); margin-left: auto'><p>a</p></div>");
        assert_eq!(x(&glyphs, 'a'), 50.0);
    }

    #[test]
    fn dir_sets_the_base_direction_and_start_alignment() {
        // Left to right: "ab!" in order, from the left edge.
        let ltr = glyph_xs("<p>ab!</p>");
        assert_eq!((x(&ltr, 'a'), x(&ltr, '!')), (0.0, 20.0));
        // dir=rtl: aligned right (start), and the trailing "!" takes the base direction,
        // so it sits left of "ab", as in Chrome: "!ab" ending at x=200.
        let rtl = glyph_xs("<p dir=rtl>ab!</p>");
        assert_eq!(
            (x(&rtl, '!'), x(&rtl, 'a'), x(&rtl, 'b')),
            (170.0, 180.0, 190.0)
        );
        // `direction` is inherited, and text-align: end in RTL means left.
        let end = glyph_xs("<div dir=rtl><p style='text-align: end'>ab!</p></div>");
        assert_eq!(x(&end, '!'), 0.0);
    }

    #[test]
    fn ltr_paragraphs_stay_ltr_even_when_they_start_right_to_left() {
        // Without a forced base direction, the first letter (Hebrew) would make the whole
        // line RTL and put "ab" on the left. CSS says ltr: Hebrew first, then "ab".
        let mixed = glyph_xs("<p>\u{5E9}\u{5DC} ab</p>");
        assert!(x(&mixed, '\u{5E9}') < x(&mixed, 'a'), "{mixed:?}");
        // Hebrew itself still runs right to left: shin (first) right of lamed.
        assert!(x(&mixed, '\u{5E9}') > x(&mixed, '\u{5DC}'), "{mixed:?}");
        // With dir=auto-like content in an RTL block, Latin runs keep their own order.
        let rtl = glyph_xs("<p dir=rtl>ab \u{5E9}\u{5DC}</p>");
        assert!(x(&rtl, 'a') > x(&rtl, '\u{5E9}'), "{rtl:?}");
        assert!(x(&rtl, 'a') < x(&rtl, 'b'), "{rtl:?}");
    }
}
