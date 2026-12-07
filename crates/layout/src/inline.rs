//! Inline layout: white-space processing, then shaping and line breaking with cosmic-text.
//! Blink's `core/layout/inline/` does this itself with HarfBuzz; we delegate to cosmic-text.

use cosmic_text::{
    Align, Attrs, Buffer, Color, Family, Metrics, Shaping, Style, UnderlineStyle, Weight, Wrap,
};
use dom::NodeId;
use style::{ComputedStyle, Direction, FontStyle, LineHeight, TextAlign, WhiteSpace};

use crate::Cx;
use crate::box_tree::{InlineItem, collapses_spaces, is_space};

/// Lay out a paragraph `width` px wide. `None` if it has no content at all.
pub fn layout(cx: &mut Cx, items: &[InlineItem], container: NodeId, width: f32) -> Option<Buffer> {
    let mut spans = collapse_white_space(cx, items);
    // A paragraph with a forced break (`<p><br></p>`) still has one, empty, line.
    let has_break = items
        .iter()
        .any(|i| matches!(i, InlineItem::LineBreak { .. }));
    if spans.iter().all(|(text, _)| text.is_empty()) && !has_break {
        return None;
    }

    let container = cx.style(container);
    set_base_direction(&mut spans, container.direction);
    let strut = line_height(cx, container);
    let mut buffer = Buffer::new_empty(Metrics::new(container.font_size, strut));
    buffer.set_size(Some(width), None);
    buffer.set_wrap(match container.white_space {
        WhiteSpace::Nowrap | WhiteSpace::Pre => Wrap::None,
        // `overflow-wrap: normal`: a word too long for the line overflows, unbroken.
        _ => Wrap::Word,
    });
    let rtl = container.direction == Direction::Rtl;
    let align = match container.text_align {
        TextAlign::Left => Align::Left,
        TextAlign::Right => Align::Right,
        TextAlign::Start | TextAlign::End if rtl == (container.text_align == TextAlign::Start) => {
            Align::Right
        }
        TextAlign::Start | TextAlign::End => Align::Left,
        TextAlign::Center => Align::Center,
        TextAlign::Justify => Align::Justified,
    };

    // Attrs borrow their family name, so resolve every span's font first.
    let fonts: Vec<(String, f32)> = spans
        .iter()
        .map(|&(_, node)| {
            let style = cx.style(node);
            let family = font_family(cx, style);
            (family, line_height(cx, style).max(strut))
        })
        .collect();
    let attrs: Vec<Attrs> = spans
        .iter()
        .zip(&fonts)
        .map(|(&(_, node), (family, line_height))| {
            let style = cx.style(node);
            let c = style.color;
            let lines = style.text_decoration;
            let attrs = Attrs::new()
                .family(Family::Name(family))
                .weight(Weight(style.font_weight))
                .style(match style.font_style {
                    FontStyle::Normal => Style::Normal,
                    FontStyle::Italic => Style::Italic,
                    FontStyle::Oblique => Style::Oblique,
                })
                .color(Color::rgba(c.r, c.g, c.b, c.a))
                .metadata(node)
                // chisle: max with the container's line height approximates the CSS strut.
                .metrics(Metrics::new(style.font_size, *line_height));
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
        })
        .collect();
    let default = attrs.first().cloned().unwrap_or_else(Attrs::new);
    buffer.set_rich_text(
        spans.iter().map(|(text, _)| text.as_str()).zip(attrs),
        &default,
        Shaping::Advanced,
        Some(align),
    );
    buffer.shape_until_scroll(cx.fonts, false);
    Some(buffer)
}

/// Make each line's bidi base direction the CSS `direction`. cosmic-text takes it from the
/// first strong letter of each `\n`-separated paragraph (like `dir=auto`) and has no
/// setting, so an invisible RLM or LRM mark is put first. Plain left-to-right text needs none.
fn set_base_direction(spans: &mut [(String, NodeId)], direction: Direction) {
    use unicode_bidi::BidiClass::{AL, R};
    let rtl = direction == Direction::Rtl;
    let has_rtl = || {
        spans
            .iter()
            .flat_map(|(t, _)| t.chars())
            .any(|c| matches!(unicode_bidi::bidi_class(c), R | AL))
    };
    if !rtl && !has_rtl() {
        return;
    }
    let mark = if rtl { '\u{200F}' } else { '\u{200E}' };
    for (text, _) in spans.iter_mut() {
        *text = text.replace('\n', &format!("\n{mark}"));
    }
    if let Some((first, _)) = spans.first_mut() {
        first.insert(0, mark);
    }
    // A final `\n` ends the last line; a mark after it would start an extra one.
    if let Some((last, _)) = spans.iter_mut().rev().find(|(t, _)| !t.is_empty())
        && last.ends_with(&format!("\n{mark}"))
    {
        last.pop();
    }
}

/// Height of a laid-out paragraph.
pub fn height(buffer: &Buffer) -> f32 {
    buffer
        .layout_runs()
        .map(|run| run.line_top + run.line_height)
        .fold(0.0, f32::max)
}

/// CSS Text §4.1: collapse spaces, drop them at line starts and ends. Returns text spans with
/// the element each takes its style from. Forced breaks become `\n`.
fn collapse_white_space(cx: &Cx, items: &[InlineItem]) -> Vec<(String, NodeId)> {
    let mut out = Spans::default();
    for item in items {
        match *item {
            InlineItem::LineBreak { style } => out.line_break(style),
            InlineItem::Text { ref text, style } => {
                let ws = cx.style(style).white_space;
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
                        out.push(ch, style);
                    }
                }
            }
        }
    }
    out.trim_trailing_space();
    // A final `\n` ends the last line without starting another: cosmic-text, like
    // `str::lines`, already treats it that way.
    out.spans
}

#[derive(Default)]
struct Spans {
    spans: Vec<(String, NodeId)>,
    /// Text so far ends with a collapsible space (which a line end would remove).
    trailing_space: bool,
    /// Text so far is empty or ends with a line break or collapsible space.
    no_space_needed: bool,
}

impl Spans {
    fn append(&mut self, ch: char, node: NodeId) {
        match self.spans.last_mut() {
            Some((text, n)) if *n == node => text.push(ch),
            _ => self.spans.push((ch.to_string(), node)),
        }
    }

    fn push(&mut self, ch: char, node: NodeId) {
        self.append(ch, node);
        self.trailing_space = false;
        self.no_space_needed = false;
    }

    fn space(&mut self, node: NodeId) {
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
    }

    fn trim_trailing_space(&mut self) {
        if self.trailing_space
            && let Some((text, _)) = self.spans.iter_mut().rev().find(|(t, _)| !t.is_empty())
        {
            text.pop();
        }
        self.trailing_space = false;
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
