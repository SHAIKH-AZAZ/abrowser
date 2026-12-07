//! `calc()`, `min()`, `max()` and `clamp()`: parsed into a tree, evaluated when font sizes
//! and the viewport are known (Blink: `CSSMathExpressionNode`).

use cssparser::{ParseError, Parser, Token};

use crate::properties::{Unit, unit};

type Result<T> = std::result::Result<T, ParseError<()>>;

#[derive(Clone, Debug, PartialEq)]
pub enum Calc {
    Number(f32),
    Dim(f32, Unit),
    Sum(Box<Calc>, Box<Calc>),
    Product(Box<Calc>, Box<Calc>),
    Quotient(Box<Calc>, Box<Calc>),
    Min(Vec<Calc>),
    Max(Vec<Calc>),
}

/// An evaluated expression: a plain number, or a length as px plus a percentage of
/// whatever the property's percentages refer to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Num {
    Number(f32),
    Length {
        px: f32,
        percent: f32,
    },
    /// `min()`/`max()` of two lengths using percentages: compared once the basis is known.
    Pick {
        max: bool,
        a: (f32, f32),
        b: (f32, f32),
    },
}

/// px per unit, for evaluating.
pub struct Basis {
    pub em: f32,
    pub rem: f32,
    pub vw: f32,
    pub vh: f32,
}

pub fn is_math_function(name: &str) -> bool {
    ["calc", "min", "max", "clamp"]
        .iter()
        .any(|f| name.eq_ignore_ascii_case(f))
}

impl Calc {
    /// The contents of `name(...)`; `input` is inside the parentheses.
    pub fn parse_function(name: &str, input: &mut Parser) -> Result<Calc> {
        let calc = match name.to_ascii_lowercase().as_str() {
            "calc" => sum(input)?,
            "min" => Calc::Min(input.parse_comma_separated(sum)?),
            "max" => Calc::Max(input.parse_comma_separated(sum)?),
            "clamp" => {
                let args = input.parse_comma_separated(sum)?;
                let [low, value, high]: [Calc; 3] =
                    args.try_into().map_err(|_| ParseError::custom(()))?;
                Calc::Max(vec![low, Calc::Min(vec![value, high])])
            }
            _ => return Err(ParseError::custom(())),
        };
        input.expect_exhausted()?;
        Ok(calc)
    }

    /// `None` when the types don't work out: a length times a length, mixing a number
    /// with a length, or (for now) `min()`/`max()` over percentages.
    pub fn eval(&self, b: &Basis) -> Option<Num> {
        use Num::{Length, Number};
        Some(match self {
            &Calc::Number(n) => Number(n),
            &Calc::Dim(v, unit) => {
                let (px, percent) = match unit {
                    Unit::Px => (v, 0.0),
                    Unit::Em => (v * b.em, 0.0),
                    Unit::Rem => (v * b.rem, 0.0),
                    Unit::Vw => (v * b.vw, 0.0),
                    Unit::Vh => (v * b.vh, 0.0),
                    Unit::Percent => (0.0, v),
                };
                Length { px, percent }
            }
            Calc::Sum(x, y) => match (x.eval(b)?, y.eval(b)?) {
                (Number(x), Number(y)) => Number(x + y),
                (Length { px: a, percent: p }, Length { px: c, percent: q }) => Length {
                    px: a + c,
                    percent: p + q,
                },
                _ => return None,
            },
            Calc::Product(x, y) => match (x.eval(b)?, y.eval(b)?) {
                (Number(x), Number(y)) => Number(x * y),
                (Number(n), Length { px, percent }) | (Length { px, percent }, Number(n)) => {
                    Length {
                        px: px * n,
                        percent: percent * n,
                    }
                }
                _ => return None,
            },
            Calc::Quotient(x, y) => match (x.eval(b)?, y.eval(b)?) {
                (_, Number(0.0)) => return None,
                (Number(x), Number(n)) => Number(x / n),
                (Length { px, percent }, Number(n)) => Length {
                    px: px / n,
                    percent: percent / n,
                },
                _ => return None,
            },
            Calc::Min(args) | Calc::Max(args) => {
                let values: Vec<Num> = args.iter().map(|a| a.eval(b)).collect::<Option<_>>()?;
                let pick = |a: f32, c: f32| match self {
                    Calc::Min(_) => a.min(c),
                    _ => a.max(c),
                };
                // Comparing percentages needs the basis, known only in layout: keep two.
                // TODO(spec): more than two arguments, and clamp(), with percentages.
                if let [Length { px: p, percent: q }, Length { px: r, percent: t }] = values[..]
                    && (q != 0.0 || t != 0.0)
                {
                    return Some(Num::Pick {
                        max: matches!(self, Calc::Max(_)),
                        a: (p, q),
                        b: (r, t),
                    });
                }
                let plain: Vec<(bool, f32)> = values
                    .iter()
                    .map(|v| match *v {
                        Number(n) => Some((true, n)),
                        Length { px, percent: 0.0 } => Some((false, px)),
                        Length { .. } | Num::Pick { .. } => None,
                    })
                    .collect::<Option<_>>()?;
                let number = plain.first()?.0;
                if plain.iter().any(|&(n, _)| n != number) {
                    return None;
                }
                let v = plain.iter().map(|&(_, v)| v).reduce(pick)?;
                if number {
                    Number(v)
                } else {
                    Length {
                        px: v,
                        percent: 0.0,
                    }
                }
            }
        })
    }
}

fn sum(input: &mut Parser) -> Result<Calc> {
    let mut left = product(input)?;
    loop {
        let state = input.state();
        match input.next() {
            Ok(Token::Delim('+')) => left = Calc::Sum(Box::new(left), Box::new(product(input)?)),
            Ok(Token::Delim('-')) => {
                let right = Calc::Product(Box::new(Calc::Number(-1.0)), Box::new(product(input)?));
                left = Calc::Sum(Box::new(left), Box::new(right));
            }
            _ => {
                input.reset(&state);
                return Ok(left);
            }
        }
    }
}

fn product(input: &mut Parser) -> Result<Calc> {
    let mut left = operand(input)?;
    loop {
        let state = input.state();
        match input.next() {
            Ok(Token::Delim('*')) => {
                left = Calc::Product(Box::new(left), Box::new(operand(input)?))
            }
            Ok(Token::Delim('/')) => {
                left = Calc::Quotient(Box::new(left), Box::new(operand(input)?))
            }
            _ => {
                input.reset(&state);
                return Ok(left);
            }
        }
    }
}

fn operand(input: &mut Parser) -> Result<Calc> {
    match input.next()?.clone() {
        Token::Number { value, .. } => Ok(Calc::Number(value)),
        Token::Percentage { unit_value, .. } => Ok(Calc::Dim(unit_value * 100.0, Unit::Percent)),
        Token::Dimension { value, unit: u, .. } => {
            let (factor, u) = unit(&u).ok_or(ParseError::custom(()))?;
            Ok(Calc::Dim(value * factor, u))
        }
        Token::ParenthesisBlock => input.parse_nested_block(sum),
        Token::Function(name) if is_math_function(&name) => {
            input.parse_nested_block(|i| Calc::parse_function(&name, i))
        }
        _ => Err(ParseError::unexpected_token()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(css: &str) -> Option<Num> {
        let mut parser = Parser::new(css);
        let name = parser.expect_function().unwrap().clone();
        let calc = parser
            .parse_nested_block(|i| Calc::parse_function(&name, i))
            .ok()?;
        let basis = Basis {
            em: 10.0,
            rem: 16.0,
            vw: 8.0,
            vh: 6.0,
        };
        calc.eval(&basis)
    }

    fn len(px: f32, percent: f32) -> Option<Num> {
        Some(Num::Length { px, percent })
    }

    #[test]
    fn evaluates_math_functions() {
        assert_eq!(eval("calc(100% - 20px)"), len(-20.0, 100.0));
        assert_eq!(eval("calc(2em + 1rem * 2)"), len(52.0, 0.0));
        assert_eq!(eval("calc((1px + 2px) * 3 / 2)"), len(4.5, 0.0));
        assert_eq!(eval("calc(10vw)"), len(80.0, 0.0));
        // clamp(1rem, 2vw, 3rem) = max(16, min(16, 48)) at 800px wide.
        assert_eq!(eval("clamp(1rem, 2vw, 3rem)"), len(16.0, 0.0));
        assert_eq!(eval("min(10px, 2em, calc(5px * 3))"), len(10.0, 0.0));
        assert_eq!(eval("max(1, 3)"), Some(Num::Number(3.0)));
        // Type errors and unsupported cases.
        assert_eq!(eval("calc(1px * 2px)"), None);
        assert_eq!(eval("calc(1px + 2)"), None);
        assert_eq!(eval("calc(1px / 0)"), None);
        let pick = Num::Pick {
            max: false,
            a: (1120.0, 0.0),
            b: (-32.0, 100.0),
        };
        assert_eq!(eval("min(1120px, calc(100% - 2rem))"), Some(pick));
        assert_eq!(
            eval("min(1%, 2%, 3%)"),
            None,
            "TODO: more than two with percentages"
        );
        assert_eq!(eval("clamp(1px, 2px)"), None, "clamp takes three arguments");
    }
}
