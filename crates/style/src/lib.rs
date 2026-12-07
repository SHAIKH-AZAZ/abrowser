//! blink/core/css: stylesheets, selector matching, the cascade and computed style.
//!
//! Computed values only: `em`/`rem` become px here, while `%`, viewport units and `auto`
//! stay symbolic until layout knows the containing block and viewport.

mod properties;
mod selector;
mod sheet;

use std::fmt;
use std::sync::LazyLock;

use cssparser::Parser;
use dom::{DOCUMENT, Document, NodeId};

pub use properties::{
    BorderStyle, BoxSizing, Decorations, Direction, Display, FontStyle, Rgba, TextAlign, WhiteSpace,
};
use properties::{INHERITED, Prop, SIDES, Unit, Value};
use sheet::Declaration;
pub use sheet::Stylesheet;

static UA: LazyLock<Stylesheet> = LazyLock::new(|| Stylesheet::parse(include_str!("ua.css")));

/// A computed length.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Length {
    Px(f32),
    Percent(f32),
    Vw(f32),
    Vh(f32),
    Auto,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    Normal,
    /// A multiple of the element's own font size; inherited as the number.
    Number(f32),
    Px(f32),
}

/// Sides are indexed top, right, bottom, left.
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
    pub display: Display,
    pub color: Rgba,
    pub background_color: Rgba,
    pub font_family: Vec<String>,
    pub font_size: f32,
    pub font_style: FontStyle,
    pub font_weight: u16,
    pub line_height: LineHeight,
    pub text_align: TextAlign,
    pub white_space: WhiteSpace,
    pub direction: Direction,
    pub box_sizing: BoxSizing,
    pub text_decoration: Decorations,
    pub margin: [Length; 4],
    pub padding: [Length; 4],
    pub border_width: [f32; 4],
    pub border_style: [BorderStyle; 4],
    pub border_color: [Rgba; 4],
    pub width: Length,
    pub height: Length,
    /// `None` is `max-width: none`.
    pub max_width: Option<Length>,
}

const BLACK: Rgba = Rgba {
    r: 0,
    g: 0,
    b: 0,
    a: 255,
};
const TRANSPARENT: Rgba = Rgba {
    r: 0,
    g: 0,
    b: 0,
    a: 0,
};

impl ComputedStyle {
    pub fn initial() -> Self {
        ComputedStyle {
            display: Display::Inline,
            color: BLACK,
            background_color: TRANSPARENT,
            font_family: vec!["serif".into()],
            font_size: 16.0,
            font_style: FontStyle::Normal,
            font_weight: 400,
            line_height: LineHeight::Normal,
            text_align: TextAlign::Start,
            white_space: WhiteSpace::Normal,
            direction: Direction::Ltr,
            box_sizing: BoxSizing::ContentBox,
            text_decoration: Decorations::default(),
            margin: [Length::Px(0.0); 4],
            padding: [Length::Px(0.0); 4],
            border_width: [3.0; 4], // `medium`; zeroed while the style is `none`
            border_style: [BorderStyle::None; 4],
            border_color: [BLACK; 4], // really `currentColor`, resolved in `cascade`
            width: Length::Auto,
            height: Length::Auto,
            max_width: None,
        }
    }

    /// Copy one property's value from `src`.
    fn copy(&mut self, prop: Prop, src: &ComputedStyle) {
        match prop {
            Prop::Display => self.display = src.display,
            Prop::Color => self.color = src.color,
            Prop::BackgroundColor => self.background_color = src.background_color,
            Prop::FontFamily => self.font_family.clone_from(&src.font_family),
            Prop::FontSize => self.font_size = src.font_size,
            Prop::FontStyle => self.font_style = src.font_style,
            Prop::FontWeight => self.font_weight = src.font_weight,
            Prop::LineHeight => self.line_height = src.line_height,
            Prop::TextAlign => self.text_align = src.text_align,
            Prop::WhiteSpace => self.white_space = src.white_space,
            Prop::Direction => self.direction = src.direction,
            Prop::BoxSizing => self.box_sizing = src.box_sizing,
            Prop::TextDecoration => self.text_decoration = src.text_decoration,
            Prop::Margin(s) => self.margin[s as usize] = src.margin[s as usize],
            Prop::Padding(s) => self.padding[s as usize] = src.padding[s as usize],
            Prop::BorderWidth(s) => self.border_width[s as usize] = src.border_width[s as usize],
            Prop::BorderStyle(s) => self.border_style[s as usize] = src.border_style[s as usize],
            Prop::BorderColor(s) => self.border_color[s as usize] = src.border_color[s as usize],
            Prop::Width => self.width = src.width,
            Prop::Height => self.height = src.height,
            Prop::MaxWidth => self.max_width = src.max_width,
        }
    }

    /// Set `prop` from a specified `value`. Props whose value is `currentColor` go into
    /// `current`, resolved once `color` is final.
    fn set(&mut self, prop: Prop, value: &Value, cx: &Context, current: &mut Vec<Prop>) {
        let font_size = self.font_size;
        let length = |value: &Value| match *value {
            Value::Auto => Length::Auto,
            Value::Length(v, unit) => match unit {
                Unit::Px => Length::Px(v),
                Unit::Em => Length::Px(v * font_size),
                Unit::Rem => Length::Px(v * cx.root_font_size),
                Unit::Percent => Length::Percent(v),
                Unit::Vw => Length::Vw(v),
                Unit::Vh => Length::Vh(v),
            },
            _ => unreachable!("{prop:?} cannot have value {value:?}"),
        };
        match (prop, value) {
            (Prop::Color, Value::CurrentColor) => self.color = cx.parent.color,
            (_, Value::CurrentColor) => current.push(prop),
            (Prop::Display, Value::Display(d)) => self.display = *d,
            (Prop::Color, Value::Color(c)) => self.color = *c,
            (Prop::BackgroundColor, Value::Color(c)) => self.background_color = *c,
            (Prop::BorderColor(s), Value::Color(c)) => self.border_color[s as usize] = *c,
            (Prop::FontFamily, Value::Families(f)) => self.font_family.clone_from(f),
            (Prop::FontSize, &Value::Length(v, unit)) => {
                let parent = cx.parent.font_size;
                self.font_size = match unit {
                    Unit::Px => v,
                    Unit::Em => v * parent,
                    Unit::Percent => v * parent / 100.0,
                    Unit::Rem => v * cx.root_font_size,
                    Unit::Vw | Unit::Vh => return, // TODO(spec): needs the viewport
                }
            }
            (Prop::FontStyle, Value::FontStyle(s)) => self.font_style = *s,
            (Prop::FontWeight, &Value::Number(w)) => self.font_weight = w.round() as u16,
            (Prop::FontWeight, Value::Bolder) => self.font_weight = bolder(cx.parent.font_weight),
            (Prop::FontWeight, Value::Lighter) => self.font_weight = lighter(cx.parent.font_weight),
            (Prop::LineHeight, Value::Normal) => self.line_height = LineHeight::Normal,
            (Prop::LineHeight, &Value::Number(n)) => self.line_height = LineHeight::Number(n),
            (Prop::LineHeight, Value::Length(..)) => match length(value) {
                Length::Px(px) => self.line_height = LineHeight::Px(px),
                Length::Percent(p) => self.line_height = LineHeight::Px(font_size * p / 100.0),
                _ => {} // TODO(spec): viewport units
            },
            (Prop::TextAlign, Value::TextAlign(t)) => self.text_align = *t,
            (Prop::WhiteSpace, Value::WhiteSpace(w)) => self.white_space = *w,
            (Prop::Direction, Value::Direction(d)) => self.direction = *d,
            (Prop::BoxSizing, Value::BoxSizing(b)) => self.box_sizing = *b,
            // `none` cannot remove an ancestor's decoration: it only adds none of its own.
            (Prop::TextDecoration, Value::Decoration(d)) => {
                self.text_decoration = cx.parent.text_decoration.union(*d)
            }
            (Prop::Margin(s), _) => self.margin[s as usize] = length(value),
            (Prop::Padding(s), _) => self.padding[s as usize] = length(value),
            (Prop::BorderWidth(s), _) => {
                if let Length::Px(px) = length(value) {
                    self.border_width[s as usize] = px;
                }
            }
            (Prop::BorderStyle(s), Value::BorderStyle(b)) => self.border_style[s as usize] = *b,
            (Prop::Width, _) => self.width = length(value),
            (Prop::Height, _) => self.height = length(value),
            (Prop::MaxWidth, Value::Normal) => self.max_width = None,
            (Prop::MaxWidth, _) => self.max_width = Some(length(value)),
            _ => unreachable!("{prop:?} cannot have value {value:?}"),
        }
    }

    /// One property's computed value, as CSS text.
    fn value(&self, prop: Prop) -> String {
        match prop {
            Prop::Display => self.display.to_string(),
            Prop::Color => self.color.to_string(),
            Prop::BackgroundColor => self.background_color.to_string(),
            Prop::FontFamily => self.font_family.join(", "),
            Prop::FontSize => px(self.font_size),
            Prop::FontStyle => self.font_style.to_string(),
            Prop::FontWeight => self.font_weight.to_string(),
            Prop::LineHeight => self.line_height.to_string(),
            Prop::TextAlign => self.text_align.to_string(),
            Prop::WhiteSpace => self.white_space.to_string(),
            Prop::Direction => self.direction.to_string(),
            Prop::BoxSizing => self.box_sizing.to_string(),
            Prop::TextDecoration => self.text_decoration.to_string(),
            Prop::Margin(s) => self.margin[s as usize].to_string(),
            Prop::Padding(s) => self.padding[s as usize].to_string(),
            Prop::BorderWidth(s) => px(self.border_width[s as usize]),
            Prop::BorderStyle(s) => self.border_style[s as usize].to_string(),
            Prop::BorderColor(s) => self.border_color[s as usize].to_string(),
            Prop::Width => self.width.to_string(),
            Prop::Height => self.height.to_string(),
            Prop::MaxWidth => self.max_width.map_or("none".into(), |l| l.to_string()),
        }
    }
}

/// What a value is computed against.
struct Context<'a> {
    parent: &'a ComputedStyle,
    initial: &'a ComputedStyle,
    root_font_size: f32,
}

/// Computed style for every element, indexed by `NodeId` (`None` for other nodes).
/// `author` sheets are in document order; see [`author_sheets`].
pub fn compute(doc: &Document, author: &[Stylesheet]) -> Vec<Option<ComputedStyle>> {
    let initial = ComputedStyle::initial();
    let mut styles: Vec<Option<ComputedStyle>> = vec![None; doc.nodes.len()];
    let mut root_font_size = initial.font_size; // `rem` on the root means the initial size
    for el in doc.descendants(DOCUMENT) {
        if doc.element(el).is_none() {
            continue;
        }
        let parent = doc.parent_element(el).and_then(|p| styles[p].as_ref());
        let is_root = parent.is_none();
        let cx = Context {
            parent: parent.unwrap_or(&initial),
            initial: &initial,
            root_font_size,
        };
        let style = cascade(doc, el, author, &cx, is_root);
        if is_root {
            root_font_size = style.font_size;
        }
        styles[el] = Some(style);
    }
    styles
}

/// Cascade priority, lowest first: UA, author, author `!important`, UA `!important`.
fn level(user_agent: bool, important: bool) -> u8 {
    match (user_agent, important) {
        (true, false) => 0,
        (false, false) => 1,
        (false, true) => 2,
        (true, true) => 3,
    }
}

fn cascade(
    doc: &Document,
    el: NodeId,
    author: &[Stylesheet],
    cx: &Context,
    is_root: bool,
) -> ComputedStyle {
    // Every matching declaration, keyed (level, specificity, source order).
    let mut matched: Vec<((u8, u32, usize), &Declaration)> = Vec::new();
    let sheets = std::iter::once((&*UA, true)).chain(author.iter().map(|s| (s, false)));
    let mut order = 0;
    for (sheet, user_agent) in sheets {
        for rule in &sheet.rules {
            order += 1;
            let specificity = rule
                .selectors
                .iter()
                .filter(|s| s.matches(doc, el))
                .map(|s| s.specificity)
                .max();
            if let Some(specificity) = specificity {
                for d in &rule.declarations {
                    matched.push(((level(user_agent, d.important), specificity, order), d));
                }
            }
        }
    }
    // `style=""` beats every selector in the author origin.
    let inline = doc
        .attr(el, "style")
        .map(|s| sheet::parse_declarations(&mut Parser::new(s)))
        .unwrap_or_default();
    for d in &inline {
        matched.push(((level(false, d.important), u32::MAX, order + 1), d));
    }
    matched.sort_by_key(|(key, _)| *key); // stable: later declarations in a rule still win

    // The winning value per property.
    let mut winners: Vec<(Prop, &Value)> = Vec::new();
    for (_, d) in &matched {
        match winners.iter_mut().find(|(p, _)| *p == d.prop) {
            Some(winner) => winner.1 = &d.value,
            None => winners.push((d.prop, &d.value)),
        }
    }
    // font-size first: em lengths and line-height depend on it.
    winners.sort_by_key(|(p, _)| *p != Prop::FontSize);

    let mut style = cx.initial.clone();
    for prop in INHERITED {
        style.copy(prop, cx.parent);
    }
    let mut current: Vec<Prop> = SIDES.map(Prop::BorderColor).to_vec();
    for (prop, value) in winners {
        current.retain(|&p| p != prop);
        let source = match value {
            Value::Inherit => cx.parent,
            Value::Initial | Value::Unset if matches!(prop, Prop::BorderColor(_)) => {
                current.push(prop);
                continue;
            }
            Value::Initial => cx.initial,
            Value::Unset if prop.inherited() => cx.parent,
            Value::Unset => cx.initial,
            _ => {
                style.set(prop, value, cx, &mut current);
                continue;
            }
        };
        style.copy(prop, source);
    }

    for prop in current {
        match prop {
            Prop::BackgroundColor => style.background_color = style.color,
            Prop::BorderColor(s) => style.border_color[s as usize] = style.color,
            _ => {}
        }
    }
    for (width, border) in style.border_width.iter_mut().zip(style.border_style) {
        if matches!(border, BorderStyle::None | BorderStyle::Hidden) {
            *width = 0.0;
        }
    }
    if is_root {
        style.display = blockify(style.display);
    }
    style
}

/// The root element always generates a block-level box.
fn blockify(display: Display) -> Display {
    match display {
        Display::Inline | Display::InlineBlock | Display::Contents => Display::Block,
        Display::InlineFlex => Display::Flex,
        Display::InlineGrid => Display::Grid,
        Display::InlineTable => Display::Table,
        Display::TableRowGroup
        | Display::TableHeaderGroup
        | Display::TableFooterGroup
        | Display::TableRow
        | Display::TableCell
        | Display::TableColumnGroup
        | Display::TableColumn
        | Display::TableCaption => Display::Block,
        other => other,
    }
}

/// https://drafts.csswg.org/css-fonts/#relative-weights
fn bolder(parent: u16) -> u16 {
    match parent {
        ..350 => 400,
        350..550 => 700,
        _ => 900,
    }
}

fn lighter(parent: u16) -> u16 {
    match parent {
        ..100 => parent,
        100..550 => 100,
        550..750 => 400,
        _ => 700,
    }
}

/// Author stylesheets in tree order: `<style>` contents, and `<link rel=stylesheet>` text
/// from `load(href)`, which resolves and fetches it.
pub fn author_sheets(
    doc: &Document,
    mut load: impl FnMut(&str) -> Option<String>,
) -> Vec<Stylesheet> {
    // TODO(spec): evaluate `media` with the @media evaluator once it exists.
    let for_screen = |el| {
        doc.attr(el, "media").is_none_or(|m| {
            matches!(
                m.trim().to_ascii_lowercase().as_str(),
                "" | "all" | "screen"
            )
        })
    };
    doc.descendants(DOCUMENT)
        .filter(|&el| for_screen(el))
        .filter_map(|el| match doc.tag(el)? {
            "style" => Some(Stylesheet::parse(&doc.text_content(el))),
            "link" => {
                let rel = doc.attr(el, "rel")?.to_ascii_lowercase();
                let rel: Vec<&str> = rel.split_ascii_whitespace().collect();
                if !rel.contains(&"stylesheet") || rel.contains(&"alternate") {
                    return None;
                }
                load(doc.attr(el, "href")?).map(|css| Stylesheet::parse(&css))
            }
            _ => None,
        })
        .collect()
}

/// For each element, the properties it sets: those differing from the parent's value
/// (inherited properties) or the initial value (the rest). Implied values are left out:
/// zero border widths and border colours equal to `color` (`currentColor`).
pub fn dump(doc: &Document, styles: &[Option<ComputedStyle>]) -> String {
    let initial = ComputedStyle::initial();
    let mut out = String::new();
    for el in doc.descendants(DOCUMENT) {
        let (Some(tag), Some(style)) = (doc.tag(el), &styles[el]) else {
            continue;
        };
        let parent = doc.parent_element(el).and_then(|p| styles[p].as_ref());
        let depth =
            std::iter::successors(doc.parent_element(el), |&p| doc.parent_element(p)).count();
        let pad = "  ".repeat(depth);
        out += &format!("| {pad}<{tag}>\n");
        for prop in Prop::all() {
            let reference = match parent {
                Some(parent) if prop.inherited() => parent,
                _ => &initial,
            };
            let implied = match prop {
                Prop::BorderWidth(s) => style.border_width[s as usize] == 0.0,
                Prop::BorderColor(s) => style.border_color[s as usize] == style.color,
                _ => false,
            };
            let value = style.value(prop);
            if !implied && value != reference.value(prop) {
                out += &format!("| {pad}  {}: {value}\n", prop.name());
            }
        }
    }
    out
}

fn px(v: f32) -> String {
    format!("{}px", (v * 100.0).round() / 100.0)
}

impl fmt::Display for Rgba {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let Rgba { r, g, b, a } = *self;
        if a == 255 {
            write!(f, "rgb({r}, {g}, {b})")
        } else {
            let alpha = (f32::from(a) / 255.0 * 100.0).round() / 100.0;
            write!(f, "rgba({r}, {g}, {b}, {alpha})")
        }
    }
}

impl fmt::Display for Length {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            Length::Px(v) => f.write_str(&px(v)),
            Length::Percent(v) => write!(f, "{v}%"),
            Length::Vw(v) => write!(f, "{v}vw"),
            Length::Vh(v) => write!(f, "{v}vh"),
            Length::Auto => f.write_str("auto"),
        }
    }
}

impl fmt::Display for LineHeight {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            LineHeight::Normal => f.write_str("normal"),
            LineHeight::Number(n) => write!(f, "{n}"),
            LineHeight::Px(v) => f.write_str(&px(v)),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_ua_rule_parses() {
        let source = include_str!("ua.css");
        assert_eq!(super::UA.rules.len(), source.matches('{').count());
        // Each `name: value;` written should survive as at least one declaration.
        let written = source.matches(';').count();
        let parsed: usize = super::UA.rules.iter().map(|r| r.declarations.len()).sum();
        assert!(
            parsed >= written,
            "{parsed} declarations parsed, {written} written"
        );
    }

    /// The `text-decoration-line` computed for the first `<span>` in `html`.
    fn decoration(html: &str) -> String {
        let doc = dom::parse(html);
        let styles = super::compute(&doc, &[]);
        let span = doc
            .descendants(dom::DOCUMENT)
            .find(|&n| doc.tag(n) == Some("span"));
        styles[span.unwrap()]
            .as_ref()
            .unwrap()
            .text_decoration
            .to_string()
    }

    #[test]
    fn text_decoration_parses_and_propagates() {
        let span = |css: &str| decoration(&format!("<span style='{css}'>x</span>"));
        assert_eq!(span(""), "none");
        assert_eq!(
            span("text-decoration: underline line-through"),
            "underline line-through"
        );
        assert_eq!(span("text-decoration-line: overline"), "overline");
        assert_eq!(span("text-decoration: underline dotted red"), "underline");
        // Invalid: dropped, leaving the initial value.
        assert_eq!(span("text-decoration: underline none"), "none");
        assert_eq!(span("text-decoration-line: red underline"), "none");
        // A link's underline reaches its descendants, and `none` cannot remove it.
        let inside = "<a href=x><span style='text-decoration: none'>x</span></a>";
        assert_eq!(decoration(inside), "underline");
        let both = "<a href=x><span style='text-decoration: line-through'>x</span></a>";
        assert_eq!(decoration(both), "underline line-through");
        // The shorthand without a line resets the link's own underline.
        let reset = "<a href=x style='text-decoration: blue'><span>x</span></a>";
        assert_eq!(decoration(reset), "none");
    }
}
