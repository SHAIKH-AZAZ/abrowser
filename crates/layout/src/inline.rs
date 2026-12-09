//! Inline layout: white-space processing, then shaping and line breaking with cosmic-text.
//! Blink's `core/layout/inline/` does this itself with HarfBuzz; we delegate to cosmic-text.
//!
//! The placeholder font gives U+FFFC (atomic inlines) and U+2063 (inline box edges)
//! empty glyphs. Letter spacing reserves their width and per-span metrics set line height.

use std::{cmp::Reverse, collections::HashMap};

use cosmic_text::{
    Align, Attrs, AttrsList, BidiParagraphs, Color, Family, Hinting, LayoutLine, LayoutRun,
    Metrics, ShapeLine, Shaping, Style, UnderlineStyle, Weight, Wrap,
};
use dom::NodeId;
use style::{
    BorderStyle, ComputedStyle, Direction, FontStyle, LineHeight, TextAlign, TextTransform,
    WhiteSpace,
};

use crate::box_tree::{InlineItem, collapses_spaces, is_space};
use crate::positioned::translate;
use crate::{Cx, Fragment, Rect};

pub(crate) const PLACEHOLDER_FAMILY: &str = "BrowserPlaceholder";
const OBJECT: char = '\u{FFFC}';
const EDGE: char = '\u{2063}';
const LRM: char = '\u{200E}';
const RLM: char = '\u{200F}';

/// Whether this character can stand for an atomic inline or an inline box edge.
pub fn is_placeholder(c: char) -> bool {
    matches!(c, OBJECT | EDGE)
}

/// A laid-out paragraph.
pub struct Lines {
    pub runs: Vec<TextRun>,
    pub first_text: String,
    /// Atomic inlines, placed relative to the paragraph's top-left.
    pub atomics: Vec<Fragment>,
    /// Inline boxes with a background or border: the border box of each on each line it is
    /// on, relative to the paragraph's top-left.
    pub boxes: Vec<(NodeId, Rect)>,
}

/// One positioned visual line. Synthetic glyphs are removed after placing inline boxes.
#[derive(Clone)]
pub struct TextRun {
    layout: LayoutLine,
    pub text: String,
    pub left: f32,
    pub line_top: f32,
    pub line_y: f32,
    pub line_height: f32,
    line_i: usize,
    rtl: bool,
}

impl TextRun {
    pub fn as_layout_run(&self) -> LayoutRun<'_> {
        LayoutRun {
            line_i: self.line_i,
            text: &self.text,
            rtl: self.rtl,
            glyphs: &self.layout.glyphs,
            decorations: &self.layout.decorations,
            line_y: self.line_y,
            line_top: self.line_top,
            line_height: self.line_height,
            line_w: self.layout.w,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Edge {
        width: f32,
        element: NodeId,
        opening: bool,
    },
    Atomic {
        width: f32,
        height: f32,
    },
}

struct Span {
    text: String,
    /// The element whose style it takes: for a placeholder, whose box it is part of.
    node: NodeId,
    kind: Kind,
}

/// Lay out a paragraph `width` px wide. `None` if it has no content at all.
pub fn layout(cx: &mut Cx, items: &[InlineItem], container: NodeId, width: f32) -> Option<Lines> {
    layout_with_basis(cx, items, container, width, Some(width))
}

fn layout_with_basis(
    cx: &mut Cx,
    items: &[InlineItem],
    container: NodeId,
    width: f32,
    basis: Option<f32>,
) -> Option<Lines> {
    // Atomic inlines first: their placeholders take their size.
    let mut atomics = Vec::new();
    for item in items {
        if let InlineItem::Atomic(b) = item {
            let node = b.node.expect("atomic inlines are elements");
            let (fragment, size) = cx.atomic(b, width, basis);
            atomics.push((node, fragment, size));
        }
    }
    let sizes: HashMap<NodeId, (f32, f32)> = atomics.iter().map(|(n, _, s)| (*n, *s)).collect();
    let mut open_order = HashMap::new();
    let (mut spans, chains) =
        collapse_white_space(cx, items, container, basis, &sizes, &mut open_order);
    // A paragraph with a forced break (`<p><br></p>`) still has one, empty, line.
    let has_break = items
        .iter()
        .any(|i| matches!(i, InlineItem::LineBreak { .. }));
    if spans.iter().all(|s| s.text.is_empty()) && !has_break {
        return None;
    }

    let container_style = cx.style(container);
    set_base_direction(&mut spans, container, container_style.direction);
    let strut = line_height(cx, container_style);
    let wrap = match container_style.white_space {
        WhiteSpace::Nowrap | WhiteSpace::Pre => Wrap::None,
        // `overflow-wrap: normal`: a word too long for the line overflows, unbroken.
        _ => Wrap::Word,
    };
    let align = text_align(container_style);

    let container_family = font_family(cx, container_style);
    let default = text_attrs(container_style, &container_family, container, strut);
    // Text attrs borrow the resolved family name.
    let families: Vec<String> = spans
        .iter()
        .map(|span| match span.kind {
            Kind::Text => font_family(cx, cx.style(span.node)),
            _ => String::new(),
        })
        .collect();
    let attrs: Vec<Attrs> = spans
        .iter()
        .zip(&families)
        .map(|(span, family)| {
            let (width, height) = match span.kind {
                Kind::Text => {
                    let style = cx.style(span.node);
                    let height = line_height(cx, style).max(strut);
                    return text_attrs(style, family, span.node, height);
                }
                Kind::Edge { width, element, .. } => (width, line_height(cx, cx.style(element))),
                Kind::Atomic { width, height } => (width, height),
            };
            Attrs::new()
                .family(Family::Name(PLACEHOLDER_FAMILY))
                .weight(Weight::NORMAL)
                .style(Style::Normal)
                .metrics(Metrics::new(1.0, height.max(strut)))
                .letter_spacing(width)
                .color(Color::rgba(0, 0, 0, 0))
                .metadata(span.node)
        })
        .collect();

    let mut text = String::new();
    let mut ranges = Vec::with_capacity(spans.len());
    for span in &spans {
        let start = text.len();
        text.push_str(&span.text);
        ranges.push(start..text.len());
    }
    let mut runs = Vec::new();
    let mut boxes = Vec::new();
    let mut first_text = String::new();
    let mut line_top = 0.0;
    let mut positions = HashMap::new();
    for (line_i, line) in BidiParagraphs::new(&text).enumerate() {
        // BidiParagraphs yields slices of the source with paragraph separators removed.
        let start = line.as_ptr() as usize - text.as_ptr() as usize;
        let end = start + line.len();
        let mut line_attrs = AttrsList::new(&default);
        let mut placeholders = Vec::new();
        let first = ranges.partition_point(|r| r.end <= start);
        for i in first..ranges.len() {
            let range = &ranges[i];
            if range.start >= end {
                break;
            }
            let local = range.start.max(start) - start..range.end.min(end) - start;
            line_attrs.add_span(local.clone(), &attrs[i]);
            if spans[i].kind != Kind::Text {
                for (offset, ch) in line[local.clone()].char_indices() {
                    let start = local.start + offset;
                    debug_assert!(
                        ch.len_utf8() == OBJECT.len_utf8(),
                        "plain_offset assumes all synthetic characters are three bytes"
                    );
                    let range = start..start + ch.len_utf8();
                    if !is_placeholder(ch) {
                        let mark = attrs[i].clone().letter_spacing(0.0).metadata(container);
                        line_attrs.add_span(range.clone(), &mark);
                    }
                    placeholders.push((range, ch == OBJECT));
                }
            }
        }
        let placeholder = |byte| {
            placeholders
                .get(placeholders.partition_point(|(range, _)| range.end <= byte))
                .filter(|(range, _)| range.contains(&byte))
        };
        let mut shape = ShapeLine::new(cx.fonts, line, &line_attrs, Shaping::Advanced, 8);
        // cosmic-text appends font runs in source order even inside an RTL word.
        // Restore cluster order where the edge font splits the word into runs.
        if !placeholders.is_empty() {
            for span in shape.spans.iter_mut().filter(|span| span.level.is_rtl()) {
                for word in &mut span.words {
                    if word.glyphs.iter().any(|g| {
                        placeholder(g.start).is_some() && line[g.start..].starts_with(EDGE)
                    }) {
                        if shape.rtl {
                            word.glyphs.sort_by_key(|g| g.start);
                        } else {
                            word.glyphs.sort_by_key(|g| Reverse(g.start));
                        }
                    }
                }
            }
        }
        let plain_offset = |byte| {
            byte - placeholders.partition_point(|(range, _)| range.end <= byte) * OBJECT.len_utf8()
        };
        let plain: String = line
            .char_indices()
            .filter(|&(byte, _)| placeholder(byte).is_none())
            .map(|(_, ch)| ch)
            .collect();
        for mut layout in shape.layout(
            container_style.font_size,
            Some(width),
            wrap,
            Some(align),
            None,
            Hinting::Disabled,
        ) {
            let line_height = layout.line_height_opt.unwrap_or(strut);
            let line_y = line_top
                + (line_height - layout.max_ascent - layout.max_descent) / 2.0
                + layout.max_ascent;

            for glyph in &layout.glyphs {
                if placeholder(glyph.start).is_some_and(|&(_, atomic)| atomic) {
                    positions.insert(glyph.metadata, (glyph.x, line_top, line_height));
                }
            }
            boxes.extend(inline_boxes(cx, &layout.glyphs, line_y, &chains, basis));

            let left = layout
                .glyphs
                .iter()
                .map(|g| g.x)
                .reduce(f32::min)
                .unwrap_or(0.0);
            let start = plain_offset(layout.glyphs.iter().map(|g| g.start).min().unwrap_or(0));
            let end = plain_offset(layout.glyphs.iter().map(|g| g.end).max().unwrap_or(0));
            let mut removed = Vec::new();
            let mut index = 0;
            layout.glyphs.retain_mut(|glyph| {
                let synthetic = placeholder(glyph.start).is_some();
                if synthetic {
                    removed.push(index);
                } else {
                    glyph.start = plain_offset(glyph.start) - start;
                    glyph.end = plain_offset(glyph.end) - start;
                }
                index += 1;
                !synthetic
            });
            for span in &mut layout.decorations {
                let map = |i| i - removed.partition_point(|&removed| removed < i);
                span.glyph_range = map(span.glyph_range.start)..map(span.glyph_range.end);
            }
            runs.push(TextRun {
                layout,
                text: plain[start..end].into(),
                left,
                line_top,
                line_y,
                line_height,
                line_i,
                rtl: shape.rtl,
            });
            line_top += line_height;
        }
        if line_i == 0 {
            first_text = plain;
        }
    }

    boxes.sort_by_key(|&(node, _)| open_order[&node]);

    // TODO(spec): vertical-align; center the atomic margin box for now.
    let atomics = atomics
        .into_iter()
        .map(|(node, mut fragment, (_, height))| {
            if let Some(&(x, top, line_height)) = positions.get(&node) {
                translate(&mut fragment, x, top + (line_height - height) / 2.0);
            }
            fragment
        })
        .collect();
    Some(Lines {
        runs,
        first_text,
        atomics,
        boxes,
    })
}

fn text_align(style: &ComputedStyle) -> Align {
    let rtl = style.direction == Direction::Rtl;
    match style.text_align {
        TextAlign::Left => Align::Left,
        TextAlign::Right => Align::Right,
        TextAlign::Start | TextAlign::End if rtl == (style.text_align == TextAlign::Start) => {
            Align::Right
        }
        TextAlign::Start | TextAlign::End => Align::Left,
        TextAlign::Center => Align::Center,
        TextAlign::Justify => Align::Justified,
    }
}

fn text_attrs<'a>(style: &ComputedStyle, family: &'a str, node: NodeId, height: f32) -> Attrs<'a> {
    let c = style.color;
    let lines = style.text_decoration;
    let spacing = if style.font_size > 0.0 {
        style.letter_spacing / style.font_size
    } else {
        0.0
    };
    let attrs = Attrs::new()
        .family(Family::Name(family))
        .weight(Weight(style.font_weight))
        .style(match style.font_style {
            FontStyle::Normal => Style::Normal,
            FontStyle::Italic => Style::Italic,
            FontStyle::Oblique => Style::Oblique,
        })
        .metadata(node)
        .metrics(Metrics::new(style.font_size, height))
        .letter_spacing(spacing)
        .color(Color::rgba(c.r, c.g, c.b, c.a));
    // TODO(spec): decoration colour is the decorating box's colour, not the text's.
    let attrs = if lines.underline {
        attrs.underline(UnderlineStyle::Single)
    } else {
        attrs
    };
    let attrs = if lines.overline {
        attrs.overline()
    } else {
        attrs
    };
    if lines.line_through {
        attrs.strikethrough()
    } else {
        attrs
    }
}

/// Does `style`'s box paint anything of its own?
fn decorated(style: &ComputedStyle) -> bool {
    style.background_color.a > 0
        || (0..4).any(|side| {
            style.border_width[side] > 0.0
                && !matches!(
                    style.border_style[side],
                    BorderStyle::None | BorderStyle::Hidden
                )
        })
}

/// The border box, on each line, of each inline box that paints something: the glyphs in it
/// (and its edge placeholders), from its font's ascent to descent plus its vertical border
/// and padding (CSS 2.1 §10.6.1).
/// TODO(spec): every line's piece gets all four borders (`box-decoration-break: clone`).
fn inline_boxes(
    cx: &mut Cx,
    glyphs: &[cosmic_text::LayoutGlyph],
    line_y: f32,
    chains: &HashMap<NodeId, Vec<NodeId>>,
    basis: Option<f32>,
) -> Vec<(NodeId, Rect)> {
    let mut bounds: HashMap<NodeId, (f32, f32)> = HashMap::new();
    for g in glyphs {
        for &node in chains.get(&g.metadata).into_iter().flatten() {
            let left = g.x.min(g.x + g.w);
            let right = g.x.max(g.x + g.w);
            let b = bounds.entry(node).or_insert((left, right));
            *b = (b.0.min(left), b.1.max(right));
        }
    }
    bounds
        .into_iter()
        .filter_map(|(node, (left, right))| {
            let style = cx.style(node);
            if !decorated(style) {
                return None;
            }
            let (ascent, descent) = ascent_descent(cx, style);
            let padding = style.padding.map(|p| p.px(basis).unwrap_or(0.0));
            let [bt, _, bb, _] = style.border_width;
            let top = line_y - ascent - padding[0] - bt;
            let bottom = line_y + descent + padding[2] + bb;
            Some((
                node,
                Rect {
                    x: left,
                    y: top,
                    width: right - left,
                    height: bottom - top,
                },
            ))
        })
        .collect()
}

/// Make each line's bidi base direction the CSS `direction`. cosmic-text takes it from the
/// first strong letter of each `\n`-separated paragraph (like `dir=auto`) and has no
/// setting, so an invisible RLM or LRM mark is put first. Plain left-to-right text needs none.
fn set_base_direction(spans: &mut Vec<Span>, container: NodeId, direction: Direction) {
    use unicode_bidi::BidiClass::{AL, R};
    let rtl = direction == Direction::Rtl;
    let has_rtl = || {
        spans
            .iter()
            .flat_map(|s| s.text.chars())
            .any(|c| matches!(unicode_bidi::bidi_class(c), R | AL))
    };
    if !rtl && !has_rtl() {
        return;
    }
    let mark = if rtl { RLM } else { LRM };
    for span in spans.iter_mut() {
        span.text = span.text.replace('\n', &format!("\n{mark}"));
    }
    if !spans.is_empty() {
        spans.insert(
            0,
            Span {
                text: mark.into(),
                node: container,
                kind: Kind::Text,
            },
        );
    }
    // A final `\n` ends the last line; a mark after it would start an extra one.
    if let Some(last) = spans.iter_mut().rev().find(|s| !s.text.is_empty())
        && last.text.ends_with(&format!("\n{mark}"))
    {
        last.text.pop();
    }
    attach_edges(spans, mark);
}

/// Bind an edge to the bidi run on its inside. U+2063 alone can inherit the outside level.
fn attach_edges(spans: &mut [Span], base: char) {
    use unicode_bidi::BidiClass::{AL, AN, B, EN, L, R};

    for opening in [false, true] {
        let mut mark = base;
        for i in 0..spans.len() {
            let span = &mut spans[if opening { spans.len() - 1 - i } else { i }];
            match span.kind {
                Kind::Text => {
                    let direction = |ch| match unicode_bidi::bidi_class(ch) {
                        L | EN | AN => Some(LRM),
                        R | AL => Some(RLM),
                        B => Some(base),
                        _ => None,
                    };
                    let inner = if opening {
                        span.text.chars().find_map(direction)
                    } else {
                        span.text.chars().rev().find_map(direction)
                    };
                    mark = inner.unwrap_or(mark);
                }
                Kind::Atomic { .. } => mark = base,
                Kind::Edge { opening: side, .. } if opening == side => {
                    if opening {
                        span.text.insert(0, mark);
                    } else {
                        span.text.push(mark);
                    }
                }
                Kind::Edge { .. } => {}
            }
        }
    }
}

/// The widest line when laid out `width` px wide: min-content at 0, max-content unbounded.
pub fn widest(cx: &mut Cx, items: &[InlineItem], container: NodeId, width: f32) -> f32 {
    // CSS Sizing §5.2.1: cyclic percentage widths are auto, margins and padding zero.
    layout_with_basis(cx, items, container, width, None).map_or(0.0, |lines| {
        lines
            .runs
            .iter()
            .map(|run| run.layout.w)
            .fold(0.0, f32::max)
    })
}

/// CSS Text §4.1: collapse spaces, drop them at line starts and ends; apply `text-transform`;
/// put placeholders for boxes. Returns the spans, and for each element with text or a
/// placeholder in them, the inline boxes it is inside (itself too, if it is one).
/// Records each inline box's opening order.
fn collapse_white_space(
    cx: &Cx,
    items: &[InlineItem],
    container: NodeId,
    basis: Option<f32>,
    atomics: &HashMap<NodeId, (f32, f32)>,
    open_order: &mut HashMap<NodeId, usize>,
) -> (Vec<Span>, HashMap<NodeId, Vec<NodeId>>) {
    let mut out = Spans::default();
    let mut open: Vec<NodeId> = Vec::new();
    let mut chains: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
    chains.insert(container, Vec::new());
    // Horizontal margin, and border plus padding, on the inline box's start or end side.
    let edges = |el: NodeId, opening: bool| {
        let style = cx.style(el);
        let side = if opening == (style.direction == Direction::Ltr) {
            3
        } else {
            1
        };
        let px = |l: style::Length| l.px(basis).unwrap_or(0.0);
        let border = style.border_width[side];
        (px(style.margin[side]), border + px(style.padding[side]))
    };
    for (index, item) in items.iter().enumerate() {
        match *item {
            InlineItem::LineBreak { style } => out.line_break(style),
            InlineItem::Text { ref text, style } => {
                chains.entry(style).or_insert_with(|| open.clone());
                let style_ref = cx.style(style);
                let (ws, transform) = (style_ref.white_space, style_ref.text_transform);
                for ch in text.chars() {
                    if ch == '\n'
                        && matches!(
                            ws,
                            WhiteSpace::Pre
                                | WhiteSpace::PreWrap
                                | WhiteSpace::PreLine
                                | WhiteSpace::BreakSpaces
                        )
                    {
                        out.line_break(style);
                    } else if collapses_spaces(ws) && is_space(ch) {
                        out.space(style);
                    } else {
                        out.push(ch, style, transform);
                    }
                }
            }
            // The margin belongs to the box around this one; border and padding to it.
            InlineItem::Open { el } => {
                open_order.insert(el, index);
                let (margin, inner) = edges(el, true);
                out.edge(*open.last().unwrap_or(&container), el, margin, true);
                open.push(el);
                chains.insert(el, open.clone());
                out.edge(el, el, inner, true);
            }
            InlineItem::Close { el } => {
                let (margin, inner) = edges(el, false);
                out.edge(el, el, inner, false);
                open.pop();
                out.edge(*open.last().unwrap_or(&container), el, margin, false);
            }
            InlineItem::Atomic(ref b) => {
                let node = b.node.expect("atomic inlines are elements");
                chains.insert(node, open.clone());
                let (w, h) = atomics[&node];
                out.atomic(node, w, h);
            }
        }
    }
    out.trim_trailing_space();
    // A final `\n` ends the last line without starting another: cosmic-text, like
    // `str::lines`, already treats it that way.
    (out.spans, chains)
}

#[derive(Default)]
struct Spans {
    spans: Vec<Span>,
    /// Text so far ends with a collapsible space (which a line end would remove).
    trailing_space: bool,
    /// Text so far is empty or ends with a line break or collapsible space.
    no_space_needed: bool,
    /// The last character was part of a word, for `text-transform: capitalize`.
    in_word: bool,
}

impl Spans {
    fn append(&mut self, ch: char, node: NodeId) {
        match self.spans.last_mut() {
            Some(s) if s.node == node && s.kind == Kind::Text => s.text.push(ch),
            _ => self.spans.push(Span {
                text: ch.to_string(),
                node,
                kind: Kind::Text,
            }),
        }
    }

    fn push(&mut self, ch: char, node: NodeId, transform: TextTransform) {
        let word = ch.is_alphanumeric() || matches!(ch, '\'' | '\u{2019}');
        match transform {
            TextTransform::Uppercase => ch.to_uppercase().for_each(|c| self.append(c, node)),
            TextTransform::Lowercase => ch.to_lowercase().for_each(|c| self.append(c, node)),
            // TODO(spec): titlecase; word boundaries per UAX #29.
            TextTransform::Capitalize if word && !self.in_word => {
                ch.to_uppercase().for_each(|c| self.append(c, node))
            }
            _ => self.append(ch, node),
        }
        self.in_word = word;
        self.trailing_space = false;
        self.no_space_needed = false;
    }

    /// Inline box edges don't take part in white-space collapsing.
    fn edge(&mut self, node: NodeId, element: NodeId, width: f32, opening: bool) {
        if width == 0.0 {
            return;
        }
        self.spans.push(Span {
            text: EDGE.into(),
            node,
            kind: Kind::Edge {
                width,
                element,
                opening,
            },
        });
    }

    fn atomic(&mut self, node: NodeId, width: f32, height: f32) {
        self.spans.push(Span {
            text: OBJECT.into(),
            node,
            kind: Kind::Atomic { width, height },
        });
        self.in_word = false;
        self.trailing_space = false;
        self.no_space_needed = false;
    }

    fn space(&mut self, node: NodeId) {
        self.in_word = false;
        if self.spans.is_empty() || self.no_space_needed {
            return;
        }
        self.append(' ', node);
        self.trailing_space = true;
        self.no_space_needed = true;
    }

    fn line_break(&mut self, node: NodeId) {
        self.trim_trailing_space();
        self.append('\n', node);
        self.no_space_needed = true;
        self.in_word = false;
    }

    fn trim_trailing_space(&mut self) {
        if self.trailing_space
            && let Some(s) = self
                .spans
                .iter_mut()
                .rev()
                .find(|s| s.kind == Kind::Text && !s.text.is_empty())
        {
            s.text.pop();
        }
        self.trailing_space = false;
    }
}

/// A font's ascent and descent at `style`'s size, in px.
fn ascent_descent(cx: &mut Cx, style: &ComputedStyle) -> (f32, f32) {
    let weight = fontdb::Weight(style.font_weight);
    let metrics = query_font(cx, style)
        .and_then(|id| cx.fonts.get_font(id, weight))
        .map(|font| *font.metrics());
    match metrics {
        Some(m) if m.units_per_em > 0 => {
            let upm = f32::from(m.units_per_em);
            (
                m.ascent / upm * style.font_size,
                m.descent.abs() / upm * style.font_size,
            )
        }
        _ => (0.8 * style.font_size, 0.2 * style.font_size),
    }
}

/// The used line height in px.
pub fn line_height(cx: &mut Cx, style: &ComputedStyle) -> f32 {
    match style.line_height {
        LineHeight::Px(px) => px,
        LineHeight::Number(n) => n * style.font_size,
        LineHeight::Normal => normal_line_height(cx, style),
    }
}

/// `line-height: normal` from the font's ascent, descent and line gap, as Chrome does.
fn normal_line_height(cx: &mut Cx, style: &ComputedStyle) -> f32 {
    let weight = fontdb::Weight(style.font_weight);
    let metrics = query_font(cx, style)
        .and_then(|id| cx.fonts.get_font(id, weight))
        .map(|font| *font.metrics());
    match metrics {
        Some(m) if m.units_per_em > 0 => {
            (m.ascent + m.descent.abs() + m.leading) / f32::from(m.units_per_em) * style.font_size
        }
        _ => 1.2 * style.font_size,
    }
}

/// The first family in `font-family` that exists, by its real name.
fn font_family(cx: &Cx, style: &ComputedStyle) -> String {
    query_font(cx, style)
        .and_then(|id| cx.fonts.db().face(id))
        .and_then(|face| face.families.first())
        .map_or_else(|| "serif".into(), |(name, _)| name.clone())
}

fn query_font(cx: &Cx, style: &ComputedStyle) -> Option<fontdb::ID> {
    let families: Vec<fontdb::Family> = style
        .font_family
        .iter()
        .map(|name| match name.to_ascii_lowercase().as_str() {
            "serif" => fontdb::Family::Serif,
            "sans-serif" | "system-ui" | "ui-sans-serif" | "-apple-system" => {
                fontdb::Family::SansSerif
            }
            "monospace" | "ui-monospace" => fontdb::Family::Monospace,
            "cursive" => fontdb::Family::Cursive,
            "fantasy" => fontdb::Family::Fantasy,
            _ => fontdb::Family::Name(name),
        })
        .chain([fontdb::Family::Serif])
        .collect();
    cx.fonts.db().query(&fontdb::Query {
        families: &families,
        weight: fontdb::Weight(style.font_weight),
        style: match style.font_style {
            FontStyle::Normal => fontdb::Style::Normal,
            FontStyle::Italic => fontdb::Style::Italic,
            FontStyle::Oblique => fontdb::Style::Oblique,
        },
        stretch: fontdb::Stretch::Normal,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_boxes_follow_open_order() {
        let style = ComputedStyle::initial();
        let mut decorated = style.clone();
        decorated.background_color.a = 255;
        let styles = [Some(style), Some(decorated.clone()), Some(decorated)];
        let ahem = include_bytes!("../../../tests/fonts/Ahem.ttf").to_vec();
        let mut cx = Cx {
            styles: &styles,
            fonts: &mut crate::fonts_from_data(vec![ahem]),
            statics: HashMap::new(),
        };
        let items = [
            InlineItem::Open { el: 2 },
            InlineItem::Open { el: 1 },
            InlineItem::Text {
                style: 1,
                text: "x".into(),
            },
            InlineItem::Close { el: 1 },
            InlineItem::Close { el: 2 },
        ];
        let lines = layout(&mut cx, &items, 0, 100.0).unwrap();
        let nodes: Vec<_> = lines.boxes.iter().map(|&(node, _)| node).collect();
        assert_eq!(nodes, [2, 1]);
    }
}
