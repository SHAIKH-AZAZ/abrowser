//! Properties and their specified values: parsing a declaration into longhands.
//! The equivalent of Blink's `css/properties/` + `CSSPropertyParser`.

use cssparser::{ParseError, Parser, Token};
use cssparser_color::{Color as CssColor, hsl_to_rgb, hwb_to_rgb};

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
}

/// Inherited properties: an element starts with its parent's values for these.
pub const INHERITED: [Prop; 10] = [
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
        all.extend([Prop::Width, Prop::Height, Prop::MaxWidth]);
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
}

/// Parse the value of property `name` into longhand declarations.
pub fn parse(name: &str, input: &mut Parser) -> Result<Vec<(Prop, Value)>> {
    let name = name.to_ascii_lowercase();
    let props = longhands(&name).ok_or(ParseError::custom(()))?;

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
        "margin" | "padding" | "border-width" | "border-style" | "border-color" => {
            four_sides(input, &props)?
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
            border(input, &props)?
        }
        "background" => vec![(Prop::BackgroundColor, value(Prop::BackgroundColor, input)?)],
        "font" => font(input)?,
        "text-decoration" => vec![(Prop::TextDecoration, decoration(input, true)?)],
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
        Prop::MaxWidth => {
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

fn length(input: &mut Parser, allow: Lengths) -> Result<Value> {
    let value = match input.next()?.clone() {
        Token::Dimension { value, unit, .. } => {
            let (factor, unit) = match unit.to_ascii_lowercase().as_str() {
                "px" => (1.0, Unit::Px),
                "em" => (1.0, Unit::Em),
                "rem" => (1.0, Unit::Rem),
                "vw" => (1.0, Unit::Vw),
                "vh" => (1.0, Unit::Vh),
                "pt" => (96.0 / 72.0, Unit::Px),
                "pc" => (16.0, Unit::Px),
                "in" => (96.0, Unit::Px),
                "cm" => (96.0 / 2.54, Unit::Px),
                "mm" => (96.0 / 25.4, Unit::Px),
                // chisle: ex and ch approximated as half an em until we have font metrics.
                "ex" | "ch" => (0.5, Unit::Em),
                _ => return Err(ParseError::custom(())),
            };
            Value::Length(value * factor, unit)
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
