//! blink/core/css: stylesheets, selector matching, the cascade and computed style.
//!
//! Computed values only: `em`/`rem` become px here, while `%`, viewport units and `auto`
//! stay symbolic until layout knows the containing block and viewport.

mod calc;
mod grid;
mod media;
mod properties;
mod selector;
mod sheet;
mod vars;

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, LazyLock};

use cssparser::Parser;
use dom::{DOCUMENT, Document, NodeId};

use calc::{Basis, Num};
pub use grid::{AutoFlow, Breadth, GridLine, Repeat, Track, TrackItem};
pub use media::{Device, MediaList};
pub use properties::{
    Align, BorderStyle, BoxSizing, Corner, Decorations, Direction, Display, FlexDirection,
    FlexWrap, FontStyle, Overflow, PointerEvents, Position, Rgba, Sizing, TextAlign, TextTransform,
    Visibility, WhiteSpace,
};
use properties::{INHERITED, Pending, Prop, SIDES, Unit, Value};
pub use selector::{InvalidSelector, SelectorList};
pub use sheet::Stylesheet;
use sheet::{Declaration, Rule};

static UA: LazyLock<Stylesheet> = LazyLock::new(|| Stylesheet::parse(include_str!("ua.css")));

/// A computed length. Viewport units are px by now; percentages wait for layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Length {
    Px(f32),
    Percent(f32),
    /// `calc()` mixing both: px plus a percentage.
    Calc {
        px: f32,
        percent: f32,
    },
    Auto,
    /// `min-content`, `max-content`, `fit-content`: sized by the contents.
    Content(Sizing),
    /// `min()`/`max()` of two px + % terms, picked once the percentage basis is known.
    Pick {
        max: bool,
        a: (f32, f32),
        b: (f32, f32),
    },
}

impl Length {
    /// In px, given what percentages are of. `None` for `auto` and content sizes, and for
    /// percentages without a `basis`.
    pub fn px(self, basis: Option<f32>) -> Option<f32> {
        let term = |(px, percent): (f32, f32)| match percent {
            0.0 => Some(px),
            _ => Some(px + basis? * percent / 100.0),
        };
        match self {
            Length::Px(v) => Some(v),
            Length::Percent(p) => term((0.0, p)),
            Length::Calc { px, percent } => term((px, percent)),
            Length::Pick { max, a, b } => {
                let (a, b) = (term(a)?, term(b)?);
                Some(if max { a.max(b) } else { a.min(b) })
            }
            Length::Auto | Length::Content(_) => None,
        }
    }

    fn from_parts(px: f32, percent: f32) -> Length {
        match (px, percent) {
            (_, 0.0) => Length::Px(px),
            (0.0, _) => Length::Percent(percent),
            _ => Length::Calc { px, percent },
        }
    }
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
    pub min_width: Length,
    pub min_height: Length,
    pub max_height: Option<Length>,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: Length,
    pub justify_content: Align,
    pub align_content: Align,
    pub align_items: Align,
    pub align_self: Align,
    pub justify_items: Align,
    pub justify_self: Align,
    /// `normal` is 0 in flex and grid containers.
    pub row_gap: Length,
    pub column_gap: Length,
    pub grid_template_columns: Arc<[TrackItem<Length>]>,
    pub grid_template_rows: Arc<[TrackItem<Length>]>,
    /// Empty is `auto`.
    pub grid_auto_columns: Arc<[Track<Length>]>,
    pub grid_auto_rows: Arc<[Track<Length>]>,
    pub grid_auto_flow: AutoFlow,
    /// Start and end lines.
    pub grid_row: [GridLine; 2],
    pub grid_column: [GridLine; 2],
    pub position: Position,
    /// `top`, `right`, `bottom`, `left`.
    pub inset: [Length; 4],
    /// `None` is `auto`.
    pub z_index: Option<i32>,
    /// x, y.
    pub overflow: [Overflow; 2],
    pub opacity: f32,
    pub visibility: Visibility,
    pub pointer_events: PointerEvents,
    /// Extra space after each character, in px (`normal` is 0).
    pub letter_spacing: f32,
    pub text_transform: TextTransform,
    /// Horizontal and vertical radius per corner: top-left, top-right, bottom-right,
    /// bottom-left. Percentages are of the border box's width and height.
    pub border_radius: [[Length; 2]; 4],
    /// Custom properties (`--name`), after `var()` substitution. Inherited.
    pub custom: Arc<BTreeMap<String, String>>,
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
            min_width: Length::Auto,
            min_height: Length::Auto,
            max_height: None,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Nowrap,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: Length::Auto,
            justify_content: Align::Normal,
            align_content: Align::Normal,
            align_items: Align::Normal,
            align_self: Align::Auto,
            justify_items: Align::Normal,
            justify_self: Align::Auto,
            row_gap: Length::Px(0.0),
            column_gap: Length::Px(0.0),
            grid_template_columns: Arc::new([]),
            grid_template_rows: Arc::new([]),
            grid_auto_columns: Arc::new([]),
            grid_auto_rows: Arc::new([]),
            grid_auto_flow: AutoFlow::default(),
            grid_row: [GridLine::Auto; 2],
            grid_column: [GridLine::Auto; 2],
            position: Position::Static,
            inset: [Length::Auto; 4],
            z_index: None,
            overflow: [Overflow::Visible; 2],
            opacity: 1.0,
            visibility: Visibility::Visible,
            pointer_events: PointerEvents::Auto,
            letter_spacing: 0.0,
            text_transform: TextTransform::None,
            border_radius: [[Length::Px(0.0); 2]; 4],
            custom: Arc::default(),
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
            Prop::MinWidth => self.min_width = src.min_width,
            Prop::MinHeight => self.min_height = src.min_height,
            Prop::MaxHeight => self.max_height = src.max_height,
            Prop::FlexDirection => self.flex_direction = src.flex_direction,
            Prop::FlexWrap => self.flex_wrap = src.flex_wrap,
            Prop::FlexGrow => self.flex_grow = src.flex_grow,
            Prop::FlexShrink => self.flex_shrink = src.flex_shrink,
            Prop::FlexBasis => self.flex_basis = src.flex_basis,
            Prop::JustifyContent => self.justify_content = src.justify_content,
            Prop::AlignContent => self.align_content = src.align_content,
            Prop::AlignItems => self.align_items = src.align_items,
            Prop::AlignSelf => self.align_self = src.align_self,
            Prop::JustifyItems => self.justify_items = src.justify_items,
            Prop::JustifySelf => self.justify_self = src.justify_self,
            Prop::RowGap => self.row_gap = src.row_gap,
            Prop::ColumnGap => self.column_gap = src.column_gap,
            Prop::GridTemplateColumns => {
                self.grid_template_columns = src.grid_template_columns.clone()
            }
            Prop::GridTemplateRows => self.grid_template_rows = src.grid_template_rows.clone(),
            Prop::GridAutoColumns => self.grid_auto_columns = src.grid_auto_columns.clone(),
            Prop::GridAutoRows => self.grid_auto_rows = src.grid_auto_rows.clone(),
            Prop::GridAutoFlow => self.grid_auto_flow = src.grid_auto_flow,
            Prop::GridRowStart => self.grid_row[0] = src.grid_row[0],
            Prop::GridRowEnd => self.grid_row[1] = src.grid_row[1],
            Prop::GridColumnStart => self.grid_column[0] = src.grid_column[0],
            Prop::GridColumnEnd => self.grid_column[1] = src.grid_column[1],
            Prop::Position => self.position = src.position,
            Prop::Inset(s) => self.inset[s as usize] = src.inset[s as usize],
            Prop::ZIndex => self.z_index = src.z_index,
            Prop::OverflowX => self.overflow[0] = src.overflow[0],
            Prop::OverflowY => self.overflow[1] = src.overflow[1],
            Prop::Opacity => self.opacity = src.opacity,
            Prop::Visibility => self.visibility = src.visibility,
            Prop::PointerEvents => self.pointer_events = src.pointer_events,
            Prop::LetterSpacing => self.letter_spacing = src.letter_spacing,
            Prop::TextTransform => self.text_transform = src.text_transform,
            Prop::BorderRadius(c) => self.border_radius[c as usize] = src.border_radius[c as usize],
            Prop::Custom => {}
        }
    }

    /// Set `prop` from a specified `value`. Props whose value is `currentColor` go into
    /// `current`, resolved once `color` is final. A value that can't be computed (a
    /// `calc()` of the wrong type) leaves the property unset.
    fn set(&mut self, prop: Prop, value: &Value, cx: &Context, current: &mut Vec<Prop>) {
        let font_size = self.font_size;
        let basis = |em| Basis {
            em,
            rem: cx.root_font_size,
            vw: cx.device.width / 100.0,
            vh: cx.device.height / 100.0,
        };
        let parts = |value: &Value, em| -> Option<(f32, f32)> {
            match *value {
                Value::Length(v, Unit::Percent) => Some((0.0, v)),
                Value::Length(v, unit) => match calc::Calc::Dim(v, unit).eval(&basis(em))? {
                    Num::Length { px, .. } => Some((px, 0.0)),
                    _ => None,
                },
                Value::Calc(ref c) => match c.eval(&basis(em))? {
                    Num::Length { px, percent } => Some((px, percent)),
                    Num::Number(0.0) => Some((0.0, 0.0)),
                    Num::Number(_) | Num::Pick { .. } => None,
                },
                _ => None,
            }
        };
        let length = |value: &Value| match value {
            Value::Auto => Some(Length::Auto),
            &Value::Sizing(s) => Some(Length::Content(s)),
            &Value::Length(v, Unit::Percent) => Some(Length::Percent(v)),
            Value::Calc(c) => match c.eval(&basis(font_size))? {
                Num::Pick { max, a, b } => Some(Length::Pick { max, a, b }),
                _ => parts(value, font_size).map(|(px, percent)| Length::from_parts(px, percent)),
            },
            _ => parts(value, font_size).map(|(px, percent)| Length::from_parts(px, percent)),
        };
        match (prop, value) {
            (Prop::Color, Value::CurrentColor) => self.color = cx.parent.color,
            (_, Value::CurrentColor) => current.push(prop),
            (Prop::Display, Value::Display(d)) => self.display = *d,
            (Prop::Color, Value::Color(c)) => self.color = *c,
            (Prop::BackgroundColor, Value::Color(c)) => self.background_color = *c,
            (Prop::BorderColor(s), Value::Color(c)) => self.border_color[s as usize] = *c,
            (Prop::FontFamily, Value::Families(f)) => self.font_family.clone_from(f),
            (Prop::FontSize, _) => {
                // `em` and `%` are of the parent's size.
                let parent = cx.parent.font_size;
                if let Some((px, percent)) = parts(value, parent) {
                    self.font_size = px + percent * parent / 100.0;
                }
            }
            (Prop::FontStyle, Value::FontStyle(s)) => self.font_style = *s,
            (Prop::FontWeight, &Value::Number(w)) => self.font_weight = w.round() as u16,
            (Prop::FontWeight, Value::Bolder) => self.font_weight = bolder(cx.parent.font_weight),
            (Prop::FontWeight, Value::Lighter) => self.font_weight = lighter(cx.parent.font_weight),
            (Prop::LineHeight, Value::Normal) => self.line_height = LineHeight::Normal,
            (Prop::LineHeight, &Value::Number(n)) => self.line_height = LineHeight::Number(n),
            (Prop::LineHeight, _) => {
                if let Some((px, percent)) = parts(value, font_size) {
                    self.line_height = LineHeight::Px(px + font_size * percent / 100.0);
                }
            }
            (Prop::TextAlign, Value::TextAlign(t)) => self.text_align = *t,
            (Prop::WhiteSpace, Value::WhiteSpace(w)) => self.white_space = *w,
            (Prop::Direction, Value::Direction(d)) => self.direction = *d,
            (Prop::BoxSizing, Value::BoxSizing(b)) => self.box_sizing = *b,
            // `none` cannot remove an ancestor's decoration: it only adds none of its own.
            (Prop::TextDecoration, Value::Decoration(d)) => {
                self.text_decoration = cx.parent.text_decoration.union(*d)
            }
            (Prop::Margin(s), _) => {
                if let Some(l) = length(value) {
                    self.margin[s as usize] = l;
                }
            }
            (Prop::Padding(s), _) => {
                if let Some(l) = length(value) {
                    self.padding[s as usize] = l;
                }
            }
            (Prop::BorderWidth(s), _) => {
                if let Some(Length::Px(px)) = length(value) {
                    self.border_width[s as usize] = px.max(0.0);
                }
            }
            (Prop::BorderStyle(s), Value::BorderStyle(b)) => self.border_style[s as usize] = *b,
            (Prop::Width, _) => {
                if let Some(l) = length(value) {
                    self.width = l;
                }
            }
            (Prop::Height, _) => {
                if let Some(l) = length(value) {
                    self.height = l;
                }
            }
            (Prop::MaxWidth, Value::Normal) => self.max_width = None,
            (Prop::MaxWidth, _) => {
                if let Some(l) = length(value) {
                    self.max_width = Some(l);
                }
            }
            (Prop::MaxHeight, Value::Normal) => self.max_height = None,
            (Prop::MaxHeight, _) => {
                if let Some(l) = length(value) {
                    self.max_height = Some(l);
                }
            }
            (
                Prop::MinWidth | Prop::MinHeight | Prop::FlexBasis | Prop::RowGap | Prop::ColumnGap,
                _,
            ) => {
                let l = match value {
                    Value::Normal => Some(Length::Px(0.0)),
                    _ => length(value),
                };
                if let Some(l) = l {
                    *match prop {
                        Prop::MinWidth => &mut self.min_width,
                        Prop::MinHeight => &mut self.min_height,
                        Prop::FlexBasis => &mut self.flex_basis,
                        Prop::RowGap => &mut self.row_gap,
                        _ => &mut self.column_gap,
                    } = l;
                }
            }
            (Prop::FlexDirection, Value::FlexDirection(d)) => self.flex_direction = *d,
            (Prop::FlexWrap, Value::FlexWrap(w)) => self.flex_wrap = *w,
            (Prop::FlexGrow, &Value::Number(n)) => self.flex_grow = n,
            (Prop::FlexShrink, &Value::Number(n)) => self.flex_shrink = n,
            (Prop::JustifyContent, Value::Align(a)) => self.justify_content = *a,
            (Prop::AlignContent, Value::Align(a)) => self.align_content = *a,
            (Prop::AlignItems, Value::Align(a)) => self.align_items = *a,
            (Prop::AlignSelf, Value::Align(a)) => self.align_self = *a,
            (Prop::JustifyItems, Value::Align(a)) => self.justify_items = *a,
            (Prop::JustifySelf, Value::Align(a)) => self.justify_self = *a,
            (Prop::GridTemplateColumns | Prop::GridTemplateRows, Value::Tracks(items)) => {
                let computed: Option<Arc<[_]>> =
                    items.iter().map(|t| t.map(&mut |v| length(v))).collect();
                if let Some(c) = computed {
                    match prop {
                        Prop::GridTemplateColumns => self.grid_template_columns = c,
                        _ => self.grid_template_rows = c,
                    }
                }
            }
            (Prop::GridAutoColumns | Prop::GridAutoRows, Value::AutoTracks(tracks)) => {
                let computed: Option<Arc<[_]>> =
                    tracks.iter().map(|t| t.map(&mut |v| length(v))).collect();
                if let Some(c) = computed {
                    match prop {
                        Prop::GridAutoColumns => self.grid_auto_columns = c,
                        _ => self.grid_auto_rows = c,
                    }
                }
            }
            (Prop::GridAutoFlow, Value::AutoFlow(f)) => self.grid_auto_flow = *f,
            (Prop::GridRowStart, Value::GridLine(l)) => self.grid_row[0] = *l,
            (Prop::GridRowEnd, Value::GridLine(l)) => self.grid_row[1] = *l,
            (Prop::GridColumnStart, Value::GridLine(l)) => self.grid_column[0] = *l,
            (Prop::GridColumnEnd, Value::GridLine(l)) => self.grid_column[1] = *l,
            (Prop::Position, Value::Position(p)) => self.position = *p,
            (Prop::Inset(s), _) => {
                if let Some(l) = length(value) {
                    self.inset[s as usize] = l;
                }
            }
            (Prop::ZIndex, Value::Auto) => self.z_index = None,
            (Prop::ZIndex, &Value::Number(n)) => self.z_index = Some(n as i32),
            (Prop::OverflowX, Value::Overflow(o)) => self.overflow[0] = *o,
            (Prop::OverflowY, Value::Overflow(o)) => self.overflow[1] = *o,
            (Prop::Opacity, &Value::Number(n)) => self.opacity = n,
            (Prop::Visibility, Value::Visibility(v)) => self.visibility = *v,
            (Prop::PointerEvents, Value::PointerEvents(v)) => self.pointer_events = *v,
            (Prop::TextTransform, Value::TextTransform(v)) => self.text_transform = *v,
            (Prop::LetterSpacing, Value::Normal) => self.letter_spacing = 0.0,
            (Prop::LetterSpacing, _) => {
                if let Some(Length::Px(px)) = length(value) {
                    self.letter_spacing = px;
                }
            }
            (Prop::BorderRadius(c), Value::Radius(pair)) => {
                if let (Some(h), Some(v)) = (length(&pair.0), length(&pair.1)) {
                    self.border_radius[c as usize] = [h, v];
                }
            }
            _ => debug_assert!(false, "{prop:?} cannot have value {value:?}"),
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
            Prop::MinWidth => self.min_width.to_string(),
            Prop::MinHeight => self.min_height.to_string(),
            Prop::MaxHeight => self.max_height.map_or("none".into(), |l| l.to_string()),
            Prop::FlexDirection => self.flex_direction.to_string(),
            Prop::FlexWrap => self.flex_wrap.to_string(),
            Prop::FlexGrow => self.flex_grow.to_string(),
            Prop::FlexShrink => self.flex_shrink.to_string(),
            Prop::FlexBasis => self.flex_basis.to_string(),
            Prop::JustifyContent => self.justify_content.to_string(),
            Prop::AlignContent => self.align_content.to_string(),
            Prop::AlignItems => self.align_items.to_string(),
            Prop::AlignSelf => self.align_self.to_string(),
            Prop::JustifyItems => self.justify_items.to_string(),
            Prop::JustifySelf => self.justify_self.to_string(),
            Prop::RowGap => self.row_gap.to_string(),
            Prop::ColumnGap => self.column_gap.to_string(),
            Prop::GridTemplateColumns => grid::join(&self.grid_template_columns),
            Prop::GridTemplateRows => grid::join(&self.grid_template_rows),
            Prop::GridAutoColumns => grid::join(&self.grid_auto_columns),
            Prop::GridAutoRows => grid::join(&self.grid_auto_rows),
            Prop::GridAutoFlow => self.grid_auto_flow.to_string(),
            Prop::GridRowStart => self.grid_row[0].to_string(),
            Prop::GridRowEnd => self.grid_row[1].to_string(),
            Prop::GridColumnStart => self.grid_column[0].to_string(),
            Prop::GridColumnEnd => self.grid_column[1].to_string(),
            Prop::Position => self.position.to_string(),
            Prop::Inset(s) => self.inset[s as usize].to_string(),
            Prop::ZIndex => self.z_index.map_or("auto".into(), |z| z.to_string()),
            Prop::OverflowX => self.overflow[0].to_string(),
            Prop::OverflowY => self.overflow[1].to_string(),
            Prop::Opacity => self.opacity.to_string(),
            Prop::Visibility => self.visibility.to_string(),
            Prop::PointerEvents => self.pointer_events.to_string(),
            Prop::LetterSpacing if self.letter_spacing == 0.0 => "normal".into(),
            Prop::LetterSpacing => px(self.letter_spacing),
            Prop::TextTransform => self.text_transform.to_string(),
            Prop::BorderRadius(c) => match self.border_radius[c as usize] {
                [h, v] if h == v => h.to_string(),
                [h, v] => format!("{h} {v}"),
            },
            Prop::Custom => String::new(),
        }
    }
}

/// What a value is computed against.
struct Context<'a> {
    parent: &'a ComputedStyle,
    initial: &'a ComputedStyle,
    root_font_size: f32,
    device: &'a Device,
}

/// Computed style for every element, indexed by `NodeId` (`None` for other nodes).
/// `author` sheets are in document order; see [`author_sheets`]. `device` decides which
/// `@media` rules apply and what viewport units are.
pub fn compute(
    doc: &Document,
    author: &[Stylesheet],
    device: &Device,
) -> Vec<Option<ComputedStyle>> {
    let initial = ComputedStyle::initial();
    // Keep only active rules, in cascade source order, before walking elements.
    let active: Vec<_> = std::iter::once((&*UA, true))
        .chain(author.iter().map(|s| (s, false)))
        .flat_map(|(sheet, ua)| {
            sheet
                .rules
                .iter()
                .filter(|rule| rule.media.iter().all(|m| m.matches(device)))
                .map(move |rule| (rule, ua))
        })
        .collect();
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
            device,
        };
        let style = cascade(doc, el, &active, &cx, is_root);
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
    active: &[(&Rule, bool)],
    cx: &Context,
    is_root: bool,
) -> ComputedStyle {
    // Every matching declaration, keyed (level, specificity, source order).
    let mut matched: Vec<((u8, u32, usize), &Declaration)> = Vec::new();
    for (order, &(rule, user_agent)) in active.iter().enumerate() {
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
    // `style=""` beats every selector in the author origin.
    let inline = doc
        .attr(el, "style")
        .map(|s| sheet::parse_declarations(&mut Parser::new(s)))
        .unwrap_or_default();
    for d in &inline {
        matched.push(((level(false, d.important), u32::MAX, active.len()), d));
    }
    matched.sort_by_key(|(key, _)| *key); // stable: later declarations in a rule still win

    let custom = custom_properties(&matched, &cx.parent.custom);

    // The winning value per property.
    let mut winners: Vec<(Prop, &Value)> = Vec::new();
    for (_, d) in matched.iter().filter(|(_, d)| d.prop != Prop::Custom) {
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
    style.custom = custom;
    let mut current: Vec<Prop> = SIDES.map(Prop::BorderColor).to_vec();
    for (prop, value) in winners {
        let substituted;
        let value = match value {
            Value::Pending(pending) => {
                substituted = substitute(pending, prop, &style.custom);
                &substituted
            }
            _ => value,
        };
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

/// `pending`'s value for `prop` with variables substituted, or `unset` if that fails:
/// invalid at computed-value time, never the cascade's next-best declaration.
fn substitute(pending: &Pending, prop: Prop, vars: &BTreeMap<String, String>) -> Value {
    let lookup = &mut |name: &str| vars.get(name).cloned();
    vars::substitute(&pending.css, lookup)
        .and_then(|css| properties::parse(&pending.name, &mut Parser::new(&css)).ok())
        .and_then(|values| values.into_iter().find(|(p, _)| *p == prop))
        .map_or(Value::Unset, |(_, v)| v)
}

/// The element's custom properties: its parent's, then its own declarations in cascade
/// order, each with `var()`s substituted. Missing or cyclic references drop the property.
fn custom_properties(
    matched: &[((u8, u32, usize), &Declaration)],
    parent: &Arc<BTreeMap<String, String>>,
) -> Arc<BTreeMap<String, String>> {
    let mut declared: BTreeMap<&str, &str> = BTreeMap::new();
    for (_, d) in matched {
        if let Value::Custom { name, css } = &d.value {
            declared.insert(name, css);
        }
    }
    if declared.is_empty() {
        return parent.clone();
    }
    let mut map = (**parent).clone();
    let mut done = HashMap::new();
    for &name in declared.keys() {
        match resolve_custom(name, &declared, parent, &mut done, &mut Vec::new()) {
            Some(value) => map.insert(name.to_string(), value),
            None => map.remove(name),
        };
    }
    Arc::new(map)
}

fn resolve_custom(
    name: &str,
    declared: &BTreeMap<&str, &str>,
    parent: &BTreeMap<String, String>,
    done: &mut HashMap<String, Option<String>>,
    stack: &mut Vec<String>,
) -> Option<String> {
    let Some(&css) = declared.get(name) else {
        return parent.get(name).cloned();
    };
    if let Some(value) = done.get(name) {
        return value.clone();
    }
    // TODO(spec): a cycle should invalidate its members even where a fallback is given.
    if stack.iter().any(|s| s == name) {
        return None;
    }
    stack.push(name.to_string());
    let value = match css.to_ascii_lowercase().as_str() {
        "initial" => None,
        "inherit" | "unset" => parent.get(name).cloned(),
        _ => vars::substitute(css, &mut |n| {
            resolve_custom(n, declared, parent, done, stack)
        }),
    };
    stack.pop();
    done.insert(name.to_string(), value.clone());
    value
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
    doc.descendants(DOCUMENT)
        .filter_map(|el| {
            let sheet = match doc.tag(el)? {
                "style" => Stylesheet::parse(&doc.text_content(el)),
                "link" => {
                    let rel = doc.attr(el, "rel")?.to_ascii_lowercase();
                    let rel: Vec<&str> = rel.split_ascii_whitespace().collect();
                    if !rel.contains(&"stylesheet") || rel.contains(&"alternate") {
                        return None;
                    }
                    Stylesheet::parse(&load(doc.attr(el, "href")?)?)
                }
                _ => return None,
            };
            Some(match doc.attr(el, "media") {
                Some(media) => sheet.with_media(MediaList::parse_str(media)),
                None => sheet,
            })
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
        for (name, value) in style.custom.iter() {
            if parent.is_none_or(|p| p.custom.get(name) != Some(value)) {
                out += &format!("| {pad}  {name}: {value}\n");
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
            Length::Calc { px: v, percent } => write!(f, "calc({percent}% + {})", px(v)),
            Length::Auto => f.write_str("auto"),
            Length::Content(s) => s.fmt(f),
            Length::Pick { max, a, b } => {
                let term = |(v, p): (f32, f32)| format!("calc({p}% + {})", px(v));
                let name = if max { "max" } else { "min" };
                write!(f, "{name}({}, {})", term(a), term(b))
            }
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
    use super::Length;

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
        let styles = super::compute(&doc, &[], &super::Device::default());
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

    /// The computed style of the element with id `t` in `html`, `width` px wide.
    fn style_at(html: &str, width: f32) -> super::ComputedStyle {
        let doc = dom::parse(html);
        let sheets = super::author_sheets(&doc, |_| None);
        let device = super::Device {
            width,
            height: 600.0,
        };
        let styles = super::compute(&doc, &sheets, &device);
        let t = doc
            .descendants(dom::DOCUMENT)
            .find(|&n| doc.attr(n, "id") == Some("t"));
        styles[t.expect("an element with id t")].clone().unwrap()
    }

    fn style(html: &str) -> super::ComputedStyle {
        style_at(html, 800.0)
    }

    fn rgb(r: u8, g: u8, b: u8) -> super::Rgba {
        super::Rgba { r, g, b, a: 255 }
    }

    #[test]
    fn box_sizing_reset_with_pseudo_elements_applies() {
        let s = style("<style>*, :before, ::after { box-sizing: border-box }</style><p id=t>");
        assert!(matches!(s.box_sizing, super::BoxSizing::BorderBox));
    }

    #[test]
    fn var_substitutes_custom_properties() {
        let page = |css: &str| {
            format!("<style>:root {{ --c: rgb(1, 2, 3); --m: 1px 2px }} {css}</style><p id=t>")
        };
        assert_eq!(style(&page("p { color: var(--c) }")).color, rgb(1, 2, 3));
        assert_eq!(
            style(&page("p { color: var(--c) !important } p { color: red }")).color,
            rgb(1, 2, 3)
        );
        // Fallbacks, including nested ones.
        assert_eq!(
            style(&page("p { color: var(--x, rgb(4, 5, 6)) }")).color,
            rgb(4, 5, 6)
        );
        assert_eq!(
            style(&page("p { color: var(--x, var(--c)) }")).color,
            rgb(1, 2, 3)
        );
        // Shorthands re-expand after substitution.
        let m = style(&page("p { margin: var(--m) }")).margin;
        assert_eq!(
            (m[0], m[1], m[2], m[3]),
            (
                Length::Px(1.0),
                Length::Px(2.0),
                Length::Px(1.0),
                Length::Px(2.0)
            )
        );
        // Variables can hold parts of values, and em resolves against the element.
        let size = style(&page("p { --s: 2; font-size: calc(var(--s) * 1em) }")).font_size;
        assert_eq!(size, 32.0);
        // Names are case-sensitive.
        assert_eq!(
            style(&page("p { --C: red; color: var(--c) }")).color,
            rgb(1, 2, 3)
        );
    }

    #[test]
    fn invalid_var_is_unset_not_the_previous_declaration() {
        let s = style(
            "<style>body { color: rgb(9, 9, 9) } p { color: red; color: var(--missing) } p { border: 1px solid; border-color: var(--missing) }</style><p id=t>",
        );
        // `unset` for color (inherited) is the parent's colour, not the earlier `red`.
        assert_eq!(s.color, rgb(9, 9, 9));
        // `unset` for border-color is currentColor.
        assert_eq!(s.border_color[0], rgb(9, 9, 9));
        // Invalid lengths are unset too: margin back to 0, not 5px.
        let s = style("<style>p { margin-top: 5px; margin-top: var(--nope) }</style><p id=t>");
        assert_eq!(s.margin[0], Length::Px(0.0));
    }

    #[test]
    fn custom_properties_inherit_and_cycles_are_invalid() {
        let s = style("<style>div { --a: 1px } p { --b: var(--a) }</style><div><p id=t></p></div>");
        assert_eq!(
            s.custom.get("--a").map(String::as_str),
            Some("1px"),
            "inherited"
        );
        assert_eq!(s.custom.get("--b").map(String::as_str), Some("1px"));
        let s = style(
            "<style>div { --a: 1px } p { --a: initial; --b: inherit }</style><div><p id=t></p></div>",
        );
        assert_eq!(s.custom.get("--a"), None);
        let cyc = "<style>p { --a: var(--b); --b: var(--a); --self: var(--self); color: var(--a, rgb(0, 9, 0)) }</style><p id=t>";
        let s = style(cyc);
        assert!(
            s.custom.get("--a").is_none()
                && s.custom.get("--b").is_none()
                && s.custom.get("--self").is_none()
        );
        assert_eq!(s.color, rgb(0, 9, 0), "a cyclic variable uses its fallback");
    }

    #[test]
    fn media_queries_follow_the_device() {
        let html = "<style>p { color: rgb(1, 1, 1) } @media (max-width: 600px) { p { color: rgb(2, 2, 2) } } @media print { p { color: red } }</style><style media='(min-width: 1000px)'>p { color: rgb(3, 3, 3) }</style><p id=t>";
        assert_eq!(style_at(html, 500.0).color, rgb(2, 2, 2));
        assert_eq!(style_at(html, 800.0).color, rgb(1, 1, 1));
        assert_eq!(style_at(html, 1200.0).color, rgb(3, 3, 3));
    }

    #[test]
    fn calc_and_viewport_units_compute() {
        let s = style(
            "<p id=t style='width: calc(100% - 20px); height: 10vh; margin-left: 10vw; padding-top: clamp(1rem, 5vw, 3rem)'>",
        );
        assert_eq!(
            s.width,
            Length::Calc {
                px: -20.0,
                percent: 100.0
            }
        );
        assert_eq!(s.height, Length::Px(60.0));
        assert_eq!(s.margin[3], Length::Px(80.0));
        assert_eq!(s.padding[0], Length::Px(40.0));
        assert_eq!(
            style("<p id=t style='font-size: calc(50% + 2px)'>").font_size,
            10.0
        );
        // A calc() of the wrong type is invalid at computed-value time: unset.
        assert_eq!(
            style("<p id=t style='width: calc(1px * 2px)'>").width,
            Length::Auto
        );
    }

    #[test]
    fn flex_shorthand_expands() {
        let flex = |v: &str| {
            let s = style(&format!("<p id=t style='font-size: 10px; flex: {v}'>"));
            (s.flex_grow, s.flex_shrink, s.flex_basis)
        };
        assert_eq!(flex("1"), (1.0, 1.0, Length::Percent(0.0)));
        assert_eq!(flex("none"), (0.0, 0.0, Length::Auto));
        assert_eq!(flex("auto"), (1.0, 1.0, Length::Auto));
        assert_eq!(flex("18rem"), (1.0, 1.0, Length::Px(288.0)));
        assert_eq!(flex("999 34em"), (999.0, 1.0, Length::Px(340.0)));
        assert_eq!(flex("2 3 10%"), (2.0, 3.0, Length::Percent(10.0)));
        assert_eq!(flex("0"), (0.0, 1.0, Length::Percent(0.0)));
        assert_eq!(flex("initial"), (0.0, 1.0, Length::Auto));
        let s = style("<p id=t style='flex-flow: column wrap; gap: 1px 2px; place-items: center'>");
        assert_eq!(
            (s.flex_direction, s.flex_wrap),
            (super::FlexDirection::Column, super::FlexWrap::Wrap)
        );
        assert_eq!(
            (s.row_gap, s.column_gap),
            (Length::Px(1.0), Length::Px(2.0))
        );
        assert_eq!(
            (s.align_items, s.justify_items),
            (super::Align::Center, super::Align::Center)
        );
    }

    #[test]
    fn grid_tracks_and_placement_parse() {
        let s = style(
            "<p id=t style='font-size: 10px; grid-template-columns: [a] 1fr repeat(2, minmax(0, 1fr)) repeat(auto-fit, minmax(22em, 1fr)) fit-content(50%) [b]; grid-area: span 2 / 1; grid-auto-rows: 4em auto'>",
        );
        let cols = super::grid::join(&s.grid_template_columns);
        assert_eq!(
            cols,
            "1fr repeat(2, minmax(0px, 1fr)) repeat(auto-fit, minmax(220px, 1fr)) fit-content(50%)"
        );
        assert_eq!(super::grid::join(&s.grid_auto_rows), "40px auto");
        use super::GridLine::*;
        assert_eq!(
            (s.grid_row, s.grid_column),
            ([Span(2), Auto], [Line(1), Auto])
        );
        let s = style("<p id=t style='grid-column: 1 / -1; grid-row: span 3'>");
        assert_eq!(
            (s.grid_column, s.grid_row),
            ([Line(1), Line(-1)], [Span(3), Auto])
        );
        // Invalid values are dropped: the earlier declaration stays.
        let s = style(
            "<p id=t style='grid-template-columns: 1fr; grid-template-columns: minmax(1fr, 2px); grid-column: 0'>",
        );
        assert_eq!(super::grid::join(&s.grid_template_columns), "1fr");
        assert_eq!(s.grid_column, [Auto, Auto]);
    }

    #[test]
    fn positioning_and_effects_parse() {
        let s = style(
            "<p id=t style='position: absolute; inset: 1px auto 10%; z-index: -2; overflow: hidden auto; opacity: 150%; border-radius: 1px 2px / 3px; visibility: hidden'>",
        );
        assert_eq!(s.position, super::Position::Absolute);
        assert_eq!(
            s.inset,
            [
                Length::Px(1.0),
                Length::Auto,
                Length::Percent(10.0),
                Length::Auto
            ]
        );
        assert_eq!((s.z_index, s.opacity), (Some(-2), 1.0));
        assert_eq!(s.overflow, [super::Overflow::Hidden, super::Overflow::Auto]);
        let (a, b, c) = (Length::Px(1.0), Length::Px(2.0), Length::Px(3.0));
        assert_eq!(s.border_radius, [[a, c], [b, c], [a, c], [b, c]]);
        // visibility is inherited; z-index is not.
        let s = style("<div style='visibility: hidden; z-index: 3; position: relative'><p id=t>");
        assert_eq!((s.visibility, s.z_index), (super::Visibility::Hidden, None));
        let s = style(
            "<div style='pointer-events: none; font-size: 10px; letter-spacing: .1em; text-transform: uppercase'><p id=t>",
        );
        assert_eq!(
            (s.letter_spacing, s.text_transform),
            (1.0, super::TextTransform::Uppercase)
        );
        assert_eq!(s.pointer_events, super::PointerEvents::None);
    }
}
