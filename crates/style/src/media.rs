//! Media queries (`@media`, `<link media>`), evaluated against the [`Device`]
//! (Blink: `MediaQueryEvaluator`). We are a screen, in the light colour scheme, with a
//! mouse, and no preference for reduced motion.

use cssparser::{ParseError, Parser, Token};

type Result<T> = std::result::Result<T, ParseError<()>>;

/// What media queries are evaluated against: the viewport, in CSS px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Device {
    pub width: f32,
    pub height: f32,
}

impl Default for Device {
    fn default() -> Self {
        Device {
            width: 800.0,
            height: 600.0,
        }
    }
}

/// A comma-separated list: matches if any query does. Empty matches everything.
#[derive(Clone, Debug, Default)]
pub struct MediaList(Vec<Query>);

#[derive(Clone, Debug)]
struct Query {
    negated: bool,
    /// `false` for types other than `all` and `screen`, and for queries we couldn't parse.
    type_matches: bool,
    features: Vec<Feature>,
}

#[derive(Clone, Debug)]
enum Feature {
    /// `width`/`height` compared with a length in px.
    Range { height: bool, op: Op, px: f32 },
    /// Any other feature, with its value if one was given.
    Discrete { name: String, value: Option<String> },
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Lt,
    Le,
    Eq,
    Ge,
    Gt,
}

impl MediaList {
    pub fn parse(input: &mut Parser) -> MediaList {
        if input.is_exhausted() {
            return MediaList::default();
        }
        let queries = input.parse_comma_separated(|i| {
            // An invalid query is false; the others in the list still count.
            let query = i.try_parse(query).unwrap_or(Query {
                negated: false,
                type_matches: false,
                features: Vec::new(),
            });
            while i.next().is_ok() {}
            Ok::<_, ParseError<()>>(query)
        });
        MediaList(queries.unwrap_or_default())
    }

    pub fn parse_str(css: &str) -> MediaList {
        MediaList::parse(&mut Parser::new(css))
    }

    pub fn matches(&self, device: &Device) -> bool {
        self.0.is_empty() || self.0.iter().any(|q| q.matches(device))
    }
}

impl Query {
    fn matches(&self, device: &Device) -> bool {
        let all = self.type_matches && self.features.iter().all(|f| f.matches(device));
        all != self.negated
    }
}

impl Feature {
    fn matches(&self, device: &Device) -> bool {
        match self {
            &Feature::Range { height, op, px } => {
                let actual = if height { device.height } else { device.width };
                match op {
                    Op::Lt => actual < px,
                    Op::Le => actual <= px,
                    Op::Eq => actual == px,
                    Op::Ge => actual >= px,
                    Op::Gt => actual > px,
                }
            }
            Feature::Discrete { name, value } => {
                let value = value.as_deref();
                match name.as_str() {
                    "prefers-color-scheme" => value == Some("light"),
                    "prefers-reduced-motion" | "prefers-contrast" | "prefers-reduced-data" => {
                        value == Some("no-preference")
                    }
                    "forced-colors" | "inverted-colors" => value == Some("none"),
                    "hover" | "any-hover" => value.is_none_or(|v| v == "hover"),
                    "pointer" | "any-pointer" => value.is_none_or(|v| v == "fine"),
                    "orientation" => {
                        let portrait = device.height >= device.width;
                        value == Some(if portrait { "portrait" } else { "landscape" })
                    }
                    "color" | "monochrome" => name == "color" && value.is_none(),
                    "scripting" => value == Some("none"), // no JavaScript yet
                    "display-mode" => value == Some("browser"),
                    _ => false, // unknown: the query is false
                }
            }
        }
    }
}

fn query(input: &mut Parser) -> Result<Query> {
    let mut negated = false;
    let mut type_matches = true;
    let mut features = Vec::new();
    let state = input.state();
    match input.next()?.clone() {
        Token::Ident(word) => {
            let word = word.to_ascii_lowercase();
            let media_type = match word.as_str() {
                "not" | "only" => {
                    negated = word == "not";
                    input.expect_ident()?.to_ascii_lowercase()
                }
                _ => word,
            };
            type_matches = matches!(media_type.as_str(), "all" | "screen");
        }
        Token::ParenthesisBlock => {
            input.reset(&state);
            features.extend(in_parens(input)?);
        }
        _ => return Err(ParseError::unexpected_token()),
    }
    // TODO(spec): `or` and nested `not (...)` conditions.
    while input.try_parse(|i| i.expect_ident_matching("and")).is_ok() {
        features.extend(in_parens(input)?);
    }
    input.expect_exhausted()?;
    Ok(Query {
        negated,
        type_matches,
        features,
    })
}

/// One `( ... )`: usually one feature, two for a double-bounded range.
fn in_parens(input: &mut Parser) -> Result<Vec<Feature>> {
    input.expect_parenthesis_block()?;
    input.parse_nested_block(|i| {
        i.try_parse(|i| plain(i).map(|f| vec![f]))
            .or_else(|_| i.try_parse(range))
            .and_then(|f| {
                i.expect_exhausted()?;
                Ok(f)
            })
    })
}

/// `(name)` or `(name: value)`, including `min-`/`max-` widths and heights.
fn plain(input: &mut Parser) -> Result<Feature> {
    let name = input.expect_ident()?.to_ascii_lowercase();
    if input.is_exhausted() {
        return Ok(Feature::Discrete { name, value: None });
    }
    input.expect_colon()?;
    let (op, dimension) = match name.as_str() {
        "width" | "height" => (Op::Eq, name.as_str()),
        "min-width" | "min-height" => (Op::Ge, &name[4..]),
        "max-width" | "max-height" => (Op::Le, &name[4..]),
        _ => {
            let value = input.expect_ident()?.to_ascii_lowercase();
            return Ok(Feature::Discrete {
                name,
                value: Some(value),
            });
        }
    };
    Ok(Feature::Range {
        height: dimension == "height",
        op,
        px: length(input)?,
    })
}

/// `(width >= 600px)`, `(600px < width)`, `(400px <= width <= 700px)`.
fn range(input: &mut Parser) -> Result<Vec<Feature>> {
    let flip = |op| match op {
        Op::Lt => Op::Gt,
        Op::Le => Op::Ge,
        Op::Gt => Op::Lt,
        Op::Ge => Op::Le,
        Op::Eq => Op::Eq,
    };
    let dimension = |i: &mut Parser| -> Result<bool> {
        match i.expect_ident()?.to_ascii_lowercase().as_str() {
            "width" => Ok(false),
            "height" => Ok(true),
            _ => Err(ParseError::custom(())),
        }
    };
    if let Ok(height) = input.try_parse(dimension) {
        let op = operator(input)?;
        let px = length(input)?;
        return Ok(vec![Feature::Range { height, op, px }]);
    }
    // `value op name`: the same comparison seen from the name's side.
    let px = length(input)?;
    let op = flip(operator(input)?);
    let height = dimension(input)?;
    let mut features = vec![Feature::Range { height, op, px }];
    if !input.is_exhausted() {
        let op = operator(input)?;
        let px = length(input)?;
        features.push(Feature::Range { height, op, px });
    }
    Ok(features)
}

fn operator(input: &mut Parser) -> Result<Op> {
    let first = match input.next()? {
        Token::Delim(c) => *c,
        _ => return Err(ParseError::unexpected_token()),
    };
    let equals = input.try_parse(|i| i.expect_delim('=')).is_ok();
    Ok(match (first, equals) {
        ('<', false) => Op::Lt,
        ('<', true) => Op::Le,
        ('>', false) => Op::Gt,
        ('>', true) => Op::Ge,
        ('=', false) => Op::Eq,
        _ => return Err(ParseError::unexpected_token()),
    })
}

/// A length in px. `em` and `rem` are the initial font size, 16px.
fn length(input: &mut Parser) -> Result<f32> {
    match input.next()?.clone() {
        Token::Number { value: 0.0, .. } => Ok(0.0),
        Token::Dimension { value, unit, .. } => match unit.to_ascii_lowercase().as_str() {
            "px" => Ok(value),
            "em" | "rem" => Ok(value * 16.0),
            _ => Err(ParseError::custom(())),
        },
        _ => Err(ParseError::unexpected_token()),
    }
}

#[cfg(test)]
mod tests {
    use super::{Device, MediaList};

    fn matches(css: &str, width: f32) -> bool {
        MediaList::parse_str(css).matches(&Device {
            width,
            height: 600.0,
        })
    }

    #[test]
    fn evaluates_media_queries() {
        assert!(matches("", 800.0), "empty list matches");
        assert!(matches("screen", 800.0) && matches("all", 800.0));
        assert!(!matches("print", 800.0) && matches("not print", 800.0));
        assert!(matches("(max-width: 640px)", 640.0) && !matches("(max-width: 640px)", 641.0));
        assert!(matches("screen and (min-width: 40em)", 640.0));
        assert!(!matches("screen and (min-width: 40em)", 639.0));
        assert!(matches("(width >= 600px)", 600.0) && !matches("(width > 600px)", 600.0));
        assert!(matches("(600px < width)", 601.0) && !matches("(600px < width)", 600.0));
        let between = "(400px <= width <= 700px)";
        assert!(matches(between, 500.0) && !matches(between, 701.0) && !matches(between, 399.0));
        assert!(matches("(min-width: 641px) and (max-width: 999px)", 800.0));
        // Preferences: light scheme, no reduced motion, a mouse.
        assert!(matches("(prefers-color-scheme: light)", 800.0));
        assert!(!matches("(prefers-color-scheme: dark)", 800.0));
        assert!(!matches("(prefers-reduced-motion: reduce)", 800.0));
        assert!(matches("(hover: hover) and (pointer: fine)", 800.0));
        assert!(matches("(orientation: landscape)", 800.0));
        // Unknown features and bad queries are false, but only that query.
        assert!(!matches("(unknown-thing: 1)", 800.0));
        assert!(matches("(bogus %%), (min-width: 1px)", 800.0));
        assert!(!matches("not", 800.0));
    }
}
