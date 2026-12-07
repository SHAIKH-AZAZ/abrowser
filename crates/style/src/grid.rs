//! Grid values: track lists (`grid-template-columns`), implicit tracks (`grid-auto-rows`),
//! line placement (`grid-column`) and `grid-auto-flow`.
//!
//! Track types are generic over their lengths: specified [`Value`]s while parsing, computed
//! [`crate::Length`]s after the cascade.

use std::fmt;

use cssparser::{ParseError, Parser, Token};

use crate::properties::{Value, length_percentage};

type Result<T> = std::result::Result<T, ParseError<()>>;

#[derive(Clone, Debug, PartialEq)]
pub enum Breadth<L> {
    Length(L),
    Fr(f32),
    Auto,
    MinContent,
    MaxContent,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Track<L> {
    Single(Breadth<L>),
    MinMax(Breadth<L>, Breadth<L>),
    FitContent(L),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Repeat {
    Count(u16),
    AutoFill,
    AutoFit,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TrackItem<L> {
    Track(Track<L>),
    Repeat(Repeat, Vec<Track<L>>),
}

/// One end of a grid item's placement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GridLine {
    Auto,
    /// A line number; negative counts from the end.
    Line(i16),
    Span(u16),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AutoFlow {
    pub column: bool,
    pub dense: bool,
}

impl<L> Breadth<L> {
    fn map<M>(&self, f: &mut impl FnMut(&L) -> Option<M>) -> Option<Breadth<M>> {
        Some(match self {
            Breadth::Length(l) => Breadth::Length(f(l)?),
            &Breadth::Fr(v) => Breadth::Fr(v),
            Breadth::Auto => Breadth::Auto,
            Breadth::MinContent => Breadth::MinContent,
            Breadth::MaxContent => Breadth::MaxContent,
        })
    }
}

impl<L> Track<L> {
    pub fn map<M>(&self, f: &mut impl FnMut(&L) -> Option<M>) -> Option<Track<M>> {
        Some(match self {
            Track::Single(b) => Track::Single(b.map(f)?),
            Track::MinMax(a, b) => Track::MinMax(a.map(f)?, b.map(f)?),
            Track::FitContent(l) => Track::FitContent(f(l)?),
        })
    }
}

impl<L> TrackItem<L> {
    pub fn map<M>(&self, f: &mut impl FnMut(&L) -> Option<M>) -> Option<TrackItem<M>> {
        Some(match self {
            TrackItem::Track(t) => TrackItem::Track(t.map(f)?),
            TrackItem::Repeat(r, tracks) => {
                TrackItem::Repeat(*r, tracks.iter().map(|t| t.map(f)).collect::<Option<_>>()?)
            }
        })
    }
}

/// `grid-template-columns`/`-rows`: `none` (empty) or a track list.
/// TODO(spec): named lines are skipped, `subgrid` and `masonry` are invalid.
pub fn track_list(input: &mut Parser) -> Result<Value> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(Value::Tracks(Default::default()));
    }
    let mut items = Vec::new();
    while !input.is_exhausted() {
        if input.try_parse(|i| i.expect_square_bracket_block()).is_ok() {
            continue;
        }
        let repeat = input.try_parse(|i| {
            i.expect_function_matching("repeat")?;
            i.parse_nested_block(|i| {
                let count = match i.next()?.clone() {
                    Token::Ident(id) if id.eq_ignore_ascii_case("auto-fill") => Repeat::AutoFill,
                    Token::Ident(id) if id.eq_ignore_ascii_case("auto-fit") => Repeat::AutoFit,
                    Token::Number {
                        int_value: Some(n), ..
                    } if n > 0 => Repeat::Count(n.min(10_000) as u16),
                    _ => return Err(ParseError::unexpected_token()),
                };
                i.expect_comma()?;
                let mut tracks = Vec::new();
                while !i.is_exhausted() {
                    if i.try_parse(|i| i.expect_square_bracket_block()).is_err() {
                        tracks.push(track(i)?);
                    }
                }
                if tracks.is_empty() {
                    return Err(ParseError::custom(()));
                }
                Ok(TrackItem::Repeat(count, tracks))
            })
        });
        items.push(match repeat {
            Ok(r) => r,
            Err(_) => TrackItem::Track(track(input)?),
        });
    }
    if items.is_empty() {
        return Err(ParseError::custom(()));
    }
    Ok(Value::Tracks(items.into()))
}

/// `grid-auto-columns`/`-rows`: one or more tracks, cycled.
pub fn auto_tracks(input: &mut Parser) -> Result<Value> {
    let mut tracks = vec![track(input)?];
    while !input.is_exhausted() {
        tracks.push(track(input)?);
    }
    Ok(Value::AutoTracks(tracks.into()))
}

fn track(input: &mut Parser) -> Result<Track<Value>> {
    let state = input.state();
    match input.next()?.clone() {
        Token::Function(name) if name.eq_ignore_ascii_case("minmax") => {
            input.parse_nested_block(|i| {
                let min = breadth(i)?;
                i.expect_comma()?;
                let max = breadth(i)?;
                if matches!(min, Breadth::Fr(_)) {
                    return Err(ParseError::custom(()));
                }
                Ok(Track::MinMax(min, max))
            })
        }
        Token::Function(name) if name.eq_ignore_ascii_case("fit-content") => {
            input.parse_nested_block(|i| Ok(Track::FitContent(length_percentage(i)?)))
        }
        _ => {
            input.reset(&state);
            Ok(Track::Single(breadth(input)?))
        }
    }
}

fn breadth(input: &mut Parser) -> Result<Breadth<Value>> {
    let state = input.state();
    match input.next()?.clone() {
        Token::Ident(id) => match id.to_ascii_lowercase().as_str() {
            "auto" => Ok(Breadth::Auto),
            "min-content" => Ok(Breadth::MinContent),
            "max-content" => Ok(Breadth::MaxContent),
            _ => Err(ParseError::custom(())),
        },
        Token::Dimension { value, unit, .. } if unit.eq_ignore_ascii_case("fr") && value >= 0.0 => {
            Ok(Breadth::Fr(value))
        }
        _ => {
            input.reset(&state);
            Ok(Breadth::Length(length_percentage(input)?))
        }
    }
}

/// `grid-column-start` etc.: `auto`, `<integer>`, `span <integer>`.
/// TODO(spec): named lines and areas.
pub fn line(input: &mut Parser) -> Result<Value> {
    if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
        return Ok(Value::GridLine(GridLine::Auto));
    }
    let span = input.try_parse(|i| i.expect_ident_matching("span")).is_ok();
    let n = input.expect_integer()?;
    let span = span || input.try_parse(|i| i.expect_ident_matching("span")).is_ok();
    Ok(Value::GridLine(match (span, n) {
        (_, 0) => return Err(ParseError::custom(())),
        (true, n) if n > 0 => GridLine::Span(n.min(10_000) as u16),
        (true, _) => return Err(ParseError::custom(())),
        (false, n) => GridLine::Line(n.clamp(-10_000, 10_000) as i16),
    }))
}

/// `grid-auto-flow`: `[row | column] || dense`.
pub fn auto_flow(input: &mut Parser) -> Result<Value> {
    let (mut axis, mut dense) = (None, false);
    while let Ok(id) = input.try_parse(|i| i.expect_ident_cloned()) {
        match id.to_ascii_lowercase().as_str() {
            "row" | "column" if axis.is_none() => axis = Some(id.eq_ignore_ascii_case("column")),
            "dense" if !dense => dense = true,
            _ => return Err(ParseError::custom(())),
        }
    }
    if axis.is_none() && !dense {
        return Err(ParseError::custom(()));
    }
    Ok(Value::AutoFlow(AutoFlow {
        column: axis.unwrap_or(false),
        dense,
    }))
}

impl<L: fmt::Display> fmt::Display for Breadth<L> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Breadth::Length(l) => l.fmt(f),
            Breadth::Fr(v) => write!(f, "{v}fr"),
            Breadth::Auto => f.write_str("auto"),
            Breadth::MinContent => f.write_str("min-content"),
            Breadth::MaxContent => f.write_str("max-content"),
        }
    }
}

impl<L: fmt::Display> fmt::Display for Track<L> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Track::Single(b) => b.fmt(f),
            Track::MinMax(a, b) => write!(f, "minmax({a}, {b})"),
            Track::FitContent(l) => write!(f, "fit-content({l})"),
        }
    }
}

impl<L: fmt::Display> fmt::Display for TrackItem<L> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            TrackItem::Track(t) => t.fmt(f),
            TrackItem::Repeat(r, tracks) => {
                match r {
                    Repeat::Count(n) => write!(f, "repeat({n}, ")?,
                    Repeat::AutoFill => f.write_str("repeat(auto-fill, ")?,
                    Repeat::AutoFit => f.write_str("repeat(auto-fit, ")?,
                }
                f.write_str(&join(tracks))?;
                f.write_str(")")
            }
        }
    }
}

impl fmt::Display for GridLine {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            GridLine::Auto => f.write_str("auto"),
            GridLine::Line(n) => write!(f, "{n}"),
            GridLine::Span(n) => write!(f, "span {n}"),
        }
    }
}

impl fmt::Display for AutoFlow {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(if self.column { "column" } else { "row" })?;
        if self.dense {
            f.write_str(" dense")?;
        }
        Ok(())
    }
}

/// Space-separated, or `none` if empty.
pub fn join<T: fmt::Display>(items: &[T]) -> String {
    if items.is_empty() {
        return "none".into();
    }
    items.iter().map(T::to_string).collect::<Vec<_>>().join(" ")
}
