//! blink/core/layout: box tree, block layout (CSS 2.1 §10) and inline layout, producing a
//! fragment tree (LayoutNG's physical fragments) in page coordinates.

mod box_tree;
mod inline;

use std::fmt::Write as _;

pub use cosmic_text::{Buffer, FontSystem};
use dom::{Document, NodeId};
use style::{BoxSizing, ComputedStyle, Length};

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
    pub text: Option<Paragraph>,
}

/// Shaped, line-broken text. Each glyph's `metadata` is the `NodeId` it takes style from.
pub struct Paragraph {
    /// Top-left of the content box the lines sit in.
    pub x: f32,
    pub y: f32,
    pub buffer: Buffer,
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
        viewport: (width, height),
    };
    // The root's margins never collapse; the viewport is its containing block.
    let top = cx.used(&root, width).margin[0];
    Some(cx.block(&root, 0.0, width, Some(height), top, true))
}

/// A font system holding only `fonts`, with every generic family mapped to the first.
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
    FontSystem::new_with_locale_and_db("en-US".into(), db)
}

pub(crate) struct Cx<'a> {
    styles: &'a [Option<ComputedStyle>],
    pub(crate) fonts: &'a mut FontSystem,
    viewport: (f32, f32),
}

/// Used box metrics in px. Sides are top, right, bottom, left.
struct Used {
    margin: [f32; 4],
    border: [f32; 4],
    padding: [f32; 4],
    /// Content-box width.
    width: f32,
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

    /// A length in px, or `None` for `auto`. Percentages are of `basis`.
    fn resolve(&self, length: Length, basis: f32) -> Option<f32> {
        match length {
            Length::Px(v) => Some(v),
            Length::Percent(p) => Some(basis * p / 100.0),
            Length::Vw(v) => Some(self.viewport.0 * v / 100.0),
            Length::Vh(v) => Some(self.viewport.1 * v / 100.0),
            Length::Auto => None,
        }
    }

    /// Widths and margins, CSS 2.1 §10.3.3, in a containing block `cb_width` px wide.
    fn used(&self, b: &BlockBox, cb_width: f32) -> Used {
        let Some(style) = self.box_style(b) else {
            return Used {
                margin: [0.0; 4],
                border: [0.0; 4],
                padding: [0.0; 4],
                width: cb_width,
            };
        };
        let resolve = |l| self.resolve(l, cb_width); // margins and padding: % of the width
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
                ((cb_width - l - r - edges).max(0.0), l, r)
            }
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
        let (mut width, mut ml, mut mr) = solve(resolve(style.width).map(content_width));
        if let Some(max) = style.max_width.and_then(resolve).map(content_width)
            && width > max
        {
            (width, ml, mr) = solve(Some(max));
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
        let height = match style.height {
            Length::Percent(p) => cb_height? * p / 100.0,
            other => self.resolve(other, 0.0)?,
        };
        Some(match style.box_sizing {
            BoxSizing::ContentBox => height,
            BoxSizing::BorderBox => {
                let edges = used.border[0] + used.border[2] + used.padding[0] + used.padding[2];
                (height - edges).max(0.0)
            }
        })
    }

    /// Does `b`'s bottom margin collapse with its last child's?
    fn collapses_bottom(&self, b: &BlockBox, used: &Used, is_root: bool) -> bool {
        !is_root
            && used.border[2] == 0.0
            && used.padding[2] == 0.0
            && self.box_style(b).is_none_or(|s| s.height == Length::Auto)
    }

    /// `b`'s top margin after collapsing with its first descendants'.
    fn margin_top(&self, b: &BlockBox, cb_width: f32) -> f32 {
        let used = self.used(b, cb_width);
        let own = used.margin[0];
        match &b.content {
            Content::Blocks(children) if collapses_top(&used, false) => children
                .first()
                .map_or(own, |c| collapse(own, self.margin_top(c, used.width))),
            _ => own,
        }
    }

    /// `b`'s bottom margin after collapsing with its last descendants'.
    fn margin_bottom(&self, b: &BlockBox, cb_width: f32) -> f32 {
        let used = self.used(b, cb_width);
        let own = used.margin[2];
        match &b.content {
            Content::Blocks(children) if self.collapses_bottom(b, &used, false) => children
                .last()
                .map_or(own, |c| collapse(own, self.margin_bottom(c, used.width))),
            _ => own,
        }
    }

    /// Lay out `b` with its border box top at `y`, in a containing block whose content box
    /// starts at `cb_x` and is `cb_width` wide (and `cb_height` tall, if definite).
    fn block(
        &mut self,
        b: &BlockBox,
        cb_x: f32,
        cb_width: f32,
        cb_height: Option<f32>,
        y: f32,
        is_root: bool,
    ) -> Fragment {
        let used = self.used(b, cb_width);
        let x = cb_x + used.margin[3];
        let content_x = x + used.border[3] + used.padding[3];
        let content_y = y + used.border[0] + used.padding[0];
        let height = self.specified_height(b, &used, cb_height);

        let mut children = Vec::new();
        let mut text = None;
        let content_height = match &b.content {
            Content::Inline(items) => match inline::layout(self, items, b.style_node, used.width) {
                Some(buffer) => {
                    let h = inline::height(&buffer);
                    text = Some(Paragraph {
                        x: content_x,
                        y: content_y,
                        buffer,
                    });
                    h
                }
                None => 0.0,
            },
            Content::Blocks(blocks) => {
                let collapse_top = collapses_top(&used, is_root);
                let collapse_bottom = self.collapses_bottom(b, &used, is_root);
                // `cursor` is the last child's bottom border edge; `pending` its bottom margin.
                let (mut cursor, mut pending) = (content_y, 0.0);
                for (i, child) in blocks.iter().enumerate() {
                    // A first child whose margin collapsed into ours sits at our content top.
                    let gap = if i == 0 && collapse_top {
                        0.0
                    } else {
                        collapse(pending, self.margin_top(child, used.width))
                    };
                    let fragment =
                        self.block(child, content_x, used.width, height, cursor + gap, false);
                    cursor = fragment.rect.y + fragment.rect.height;
                    pending = self.margin_bottom(child, used.width);
                    children.push(fragment);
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
fn collapses_top(used: &Used, is_root: bool) -> bool {
    !is_root && used.border[0] == 0.0 && used.padding[0] == 0.0
}

/// Two adjoining margins as one: the largest positive plus the most negative.
fn collapse(a: f32, b: f32) -> f32 {
    a.max(b).max(0.0) + a.min(b).min(0.0)
}

/// The element whose text is at page point (`x`, `y`): for clicking links.
pub fn hit_test(fragment: &Fragment, x: f32, y: f32) -> Option<NodeId> {
    // Later boxes paint over earlier ones, so they are hit first.
    if let Some(node) = fragment
        .children
        .iter()
        .rev()
        .find_map(|c| hit_test(c, x, y))
    {
        return Some(node);
    }
    let p = fragment.text.as_ref()?;
    let (x, y) = (x - p.x, y - p.y);
    p.buffer
        .layout_runs()
        .filter(|run| y >= run.line_top && y < run.line_top + run.line_height)
        .flat_map(|run| run.glyphs.iter())
        .find(|g| x >= g.x && x < g.x + g.w)
        .map(|g| g.metadata)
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
        for run in p.buffer.layout_runs() {
            // Glyphs are in visual order, so right-to-left runs go backwards through the text.
            let left = run.glyphs.iter().map(|g| g.x).fold(f32::INFINITY, f32::min);
            let start = run.glyphs.iter().map(|g| g.start).min().unwrap_or(0);
            let end = run.glyphs.iter().map(|g| g.end).max().unwrap_or(0);
            let (left, line) = (
                if left.is_finite() { left } else { 0.0 },
                &run.text[start..end],
            );
            let r = rect(p.x + left, p.y + run.line_top, run.line_w, run.line_height);
            let _ = writeln!(out, "| {pad}  line {r} {line:?}");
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
    #[test]
    fn hit_test_finds_the_element_under_a_point() {
        let html =
            "<body style='margin:0; font-size:10px'><p style='margin:0'>aa <a href=x>bb</a></p>";
        let doc = dom::parse(html);
        let styles = style::compute(&doc, &[]);
        let ahem = include_bytes!("../../../tests/fonts/Ahem.ttf").to_vec();
        let mut fonts = super::fonts_from_data(vec![ahem]);
        let root = super::layout(&doc, &styles, &mut fonts, (800.0, 600.0)).unwrap();
        let find = |tag| {
            doc.descendants(dom::DOCUMENT)
                .find(|&n| doc.tag(n) == Some(tag))
        };
        // Ahem glyphs are 10px squares: "aa " covers x 0..30, "bb" 30..50.
        assert_eq!(super::hit_test(&root, 35.0, 5.0), find("a"));
        assert_eq!(super::hit_test(&root, 5.0, 5.0), find("p"));
        assert_eq!(super::hit_test(&root, 55.0, 5.0), None);
        assert_eq!(super::hit_test(&root, 5.0, 15.0), None);
    }

    /// The x of each glyph of the first paragraph in `body`, keyed by its character.
    fn glyph_xs(body: &str) -> Vec<(char, f32)> {
        let html = format!("<body style='margin:0; width:200px; font-size:10px'>{body}");
        let doc = dom::parse(&html);
        let styles = style::compute(&doc, &[]);
        let ahem = include_bytes!("../../../tests/fonts/Ahem.ttf").to_vec();
        let mut fonts = super::fonts_from_data(vec![ahem]);
        let root = super::layout(&doc, &styles, &mut fonts, (800.0, 600.0)).unwrap();
        let mut stack = vec![&root];
        while let Some(f) = stack.pop() {
            if let Some(p) = &f.text {
                let run = p.buffer.layout_runs().next().unwrap();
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
