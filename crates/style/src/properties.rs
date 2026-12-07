//! Properties and their specified values: parsing a declaration into longhands.
//! The equivalent of Blink's `css/properties/` + `CSSPropertyParser`.

use std::sync::Arc;

use cssparser::{ParseError, Parser, Token};
use cssparser_color::{Color as CssColor, hsl_to_rgb, hwb_to_rgb};

use crate::calc::{Calc, is_math_function};
use crate::grid::{self, AutoFlow, GridLine, Track, TrackItem};
use crate::vars;

type Result<T> = std::result::Result<T, ParseError<()>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

pub const SIDES: [Side; 4] = [Side::Top, Side::Right, Side::Bottom, Side::Left];
pub const SIDE_NAMES: [&str; 4] = ["top", "right", "bottom", "left"];

/// Box corners, clockwise from the top left, as `border-radius` lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomRight,
    BottomLeft,
}

pub const CORNERS: [Corner; 4] = [
    Corner::TopLeft,
    Corner::TopRight,
    Corner::BottomRight,
    Corner::BottomLeft,
];
const CORNER_NAMES: [&str; 4] = ["top-left", "top-right", "bottom-right", "bottom-left"];

/// A longhand property. Shorthands expand into these at parse time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prop {
    Display,
    Color,
    BackgroundColor,
    FontFamily,
    FontSize,
    FontStyle,
    FontWeight,
    LineHeight,
    TextAlign,
    WhiteSpace,
    Direction,
    BoxSizing,
    TextDecoration,
    Margin(Side),
    Padding(Side),
    BorderWidth(Side),
    BorderStyle(Side),
    BorderColor(Side),
    Width,
    Height,
    MaxWidth,
    MinWidth,
    MinHeight,
    MaxHeight,
    FlexDirection,
    FlexWrap,
    FlexGrow,
    FlexShrink,
    FlexBasis,
    JustifyContent,
    AlignContent,
    AlignItems,
    AlignSelf,
    JustifyItems,
    JustifySelf,
    RowGap,
    ColumnGap,
    GridTemplateColumns,
    GridTemplateRows,
    GridAutoColumns,
    GridAutoRows,
    GridAutoFlow,
    GridRowStart,
    GridRowEnd,
    GridColumnStart,
    GridColumnEnd,
    Position,
    Inset(Side),
    ZIndex,
    OverflowX,
    OverflowY,
    Opacity,
    Visibility,
    PointerEvents,
    LetterSpacing,
    TextTransform,
    BorderRadius(Corner),
    /// A custom property (`--name`): its name and value are in [`Value::Custom`].
    Custom,
}

/// Inherited properties: an element starts with its parent's values for these.
pub const INHERITED: [Prop; 14] = [
    Prop::Visibility,
    Prop::PointerEvents,
    Prop::LetterSpacing,
    Prop::TextTransform,
    Prop::Color,
    Prop::FontFamily,
    Prop::FontSize,
    Prop::FontStyle,
    Prop::FontWeight,
    Prop::LineHeight,
    Prop::TextAlign,
    Prop::WhiteSpace,
    Prop::Direction,
    // Not inherited in CSS, but decorations propagate to all descendant text: same effect.
    Prop::TextDecoration,
];

impl Prop {
    pub fn inherited(self) -> bool {
        INHERITED.contains(&self)
    }

    /// Every longhand, in a fixed order.
    pub fn all() -> Vec<Prop> {
        let mut all = vec![
            Prop::Display,
            Prop::Color,
            Prop::BackgroundColor,
            Prop::FontFamily,
            Prop::FontSize,
            Prop::FontStyle,
            Prop::FontWeight,
            Prop::LineHeight,
            Prop::TextAlign,
            Prop::WhiteSpace,
            Prop::Direction,
            Prop::BoxSizing,
            Prop::TextDecoration,
        ];
        for s in SIDES {
            all.extend([
                Prop::Margin(s),
                Prop::Padding(s),
                Prop::BorderWidth(s),
                Prop::BorderStyle(s),
                Prop::BorderColor(s),
            ]);
        }
        all.extend([
            Prop::Width,
            Prop::Height,
            Prop::MaxWidth,
            Prop::MinWidth,
            Prop::MinHeight,
            Prop::MaxHeight,
            Prop::FlexDirection,
            Prop::FlexWrap,
            Prop::FlexGrow,
            Prop::FlexShrink,
            Prop::FlexBasis,
            Prop::JustifyContent,
            Prop::AlignContent,
            Prop::AlignItems,
            Prop::AlignSelf,
            Prop::JustifyItems,
            Prop::JustifySelf,
            Prop::RowGap,
            Prop::ColumnGap,
            Prop::GridTemplateColumns,
            Prop::GridTemplateRows,
            Prop::GridAutoColumns,
            Prop::GridAutoRows,
            Prop::GridAutoFlow,
            Prop::GridRowStart,
            Prop::GridRowEnd,
            Prop::GridColumnStart,
            Prop::GridColumnEnd,
            Prop::Position,
            Prop::ZIndex,
            Prop::OverflowX,
            Prop::OverflowY,
            Prop::Opacity,
            Prop::Visibility,
            Prop::PointerEvents,
            Prop::LetterSpacing,
            Prop::TextTransform,
        ]);
        all.extend(SIDES.map(Prop::Inset));
        all.extend(CORNERS.map(Prop::BorderRadius));
        all
    }

    pub fn name(self) -> String {
        let side = |s: Side| SIDE_NAMES[s as usize];
        match self {
            Prop::Display => "display".into(),
            Prop::Color => "color".into(),
            Prop::BackgroundColor => "background-color".into(),
            Prop::FontFamily => "font-family".into(),
            Prop::FontSize => "font-size".into(),
            Prop::FontStyle => "font-style".into(),
            Prop::FontWeight => "font-weight".into(),
            Prop::LineHeight => "line-height".into(),
            Prop::TextAlign => "text-align".into(),
            Prop::WhiteSpace => "white-space".into(),
            Prop::Direction => "direction".into(),
            Prop::BoxSizing => "box-sizing".into(),
            Prop::TextDecoration => "text-decoration-line".into(),
            Prop::Margin(s) => format!("margin-{}", side(s)),
            Prop::Padding(s) => format!("padding-{}", side(s)),
            Prop::BorderWidth(s) => format!("border-{}-width", side(s)),
            Prop::BorderStyle(s) => format!("border-{}-style", side(s)),
            Prop::BorderColor(s) => format!("border-{}-color", side(s)),
            Prop::Width => "width".into(),
            Prop::Height => "height".into(),
            Prop::MaxWidth => "max-width".into(),
            Prop::MinWidth => "min-width".into(),
            Prop::MinHeight => "min-height".into(),
            Prop::MaxHeight => "max-height".into(),
            Prop::FlexDirection => "flex-direction".into(),
            Prop::FlexWrap => "flex-wrap".into(),
            Prop::FlexGrow => "flex-grow".into(),
            Prop::FlexShrink => "flex-shrink".into(),
            Prop::FlexBasis => "flex-basis".into(),
            Prop::JustifyContent => "justify-content".into(),
            Prop::AlignContent => "align-content".into(),
            Prop::AlignItems => "align-items".into(),
            Prop::AlignSelf => "align-self".into(),
            Prop::JustifyItems => "justify-items".into(),
            Prop::JustifySelf => "justify-self".into(),
            Prop::RowGap => "row-gap".into(),
            Prop::ColumnGap => "column-gap".into(),
            Prop::GridTemplateColumns => "grid-template-columns".into(),
            Prop::GridTemplateRows => "grid-template-rows".into(),
            Prop::GridAutoColumns => "grid-auto-columns".into(),
            Prop::GridAutoRows => "grid-auto-rows".into(),
            Prop::GridAutoFlow => "grid-auto-flow".into(),
            Prop::GridRowStart => "grid-row-start".into(),
            Prop::GridRowEnd => "grid-row-end".into(),
            Prop::GridColumnStart => "grid-column-start".into(),
            Prop::GridColumnEnd => "grid-column-end".into(),
            Prop::Position => "position".into(),
            Prop::Inset(s) => side(s).into(),
            Prop::ZIndex => "z-index".into(),
            Prop::OverflowX => "overflow-x".into(),
            Prop::OverflowY => "overflow-y".into(),
            Prop::Opacity => "opacity".into(),
            Prop::Visibility => "visibility".into(),
            Prop::PointerEvents => "pointer-events".into(),
            Prop::LetterSpacing => "letter-spacing".into(),
            Prop::TextTransform => "text-transform".into(),
            Prop::BorderRadius(c) => format!("border-{}-radius", CORNER_NAMES[c as usize]),
            Prop::Custom => "--*".into(),
        }
    }
}

/// Keyword enums share one table each for parsing and printing.
macro_rules! keywords {
    ($name:ident, $table:ident { $($kw:literal => $variant:ident),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($variant),+ }
        pub const $table: &[(&str, $name)] = &[$(($kw, $name::$variant)),+];
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                let (kw, _) = $table.iter().find(|(_, v)| v == self).expect("in table");
                f.write_str(kw)
            }
        }
    };
}

keywords!(Display, DISPLAY {
    "none" => None, "inline" => Inline, "block" => Block, "inline-block" => InlineBlock,
    "list-item" => ListItem, "flex" => Flex, "inline-flex" => InlineFlex, "grid" => Grid,
    "inline-grid" => InlineGrid, "contents" => Contents, "table" => Table,
    "inline-table" => InlineTable, "table-row-group" => TableRowGroup,
    "table-header-group" => TableHeaderGroup, "table-footer-group" => TableFooterGroup,
    "table-row" => TableRow, "table-cell" => TableCell, "table-column-group" => TableColumnGroup,
    "table-column" => TableColumn, "table-caption" => TableCaption,
});
keywords!(FontStyle, FONT_STYLE { "normal" => Normal, "italic" => Italic, "oblique" => Oblique });
keywords!(BorderStyle, BORDER_STYLE {
    "none" => None, "hidden" => Hidden, "solid" => Solid, "dashed" => Dashed, "dotted" => Dotted,
    "double" => Double, "groove" => Groove, "ridge" => Ridge, "inset" => Inset, "outset" => Outset,
});
keywords!(TextAlign, TEXT_ALIGN {
    "start" => Start, "end" => End, "left" => Left, "right" => Right, "center" => Center,
    "justify" => Justify,
});
keywords!(Direction, DIRECTION { "ltr" => Ltr, "rtl" => Rtl });
keywords!(WhiteSpace, WHITE_SPACE {
    "normal" => Normal, "nowrap" => Nowrap, "pre" => Pre, "pre-wrap" => PreWrap,
    "pre-line" => PreLine, "break-spaces" => BreakSpaces,
});
keywords!(BoxSizing, BOX_SIZING { "content-box" => ContentBox, "border-box" => BorderBox });
keywords!(Position, POSITION {
    "static" => Static, "relative" => Relative, "absolute" => Absolute, "fixed" => Fixed,
    "sticky" => Sticky,
});
keywords!(Overflow, OVERFLOW {
    "visible" => Visible, "hidden" => Hidden, "clip" => Clip, "scroll" => Scroll,
    "auto" => Auto, "overlay" => Overlay,
});
keywords!(Visibility, VISIBILITY { "visible" => Visible, "hidden" => Hidden, "collapse" => Collapse });
// TODO(spec): the SVG values (`visiblePainted`, `fill`, ...) are treated as `auto`.
keywords!(PointerEvents, POINTER_EVENTS { "auto" => Auto, "none" => None });
// TODO(spec): `full-width`, `full-size-kana`.
keywords!(TextTransform, TEXT_TRANSFORM {
    "none" => None, "uppercase" => Uppercase, "lowercase" => Lowercase, "capitalize" => Capitalize,
});
keywords!(Sizing, SIZING {
    "min-content" => MinContent, "max-content" => MaxContent, "fit-content" => FitContent,
});
keywords!(FlexDirection, FLEX_DIRECTION {
    "row" => Row, "row-reverse" => RowReverse, "column" => Column,
    "column-reverse" => ColumnReverse,
});
keywords!(FlexWrap, FLEX_WRAP { "nowrap" => Nowrap, "wrap" => Wrap, "wrap-reverse" => WrapReverse });
// One keyword set for every alignment property; layout ignores those that don't apply.
// TODO(spec): reject keywords a property doesn't take (`space-between` in `align-items`).
keywords!(Align, ALIGN {
    "normal" => Normal, "auto" => Auto, "start" => Start, "end" => End,
    "flex-start" => FlexStart, "flex-end" => FlexEnd, "self-start" => SelfStart,
    "self-end" => SelfEnd, "center" => Center, "stretch" => Stretch, "baseline" => Baseline,
    "space-between" => SpaceBetween, "space-around" => SpaceAround,
    "space-evenly" => SpaceEvenly, "left" => Left, "right" => Right,
});

/// `text-decoration-line`, as propagated: an element's own lines plus its ancestors'.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Decorations {
    pub underline: bool,
    pub overline: bool,
    pub line_through: bool,
}

impl Decorations {
    pub fn union(self, other: Decorations) -> Decorations {
        Decorations {
            underline: self.underline || other.underline,
            overline: self.overline || other.overline,
            line_through: self.line_through || other.line_through,
        }
    }
}

impl std::fmt::Display for Decorations {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let lines = [
            (self.underline, "underline"),
            (self.overline, "overline"),
            (self.line_through, "line-through"),
        ];
        let names: Vec<&str> = lines
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, n)| *n)
            .collect();
        f.write_str(if names.is_empty() { "none" } else { "" })?;
        f.write_str(&names.join(" "))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unit {
    Px,
    Em,
    Rem,
    Percent,
    Vw,
    Vh,
}

/// A specified value, as written in the stylesheet (after shorthand expansion).
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Display(Display),
    FontStyle(FontStyle),
    BorderStyle(BorderStyle),
    TextAlign(TextAlign),
    WhiteSpace(WhiteSpace),
    Direction(Direction),
    BoxSizing(BoxSizing),
    Sizing(Sizing),
    Position(Position),
    Overflow(Overflow),
    Visibility(Visibility),
    PointerEvents(PointerEvents),
    TextTransform(TextTransform),
    /// A corner's horizontal and vertical radius.
    Radius(Arc<(Value, Value)>),
    FlexDirection(FlexDirection),
    FlexWrap(FlexWrap),
    Align(Align),
    AutoFlow(AutoFlow),
    GridLine(GridLine),
    Tracks(Arc<[TrackItem<Value>]>),
    AutoTracks(Arc<[Track<Value>]>),
    Decoration(Decorations),
    Color(Rgba),
    CurrentColor,
    Length(f32, Unit),
    Number(f32),
    Families(Vec<String>),
    Auto,
    /// `normal` (line-height) or `none` (max-width).
    Normal,
    Bolder,
    Lighter,
    Inherit,
    Initial,
    Unset,
    /// `calc()`, `min()`, `max()` or `clamp()`, evaluated during the cascade.
    Calc(Arc<Calc>),
    /// A value using `var()`: parsed during the cascade, once variables are known.
    Pending(Arc<Pending>),
    /// A custom property declaration, `--name: css`.
    Custom {
        name: Arc<str>,
        css: Arc<str>,
    },
}

/// A declaration's text that uses `var()`, for each longhand it sets.
#[derive(Debug, PartialEq)]
pub struct Pending {
    /// The property as written: a shorthand is re-expanded after substitution.
    pub name: String,
    pub css: String,
}

/// Parse the value of property `name` into longhand declarations.
pub fn parse(name: &str, input: &mut Parser) -> Result<Vec<(Prop, Value)>> {
    // Custom property names are case-sensitive, and their values any tokens at all.
    if name.starts_with("--") {
        let css = vars::raw(input);
        return Ok(vec![(
            Prop::Custom,
            Value::Custom {
                name: name.into(),
                css: css.into(),
            },
        )]);
    }
    let name = name.to_ascii_lowercase();
    let props = longhands(&name).ok_or(ParseError::custom(()))?;

    let state = input.state();
    if vars::contains_var(input) {
        input.reset(&state);
        let pending = Arc::new(Pending {
            name,
            css: vars::raw(input),
        });
        return Ok(props
            .into_iter()
            .map(|p| (p, Value::Pending(pending.clone())))
            .collect());
    }
    input.reset(&state);

    let css_wide = input.try_parse(|i| {
        let value = match_ident(
            i,
            &[
                ("inherit", Value::Inherit),
                ("initial", Value::Initial),
                ("unset", Value::Unset),
            ],
        )?;
        i.expect_exhausted()?;
        Ok::<_, ParseError<()>>(value)
    });
    if let Ok(value) = css_wide {
        return Ok(props.into_iter().map(|p| (p, value.clone())).collect());
    }

    let values = match name.as_str() {
        "margin" | "padding" | "border-width" | "border-style" | "border-color" | "inset" => {
            four_sides(input, &props)?
        }
        "overflow" => {
            let x = value(Prop::OverflowX, input)?;
            let y = input
                .try_parse(|i| value(Prop::OverflowY, i))
                .unwrap_or(x.clone());
            vec![(Prop::OverflowX, x), (Prop::OverflowY, y)]
        }
        "border-radius" => radii(input)?,
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
            border(input, &props)?
        }
        "background" => vec![(Prop::BackgroundColor, value(Prop::BackgroundColor, input)?)],
        "font" => font(input)?,
        "text-decoration" => vec![(Prop::TextDecoration, decoration(input, true)?)],
        "flex" => flex(input)?,
        "flex-flow" => {
            let found = any_order(input, &props);
            if found.iter().all(Option::is_none) {
                return Err(ParseError::custom(()));
            }
            let initial = [
                Value::FlexDirection(FlexDirection::Row),
                Value::FlexWrap(FlexWrap::Nowrap),
            ];
            props
                .iter()
                .zip(found)
                .zip(initial)
                .map(|((&p, v), i)| (p, v.unwrap_or(i)))
                .collect()
        }
        "gap" | "grid-gap" | "place-items" | "place-content" | "place-self" => {
            let first = value(props[0], input)?;
            let second = input
                .try_parse(|i| value(props[1], i))
                .unwrap_or(first.clone());
            vec![(props[0], first), (props[1], second)]
        }
        "grid-row" | "grid-column" | "grid-area" => grid_lines(input, &props)?,
        _ => vec![(props[0], value(props[0], input)?)],
    };
    input.expect_exhausted()?;
    Ok(values)
}

/// The longhands a property name sets, or `None` if unsupported.
fn longhands(name: &str) -> Option<Vec<Prop>> {
    let sides = |f: fn(Side) -> Prop| SIDES.map(f).to_vec();
    let side_of = |prefix: &str| -> Option<Side> {
        let rest = name.strip_prefix(prefix)?;
        let suffix = rest.split('-').next()?;
        SIDE_NAMES
            .iter()
            .position(|&s| s == suffix)
            .map(|i| SIDES[i])
    };
    Some(match name {
        "display" => vec![Prop::Display],
        "color" => vec![Prop::Color],
        "background-color" | "background" => vec![Prop::BackgroundColor],
        "font-family" => vec![Prop::FontFamily],
        "font-size" => vec![Prop::FontSize],
        "font-style" => vec![Prop::FontStyle],
        "font-weight" => vec![Prop::FontWeight],
        "line-height" => vec![Prop::LineHeight],
        "text-align" => vec![Prop::TextAlign],
        "white-space" => vec![Prop::WhiteSpace],
        "direction" => vec![Prop::Direction],
        "box-sizing" => vec![Prop::BoxSizing],
        "text-decoration" | "text-decoration-line" => vec![Prop::TextDecoration],
        "font" => vec![
            Prop::FontStyle,
            Prop::FontWeight,
            Prop::FontSize,
            Prop::LineHeight,
            Prop::FontFamily,
        ],
        "width" => vec![Prop::Width],
        "height" => vec![Prop::Height],
        "max-width" => vec![Prop::MaxWidth],
        "min-width" => vec![Prop::MinWidth],
        "min-height" => vec![Prop::MinHeight],
        "max-height" => vec![Prop::MaxHeight],
        "position" => vec![Prop::Position],
        "top" | "right" | "bottom" | "left" => {
            vec![Prop::Inset(
                SIDES[SIDE_NAMES.iter().position(|&s| s == name)?],
            )]
        }
        "inset" => sides(Prop::Inset),
        "z-index" => vec![Prop::ZIndex],
        "overflow-x" => vec![Prop::OverflowX],
        "overflow-y" => vec![Prop::OverflowY],
        "overflow" => vec![Prop::OverflowX, Prop::OverflowY],
        "opacity" => vec![Prop::Opacity],
        "visibility" => vec![Prop::Visibility],
        "pointer-events" => vec![Prop::PointerEvents],
        "letter-spacing" => vec![Prop::LetterSpacing],
        "text-transform" => vec![Prop::TextTransform],
        "border-radius" => CORNERS.map(Prop::BorderRadius).to_vec(),
        _ if name.starts_with("border-") && name.ends_with("-radius") => {
            let corner = &name["border-".len()..name.len() - "-radius".len()];
            let i = CORNER_NAMES.iter().position(|&c| c == corner)?;
            vec![Prop::BorderRadius(CORNERS[i])]
        }
        "flex-direction" => vec![Prop::FlexDirection],
        "flex-wrap" => vec![Prop::FlexWrap],
        "flex-grow" => vec![Prop::FlexGrow],
        "flex-shrink" => vec![Prop::FlexShrink],
        "flex-basis" => vec![Prop::FlexBasis],
        "flex" => vec![Prop::FlexGrow, Prop::FlexShrink, Prop::FlexBasis],
        "flex-flow" => vec![Prop::FlexDirection, Prop::FlexWrap],
        "justify-content" => vec![Prop::JustifyContent],
        "align-content" => vec![Prop::AlignContent],
        "align-items" => vec![Prop::AlignItems],
        "align-self" => vec![Prop::AlignSelf],
        "justify-items" => vec![Prop::JustifyItems],
        "justify-self" => vec![Prop::JustifySelf],
        "place-content" => vec![Prop::AlignContent, Prop::JustifyContent],
        "place-items" => vec![Prop::AlignItems, Prop::JustifyItems],
        "place-self" => vec![Prop::AlignSelf, Prop::JustifySelf],
        "row-gap" | "grid-row-gap" => vec![Prop::RowGap],
        "column-gap" | "grid-column-gap" => vec![Prop::ColumnGap],
        "gap" | "grid-gap" => vec![Prop::RowGap, Prop::ColumnGap],
        "grid-template-columns" => vec![Prop::GridTemplateColumns],
        "grid-template-rows" => vec![Prop::GridTemplateRows],
        "grid-auto-columns" => vec![Prop::GridAutoColumns],
        "grid-auto-rows" => vec![Prop::GridAutoRows],
        "grid-auto-flow" => vec![Prop::GridAutoFlow],
        "grid-row-start" => vec![Prop::GridRowStart],
        "grid-row-end" => vec![Prop::GridRowEnd],
        "grid-column-start" => vec![Prop::GridColumnStart],
        "grid-column-end" => vec![Prop::GridColumnEnd],
        "grid-row" => vec![Prop::GridRowStart, Prop::GridRowEnd],
        "grid-column" => vec![Prop::GridColumnStart, Prop::GridColumnEnd],
        "grid-area" => vec![
            Prop::GridRowStart,
            Prop::GridColumnStart,
            Prop::GridRowEnd,
            Prop::GridColumnEnd,
        ],
        "margin" => sides(Prop::Margin),
        "padding" => sides(Prop::Padding),
        "border-width" => sides(Prop::BorderWidth),
        "border-style" => sides(Prop::BorderStyle),
        "border-color" => sides(Prop::BorderColor),
        "border" => [
            sides(Prop::BorderWidth),
            sides(Prop::BorderStyle),
            sides(Prop::BorderColor),
        ]
        .concat(),
        _ if name.starts_with("margin-") => vec![Prop::Margin(side_of("margin-")?)],
        _ if name.starts_with("padding-") => vec![Prop::Padding(side_of("padding-")?)],
        _ if name.starts_with("border-") => {
            let side = side_of("border-")?;
            match name.rsplit('-').next()? {
                "width" => vec![Prop::BorderWidth(side)],
                "style" => vec![Prop::BorderStyle(side)],
                "color" => vec![Prop::BorderColor(side)],
                _ if name == format!("border-{}", SIDE_NAMES[side as usize]) => {
                    vec![
                        Prop::BorderWidth(side),
                        Prop::BorderStyle(side),
                        Prop::BorderColor(side),
                    ]
                }
                _ => return None,
            }
        }
        _ => return None,
    })
}

/// One value for a longhand.
fn value(prop: Prop, input: &mut Parser) -> Result<Value> {
    // TODO(spec): `fit-content(<length>)`, `stretch`.
    if matches!(
        prop,
        Prop::Width
            | Prop::Height
            | Prop::MinWidth
            | Prop::MinHeight
            | Prop::MaxWidth
            | Prop::MaxHeight
            | Prop::FlexBasis
    ) && let Ok(s) = input.try_parse(|i| match_ident(i, SIZING))
    {
        return Ok(Value::Sizing(s));
    }
    match prop {
        Prop::Display => match_ident(input, DISPLAY).map(Value::Display),
        Prop::FontStyle => match_ident(input, FONT_STYLE).map(Value::FontStyle),
        Prop::BorderStyle(_) => match_ident(input, BORDER_STYLE).map(Value::BorderStyle),
        Prop::TextAlign => match_ident(input, TEXT_ALIGN).map(Value::TextAlign),
        Prop::WhiteSpace => match_ident(input, WHITE_SPACE).map(Value::WhiteSpace),
        Prop::Direction => match_ident(input, DIRECTION).map(Value::Direction),
        Prop::BoxSizing => match_ident(input, BOX_SIZING).map(Value::BoxSizing),
        Prop::TextDecoration => decoration(input, false),
        Prop::Color | Prop::BackgroundColor | Prop::BorderColor(_) => color(input),
        Prop::FontFamily => families(input),
        Prop::FontSize => input
            .try_parse(|i| {
                match_ident(
                    i,
                    &[
                        ("xx-small", 9.0),
                        ("x-small", 10.0),
                        ("small", 13.0),
                        ("medium", 16.0),
                        ("large", 18.0),
                        ("x-large", 24.0),
                        ("xx-large", 32.0),
                        ("xxx-large", 48.0),
                    ],
                )
                .map(|px| Value::Length(px, Unit::Px))
            })
            .or_else(|_| {
                // `smaller` / `larger` are a ratio of the parent's size, just like `em`.
                input
                    .try_parse(|i| match_ident(i, &[("smaller", 1.0 / 1.2), ("larger", 1.2)]))
                    .map(|ratio| Value::Length(ratio, Unit::Em))
            })
            .or_else(|_| {
                length(
                    input,
                    Lengths {
                        percent: true,
                        ..NON_NEGATIVE
                    },
                )
            }),
        Prop::FontWeight => {
            if let Ok(v) = input.try_parse(|i| {
                match_ident(
                    i,
                    &[
                        ("normal", Value::Number(400.0)),
                        ("bold", Value::Number(700.0)),
                        ("bolder", Value::Bolder),
                        ("lighter", Value::Lighter),
                    ],
                )
            }) {
                return Ok(v);
            }
            let weight = input.expect_number()?;
            if (1.0..=1000.0).contains(&weight) {
                Ok(Value::Number(weight))
            } else {
                Err(ParseError::custom(()))
            }
        }
        Prop::LineHeight => {
            if input
                .try_parse(|i| i.expect_ident_matching("normal"))
                .is_ok()
            {
                return Ok(Value::Normal);
            }
            if let Ok(n) = input.try_parse(|i| i.expect_number()) {
                return if n >= 0.0 {
                    Ok(Value::Number(n))
                } else {
                    Err(ParseError::custom(()))
                };
            }
            length(
                input,
                Lengths {
                    percent: true,
                    ..NON_NEGATIVE
                },
            )
        }
        Prop::Margin(_) => length(
            input,
            Lengths {
                percent: true,
                auto: true,
                negative: true,
            },
        ),
        Prop::Padding(_) => length(
            input,
            Lengths {
                percent: true,
                ..NON_NEGATIVE
            },
        ),
        Prop::BorderWidth(_) => input
            .try_parse(|i| {
                match_ident(i, &[("thin", 1.0), ("medium", 3.0), ("thick", 5.0)])
                    .map(|px| Value::Length(px, Unit::Px))
            })
            .or_else(|_| length(input, NON_NEGATIVE)),
        Prop::Width | Prop::Height => length(
            input,
            Lengths {
                percent: true,
                auto: true,
                negative: false,
            },
        ),
        Prop::Custom => Err(ParseError::custom(())),
        Prop::MinWidth | Prop::MinHeight => length(
            input,
            Lengths {
                percent: true,
                auto: true,
                negative: false,
            },
        ),
        Prop::Position => match_ident(input, POSITION).map(Value::Position),
        Prop::Inset(_) => length(
            input,
            Lengths {
                percent: true,
                auto: true,
                negative: true,
            },
        ),
        Prop::ZIndex => {
            if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
                return Ok(Value::Auto);
            }
            Ok(Value::Number(input.expect_integer()? as f32))
        }
        Prop::OverflowX | Prop::OverflowY => match_ident(input, OVERFLOW).map(Value::Overflow),
        Prop::Visibility => match_ident(input, VISIBILITY).map(Value::Visibility),
        Prop::PointerEvents => match_ident(input, POINTER_EVENTS).map(Value::PointerEvents),
        Prop::TextTransform => match_ident(input, TEXT_TRANSFORM).map(Value::TextTransform),
        Prop::LetterSpacing => {
            if input
                .try_parse(|i| i.expect_ident_matching("normal"))
                .is_ok()
            {
                return Ok(Value::Normal);
            }
            let any = Lengths {
                negative: true,
                ..NON_NEGATIVE
            };
            length(input, any)
        }
        // Out of range is clamped, not invalid.
        Prop::Opacity => match input.next()?.clone() {
            Token::Number { value, .. } => Ok(Value::Number(value.clamp(0.0, 1.0))),
            Token::Percentage { unit_value, .. } => Ok(Value::Number(unit_value.clamp(0.0, 1.0))),
            _ => Err(ParseError::unexpected_token()),
        },
        Prop::BorderRadius(_) => {
            let h = length_percentage(input)?;
            let v = input.try_parse(length_percentage).unwrap_or(h.clone());
            Ok(Value::Radius(Arc::new((h, v))))
        }
        Prop::FlexDirection => match_ident(input, FLEX_DIRECTION).map(Value::FlexDirection),
        Prop::FlexWrap => match_ident(input, FLEX_WRAP).map(Value::FlexWrap),
        Prop::FlexGrow | Prop::FlexShrink => match input.expect_number()? {
            n if n >= 0.0 => Ok(Value::Number(n)),
            _ => Err(ParseError::custom(())),
        },
        // TODO(spec): `content` sizes by content even when width is set.
        Prop::FlexBasis => input
            .try_parse(|i| i.expect_ident_matching("content").map(|_| Value::Auto))
            .or_else(|_| {
                length(
                    input,
                    Lengths {
                        percent: true,
                        auto: true,
                        negative: false,
                    },
                )
            }),
        Prop::JustifyContent
        | Prop::AlignContent
        | Prop::AlignItems
        | Prop::AlignSelf
        | Prop::JustifyItems
        | Prop::JustifySelf => align(input),
        Prop::RowGap | Prop::ColumnGap => input
            .try_parse(|i| i.expect_ident_matching("normal").map(|_| Value::Normal))
            .or_else(|_| length_percentage(input)),
        Prop::GridTemplateColumns | Prop::GridTemplateRows => grid::track_list(input),
        Prop::GridAutoColumns | Prop::GridAutoRows => grid::auto_tracks(input),
        Prop::GridAutoFlow => grid::auto_flow(input),
        Prop::GridRowStart | Prop::GridRowEnd | Prop::GridColumnStart | Prop::GridColumnEnd => {
            grid::line(input)
        }
        Prop::MaxWidth | Prop::MaxHeight => {
            if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
                return Ok(Value::Normal);
            }
            length(
                input,
                Lengths {
                    percent: true,
                    ..NON_NEGATIVE
                },
            )
        }
    }
}

/// `border-radius`: one to four horizontal radii, then optionally `/` and vertical ones.
fn radii(input: &mut Parser) -> Result<Vec<(Prop, Value)>> {
    let list = |input: &mut Parser| -> Result<Vec<Value>> {
        let mut values = vec![length_percentage(input)?];
        while values.len() < 4
            && let Ok(v) = input.try_parse(length_percentage)
        {
            values.push(v);
        }
        // Top-left, top-right, bottom-right, bottom-left, as `margin` expands its sides.
        let order = match values.len() {
            1 => [0, 0, 0, 0],
            2 => [0, 1, 0, 1],
            3 => [0, 1, 2, 1],
            _ => [0, 1, 2, 3],
        };
        Ok(order.map(|i| values[i].clone()).to_vec())
    };
    let h = list(input)?;
    let v = match input.try_parse(|i| i.expect_delim('/')) {
        Ok(()) => list(input)?,
        Err(_) => h.clone(),
    };
    Ok(CORNERS
        .into_iter()
        .zip(h.into_iter().zip(v))
        .map(|(c, pair)| (Prop::BorderRadius(c), Value::Radius(Arc::new(pair))))
        .collect())
}

/// A non-negative length or percentage: gaps, grid tracks.
pub(crate) fn length_percentage(input: &mut Parser) -> Result<Value> {
    length(
        input,
        Lengths {
            percent: true,
            ..NON_NEGATIVE
        },
    )
}

/// An alignment keyword. `safe`/`unsafe` overflow modes are accepted and ignored,
/// `first`/`last baseline` taken as `baseline`.
fn align(input: &mut Parser) -> Result<Value> {
    let _ = input.try_parse(|i| {
        match_ident(
            i,
            &[("safe", ()), ("unsafe", ()), ("first", ()), ("last", ())],
        )
    });
    match_ident(input, ALIGN).map(Value::Align)
}

/// `flex: none | auto | <grow> <shrink>? || <basis>`. A bare number means a basis of 0%.
fn flex(input: &mut Parser) -> Result<Vec<(Prop, Value)>> {
    let props = [Prop::FlexGrow, Prop::FlexShrink, Prop::FlexBasis];
    let keyword = input.try_parse(|i| match_ident(i, &[("none", 0.0), ("auto", 1.0)]));
    if let Ok(n) = keyword {
        return Ok(props
            .into_iter()
            .zip([Value::Number(n), Value::Number(n), Value::Auto])
            .collect());
    }
    let (mut grow, mut shrink, mut basis) = (None, None, None);
    for _ in 0..2 {
        if grow.is_none()
            && let Ok(Value::Number(g)) = input.try_parse(|i| value(Prop::FlexGrow, i))
        {
            grow = Some(g);
            shrink = input
                .try_parse(|i| value(Prop::FlexShrink, i))
                .ok()
                .and_then(|v| {
                    if let Value::Number(n) = v {
                        Some(n)
                    } else {
                        None
                    }
                });
            continue;
        }
        if basis.is_none()
            && let Ok(b) = input.try_parse(|i| value(Prop::FlexBasis, i))
        {
            basis = Some(b);
        }
    }
    if grow.is_none() && basis.is_none() {
        return Err(ParseError::custom(()));
    }
    Ok(vec![
        (Prop::FlexGrow, Value::Number(grow.unwrap_or(1.0))),
        (Prop::FlexShrink, Value::Number(shrink.unwrap_or(1.0))),
        (
            Prop::FlexBasis,
            basis.unwrap_or(Value::Length(0.0, Unit::Percent)),
        ),
    ])
}

/// `grid-row`/`grid-column`/`grid-area`: lines separated by `/`; missing ones are `auto`.
fn grid_lines(input: &mut Parser, props: &[Prop]) -> Result<Vec<(Prop, Value)>> {
    let mut lines = vec![grid::line(input)?];
    while lines.len() < props.len() && input.try_parse(|i| i.expect_delim('/')).is_ok() {
        lines.push(grid::line(input)?);
    }
    lines.resize(props.len(), Value::GridLine(GridLine::Auto));
    Ok(props.iter().copied().zip(lines).collect())
}

/// `margin: 1px 2px` etc.: one to four values, top/right/bottom/left.
fn four_sides(input: &mut Parser, props: &[Prop]) -> Result<Vec<(Prop, Value)>> {
    let mut values = vec![value(props[0], input)?];
    while values.len() < 4 {
        match input.try_parse(|i| value(props[0], i)) {
            Ok(v) => values.push(v),
            Err(_) => break,
        }
    }
    let order = match values.len() {
        1 => [0, 0, 0, 0],
        2 => [0, 1, 0, 1],
        3 => [0, 1, 2, 1],
        _ => [0, 1, 2, 3],
    };
    Ok(props
        .iter()
        .zip(order)
        .map(|(&p, i)| (p, values[i].clone()))
        .collect())
}

/// `a || b || c`: at most one value per prop, in any order. Missing ones are `None`.
fn any_order(input: &mut Parser, props: &[Prop]) -> Vec<Option<Value>> {
    let mut found = vec![None; props.len()];
    'next: loop {
        for (slot, &prop) in found.iter_mut().zip(props) {
            if slot.is_none()
                && let Ok(v) = input.try_parse(|i| value(prop, i))
            {
                *slot = Some(v);
                continue 'next;
            }
        }
        return found;
    }
}

/// `border` / `border-<side>`: width, style and color in any order; missing ones reset.
fn border(input: &mut Parser, props: &[Prop]) -> Result<Vec<(Prop, Value)>> {
    let groups: Vec<&[Prop]> = props.chunks(props.len() / 3).collect();
    let found = any_order(input, &[groups[0][0], groups[1][0], groups[2][0]]);
    if found.iter().all(Option::is_none) {
        return Err(ParseError::custom(()));
    }
    let mut out = Vec::new();
    for (group, v) in groups.into_iter().zip(found) {
        let v = v.unwrap_or(Value::Initial);
        out.extend(group.iter().map(|&p| (p, v.clone())));
    }
    Ok(out)
}

/// `font: [style || weight] size [/ line-height] family`. Omitted parts reset to initial.
fn font(input: &mut Parser) -> Result<Vec<(Prop, Value)>> {
    let mut found = any_order(input, &[Prop::FontStyle, Prop::FontWeight]).into_iter();
    let (style, weight) = (found.next().flatten(), found.next().flatten());
    let size = value(Prop::FontSize, input)?;
    let line_height = if input.try_parse(|i| i.expect_delim('/')).is_ok() {
        value(Prop::LineHeight, input)?
    } else {
        Value::Initial
    };
    let family = value(Prop::FontFamily, input)?;
    Ok(vec![
        (Prop::FontStyle, style.unwrap_or(Value::Initial)),
        (Prop::FontWeight, weight.unwrap_or(Value::Initial)),
        (Prop::FontSize, size),
        (Prop::LineHeight, line_height),
        (Prop::FontFamily, family),
    ])
}

/// `none | [underline || overline || line-through]`. The `text-decoration` shorthand also
/// takes a style and colour. TODO(spec): those are parsed but not yet used.
fn decoration(input: &mut Parser, shorthand: bool) -> Result<Value> {
    let mut lines = Decorations::default();
    // `other`: the shorthand's style or colour was given.
    let (mut any, mut none, mut other) = (false, false, false);
    loop {
        let line = input.try_parse(|i| {
            match_ident(
                i,
                &[
                    ("none", 0),
                    ("underline", 1),
                    ("overline", 2),
                    ("line-through", 3),
                ],
            )
        });
        match line {
            Ok(0) => none = true,
            Ok(1) => lines.underline = true,
            Ok(2) => lines.overline = true,
            Ok(_) => lines.line_through = true,
            Err(_) => {
                let styles = [
                    ("solid", ()),
                    ("double", ()),
                    ("dotted", ()),
                    ("dashed", ()),
                    ("wavy", ()),
                ];
                if shorthand
                    && (input.try_parse(|i| match_ident(i, &styles)).is_ok()
                        || input.try_parse(color).is_ok())
                {
                    other = true;
                    continue;
                }
                break;
            }
        }
        any |= line != Ok(0);
    }
    match (any, none) {
        (true, true) => Err(ParseError::custom(())),
        (true, false) => Ok(Value::Decoration(lines)),
        // A shorthand without a line, like `text-decoration: red`, resets it to `none`.
        (false, _) if none || other => Ok(Value::Decoration(Decorations::default())),
        (false, _) => Err(ParseError::custom(())),
    }
}

fn families(input: &mut Parser) -> Result<Value> {
    input
        .parse_comma_separated(|i| {
            if let Ok(quoted) = i.try_parse(|i| i.expect_string().map(|s| s.to_string())) {
                return Ok(quoted);
            }
            let mut name = i.expect_ident()?.to_string();
            while let Ok(word) = i.try_parse(|i| i.expect_ident().map(|s| s.to_string())) {
                name.push(' ');
                name.push_str(&word);
            }
            Ok(name)
        })
        .map(Value::Families)
}

fn color(input: &mut Parser) -> Result<Value> {
    if input
        .try_parse(|i| i.expect_function_matching("light-dark"))
        .is_ok()
    {
        // We always render the light colour scheme.
        return input.parse_nested_block(|i| {
            let light = color(i)?;
            i.expect_comma()?;
            color(i)?;
            Ok(light)
        });
    }
    let rgb = |(r, g, b): (f32, f32, f32), alpha: Option<f32>| {
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        Value::Color(Rgba {
            r: byte(r),
            g: byte(g),
            b: byte(b),
            a: byte(alpha.unwrap_or(1.0)),
        })
    };
    Ok(match CssColor::parse(input)? {
        CssColor::CurrentColor => Value::CurrentColor,
        CssColor::Rgba(c) => Value::Color(Rgba {
            r: c.red,
            g: c.green,
            b: c.blue,
            a: (c.alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
        }),
        CssColor::Hsl(c) => rgb(
            hsl_to_rgb(
                c.hue.unwrap_or(0.0) / 360.0,
                c.saturation.unwrap_or(0.0),
                c.lightness.unwrap_or(0.0),
            ),
            c.alpha,
        ),
        CssColor::Hwb(c) => rgb(
            hwb_to_rgb(
                c.hue.unwrap_or(0.0) / 360.0,
                c.whiteness.unwrap_or(0.0),
                c.blackness.unwrap_or(0.0),
            ),
            c.alpha,
        ),
        // TODO(spec): lab(), lch(), oklab(), oklch(), color() need colour-space conversion.
        _ => return Err(ParseError::custom(())),
    })
}

#[derive(Clone, Copy)]
struct Lengths {
    percent: bool,
    auto: bool,
    negative: bool,
}

const NON_NEGATIVE: Lengths = Lengths {
    percent: false,
    auto: false,
    negative: false,
};

/// A length unit: the factor to multiply by and the unit it becomes.
pub fn unit(unit: &str) -> Option<(f32, Unit)> {
    Some(match unit.to_ascii_lowercase().as_str() {
        "px" => (1.0, Unit::Px),
        "em" => (1.0, Unit::Em),
        "rem" => (1.0, Unit::Rem),
        // Small/large/dynamic viewport units: there are no browser toolbars to vary them.
        "vw" | "svw" | "lvw" | "dvw" => (1.0, Unit::Vw),
        "vh" | "svh" | "lvh" | "dvh" => (1.0, Unit::Vh),
        "pt" => (96.0 / 72.0, Unit::Px),
        "pc" => (16.0, Unit::Px),
        "in" => (96.0, Unit::Px),
        "cm" => (96.0 / 2.54, Unit::Px),
        "mm" => (96.0 / 25.4, Unit::Px),
        // chisle: ex and ch approximated as half an em until we have font metrics.
        "ex" | "ch" => (0.5, Unit::Em),
        _ => return None,
    })
}

fn length(input: &mut Parser, allow: Lengths) -> Result<Value> {
    let value = match input.next()?.clone() {
        Token::Dimension { value, unit: u, .. } => {
            let (factor, unit) = unit(&u).ok_or(ParseError::custom(()))?;
            Value::Length(value * factor, unit)
        }
        // TODO(spec): clamp calc() results to the property's range (e.g. non-negative).
        Token::Function(name) if is_math_function(&name) => {
            let calc = input.parse_nested_block(|i| Calc::parse_function(&name, i))?;
            Value::Calc(Arc::new(calc))
        }
        Token::Percentage { unit_value, .. } if allow.percent => {
            Value::Length(unit_value * 100.0, Unit::Percent)
        }
        Token::Number { value: 0.0, .. } => Value::Length(0.0, Unit::Px),
        Token::Ident(ident) if allow.auto && ident.eq_ignore_ascii_case("auto") => Value::Auto,
        _ => return Err(ParseError::unexpected_token()),
    };
    match value {
        Value::Length(v, _) if v < 0.0 && !allow.negative => Err(ParseError::custom(())),
        _ => Ok(value),
    }
}

/// Match an identifier against a keyword table, ASCII case-insensitively.
fn match_ident<T: Clone>(input: &mut Parser, table: &[(&str, T)]) -> Result<T> {
    let ident = input.expect_ident()?;
    table
        .iter()
        .find(|(kw, _)| ident.eq_ignore_ascii_case(kw))
        .map(|(_, v)| v.clone())
        .ok_or(ParseError::custom(()))
}
