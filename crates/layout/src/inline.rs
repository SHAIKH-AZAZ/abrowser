//! Inline layout: white-space processing, then shaping and line breaking with cosmic-text.
//! Blink's `core/layout/inline/` does this itself with HarfBuzz; we delegate to cosmic-text.
//!
//! cosmic-text has no inline objects, so what isn't text is a placeholder character: U+034F
//! COMBINING GRAPHEME JOINER, which shapes to nothing and joins the character before it for
//! line breaking. Letter spacing gives it a width, and its own line height a height. An atomic
//! inline is placed where its placeholder lands; an inline box's horizontal margin, and its
//! border and padding, are placeholders at each end.

use std::collections::HashMap;

use cosmic_text::{
    Align, Attrs, Buffer, Color, Family, Metrics, Shaping, Style, UnderlineStyle, Weight, Wrap,
};
use dom::NodeId;
use style::{
    BorderStyle, ComputedStyle, Direction, FontStyle, LineHeight, TextAlign, TextTransform,
    WhiteSpace,
};

use crate::box_tree::{InlineItem, collapses_spaces, is_space};
use crate::positioned::translate;
use crate::{Cx, Fragment, Rect};

const PLACEHOLDER: char = '\u{34F}';

/// A laid-out paragraph.
pub struct Lines {
    pub buffer: Buffer,
    /// Atomic inlines, placed relative to the paragraph's top-left.
    pub atomics: Vec<Fragment>,
    /// Inline boxes with a background or border: the border box of each on each line it is
    /// on, relative to the paragraph's top-left.
    pub boxes: Vec<(NodeId, Rect)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    /// Space for an inline box's edge, or an atomic inline's margin box.
    Placeholder {
        width: f32,
        height: Option<f32>,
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
    // Atomic inlines first: their placeholders take their size.
    let mut atomics = Vec::new();
    for item in items {
        if let InlineItem::Atomic(b) = item {
            let node = b.node.expect("atomic inlines are elements");
            let (fragment, size) = cx.atomic(b, width);
            atomics.push((node, fragment, size));
        }
    }
    let sizes: HashMap<NodeId, (f32, f32)> = atomics.iter().map(|(n, _, s)| (*n, *s)).collect();
    let (mut spans, chains) = collapse_white_space(cx, items, container, width, &sizes);
    // A paragraph with a forced break (`<p><br></p>`) still has one, empty, line.
    let has_break = items
        .iter()
        .any(|i| matches!(i, InlineItem::LineBreak { .. }));
    if spans.iter().all(|s| s.text.is_empty()) && !has_break {
        return None;
    }

    let container_style = cx.style(container);
    set_base_direction(&mut spans, container_style.direction);
    let strut = line_height(cx, container_style);
    let mut buffer = Buffer::new_empty(Metrics::new(container_style.font_size, strut));
    buffer.set_size(Some(width), None);
    buffer.set_wrap(match container_style.white_space {
        WhiteSpace::Nowrap | WhiteSpace::Pre => Wrap::None,
        // `overflow-wrap: normal`: a word too long for the line overflows, unbroken.
        _ => Wrap::Word,
    });
    let align = text_align(container_style);

    // Attrs borrow their family name, so resolve every span's font first. An atomic inline's
    // placeholder is in the container's font, so it sits on the line like its text.
    let fonts: Vec<(String, f32)> = spans
        .iter()
        .map(|span| {
            let style = match span.kind {
                Kind::Placeholder {
                    height: Some(_), ..
                } => container_style,
                _ => cx.style(span.node),
            };
            let line_height = match span.kind {
                Kind::Placeholder {
                    height: Some(h), ..
                } => h,
                _ => line_height(cx, style),
            };
            // chisle: max with the container's line height approximates the CSS strut.
            (font_family(cx, style), line_height.max(strut))
        })
        .collect();
    let attrs: Vec<Attrs> = spans
        .iter()
        .zip(&fonts)
        .map(|(span, (family, line_height))| {
            let style = match span.kind {
                Kind::Text => cx.style(span.node),
                Kind::Placeholder { height: None, .. } => cx.style(span.node),
                Kind::Placeholder { .. } => container_style,
            };
            let base = Attrs::new()
                .family(Family::Name(family))
                .weight(Weight(style.font_weight))
                .style(match style.font_style {
                    FontStyle::Normal => Style::Normal,
                    FontStyle::Italic => Style::Italic,
                    FontStyle::Oblique => Style::Oblique,
                })
                .metadata(span.node)
                .metrics(Metrics::new(style.font_size, *line_height));
            // Letter spacing is in em.
            let em = |px: f32| {
                if style.font_size > 0.0 {
                    px / style.font_size
                } else {
                    0.0
                }
            };
            match span.kind {
                Kind::Placeholder { width, .. } => base
                    .color(Color::rgba(0, 0, 0, 0))
                    .letter_spacing(em(width)),
                Kind::Text => text_attrs(base, style).letter_spacing(em(style.letter_spacing)),
            }
        })
        .collect();
    let default = attrs.first().cloned().unwrap_or_else(Attrs::new);
    buffer.set_rich_text(
        spans.iter().map(|s| s.text.as_str()).zip(attrs),
        &default,
        Shaping::Advanced,
        Some(align),
    );
    buffer.shape_until_scroll(cx.fonts, false);

    // Each atomic inline goes where its placeholder is, centred on the line.
    // TODO(spec): `vertical-align`; the baseline is its last line's, or its bottom margin edge.
    let mut placed = Vec::new();
    for (node, mut fragment, (_, height)) in atomics {
        let glyph = buffer.layout_runs().find_map(|run| {
            let g = run.glyphs.iter().find(|g| g.metadata == node)?;
            Some((g.x, run.line_top + (run.line_height - height) / 2.0))
        });
        let (x, y) = glyph.unwrap_or_default();
        translate(&mut fragment, x, y);
        placed.push(fragment);
    }
    let boxes = inline_boxes(cx, &buffer, &chains, width);
    Some(Lines {
        buffer,
        atomics: placed,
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

fn text_attrs<'a>(attrs: Attrs<'a>, style: &ComputedStyle) -> Attrs<'a> {
    let c = style.color;
    let lines = style.text_decoration;
    let attrs = attrs.color(Color::rgba(c.r, c.g, c.b, c.a));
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
    buffer: &Buffer,
    chains: &HashMap<NodeId, Vec<NodeId>>,
    width: f32,
) -> Vec<(NodeId, Rect)> {
    let mut decorated_boxes: Vec<NodeId> = chains
        .values()
        .flatten()
        .copied()
        .filter(|&n| decorated(cx.style(n)))
        .collect();
    decorated_boxes.sort_unstable(); // tree order: parents paint first
    decorated_boxes.dedup();
    let mut out = Vec::new();
    for node in decorated_boxes {
        let style = cx.style(node);
        let (ascent, descent) = ascent_descent(cx, style);
        let padding = style.padding.map(|p| p.px(Some(width)).unwrap_or(0.0));
        let [bt, _, bb, _] = style.border_width;
        for run in buffer.layout_runs() {
            let inside = |g: &&cosmic_text::LayoutGlyph| {
                chains.get(&g.metadata).is_some_and(|c| c.contains(&node))
            };
            let range = run
                .glyphs
                .iter()
                .filter(inside)
                .fold(None, |r: Option<(f32, f32)>, g| {
                    let (a, b) = r.unwrap_or((g.x, g.x + g.w));
                    Some((a.min(g.x), b.max(g.x + g.w)))
                });
            if let Some((left, right)) = range {
                let top = run.line_y - ascent - padding[0] - bt;
                let bottom = run.line_y + descent + padding[2] + bb;
                let rect = Rect {
                    x: left,
                    y: top,
                    width: right - left,
                    height: bottom - top,
                };
                out.push((node, rect));
            }
        }
    }
    out
}

/// Make each line's bidi base direction the CSS `direction`. cosmic-text takes it from the
/// first strong letter of each `\n`-separated paragraph (like `dir=auto`) and has no
/// setting, so an invisible RLM or LRM mark is put first. Plain left-to-right text needs none.
fn set_base_direction(spans: &mut Vec<Span>, direction: Direction) {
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
    let mark = if rtl { '\u{200F}' } else { '\u{200E}' };
    for span in spans.iter_mut() {
        span.text = span.text.replace('\n', &format!("\n{mark}"));
    }
    // Its own span: a placeholder's letter spacing would apply to the mark too.
    if let Some(first) = spans.first() {
        let node = first.node;
        spans.insert(
            0,
            Span {
                text: mark.into(),
                node,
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
}

/// The widest line when laid out `width` px wide: min-content at 0, max-content unbounded.
pub fn widest(cx: &mut Cx, items: &[InlineItem], container: NodeId, width: f32) -> f32 {
    layout(cx, items, container, width).map_or(0.0, |lines| {
        lines
            .buffer
            .layout_runs()
            .map(|run| run.line_w)
            .fold(0.0, f32::max)
    })
}

/// Height of a laid-out paragraph.
pub fn height(buffer: &Buffer) -> f32 {
    buffer
        .layout_runs()
        .map(|run| run.line_top + run.line_height)
        .fold(0.0, f32::max)
}

/// CSS Text §4.1: collapse spaces, drop them at line starts and ends; apply `text-transform`;
/// put placeholders for boxes. Returns the spans, and for each element with text or a
/// placeholder in them, the inline boxes it is inside (itself too, if it is one).
fn collapse_white_space(
    cx: &Cx,
    items: &[InlineItem],
    container: NodeId,
    width: f32,
    atomics: &HashMap<NodeId, (f32, f32)>,
) -> (Vec<Span>, HashMap<NodeId, Vec<NodeId>>) {
    let mut out = Spans::default();
    let mut open: Vec<NodeId> = Vec::new();
    let mut chains: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
    chains.insert(container, Vec::new());
    // Horizontal margin, and border plus padding, of inline box `el` on `side` (1 or 3).
    let edges = |el: NodeId, side: usize| {
        let style = cx.style(el);
        let px = |l: style::Length| l.px(Some(width)).unwrap_or(0.0);
        let border = style.border_width[side];
        (px(style.margin[side]), border + px(style.padding[side]))
    };
    for item in items {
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
                let (margin, inner) = edges(el, 3);
                out.placeholder(*open.last().unwrap_or(&container), margin, None);
                open.push(el);
                chains.insert(el, open.clone());
                out.placeholder(el, inner, None);
            }
            InlineItem::Close { el } => {
                let (margin, inner) = edges(el, 1);
                out.placeholder(el, inner, None);
                open.pop();
                out.placeholder(*open.last().unwrap_or(&container), margin, None);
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

    /// A placeholder `width` px wide (and, for an atomic inline, `height` tall). Inline box
    /// edges don't take part in white-space collapsing.
    fn placeholder(&mut self, node: NodeId, width: f32, height: Option<f32>) {
        if width == 0.0 && height.is_none() {
            return;
        }
        self.spans.push(Span {
            text: PLACEHOLDER.into(),
            node,
            kind: Kind::Placeholder { width, height },
        });
    }

    fn atomic(&mut self, node: NodeId, width: f32, height: f32) {
        self.placeholder(node, width, Some(height));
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
