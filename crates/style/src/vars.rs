//! Custom properties and `var()` substitution (Blink: `CSSVariableResolver`).
//!
//! A value containing `var()` can't be parsed until the element's custom properties are
//! known, so it is kept as text and parsed after substitution, during the cascade.

use cssparser::{ParseError, Parser, Token};

/// Does the rest of `input` use `var()`? Consumes it all (a nested block must be).
pub fn contains_var(input: &mut Parser) -> bool {
    let mut found = false;
    while let Ok(token) = input.next_including_whitespace_and_comments() {
        let nested = match token {
            Token::Function(name) if name.eq_ignore_ascii_case("var") => {
                found = true;
                false
            }
            Token::Function(_)
            | Token::ParenthesisBlock
            | Token::SquareBracketBlock
            | Token::CurlyBracketBlock => true,
            _ => false,
        };
        if nested {
            found |= input
                .parse_nested_block(|i| Ok::<_, ParseError<()>>(contains_var(i)))
                .unwrap_or(false);
        }
    }
    found
}

/// The rest of `input` as text, trimmed: a custom property's value.
pub fn raw(input: &mut Parser) -> String {
    let start = input.position();
    while input.next_including_whitespace_and_comments().is_ok() {}
    input.slice_from(start).trim().to_string()
}

/// `css` with every `var(--name[, fallback])` replaced by `lookup(name)`, or the fallback.
/// `None` if a variable is missing with no fallback: invalid at computed-value time.
pub fn substitute(css: &str, lookup: &mut dyn FnMut(&str) -> Option<String>) -> Option<String> {
    let mut out = String::new();
    substitute_in(&mut Parser::new(css), lookup, &mut out).ok()?;
    Some(out)
}

fn substitute_in(
    input: &mut Parser,
    lookup: &mut dyn FnMut(&str) -> Option<String>,
    out: &mut String,
) -> Result<(), ParseError<()>> {
    loop {
        let start = input.position();
        let Ok(token) = input.next_including_whitespace_and_comments().cloned() else {
            return Ok(());
        };
        let close = match token {
            Token::Function(name) if name.eq_ignore_ascii_case("var") => {
                let value = input.parse_nested_block(|i| -> Result<String, ParseError<()>> {
                    i.skip_whitespace();
                    let name = i.expect_ident()?.to_string();
                    if !name.starts_with("--") {
                        return Err(ParseError::custom(()));
                    }
                    if let Some(value) = lookup(&name) {
                        while i.next_including_whitespace_and_comments().is_ok() {}
                        return Ok(value);
                    }
                    i.expect_comma()?;
                    let mut fallback = String::new();
                    substitute_in(i, lookup, &mut fallback).map_err(|_| ParseError::custom(()))?;
                    Ok(fallback.trim().to_string())
                });
                out.push_str(&value.map_err(|_| ParseError::custom(()))?);
                continue;
            }
            Token::Function(_) | Token::ParenthesisBlock => ")",
            Token::SquareBracketBlock => "]",
            Token::CurlyBracketBlock => "}",
            _ => {
                out.push_str(input.slice_from(start));
                continue;
            }
        };
        out.push_str(input.slice_from(start));
        input
            .parse_nested_block(|i| {
                substitute_in(i, lookup, out).map_err(|_| ParseError::custom(()))
            })
            .map_err(|_: ParseError<()>| ParseError::custom(()))?;
        out.push_str(close);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(css: &str) -> Option<String> {
        substitute(css, &mut |name| match name {
            "--a" => Some("1px".into()),
            "--color" => Some("rgb(1, 2, 3)".into()),
            _ => None,
        })
    }

    #[test]
    fn substitutes_variables() {
        assert_eq!(sub("var(--a) solid").as_deref(), Some("1px solid"));
        assert_eq!(sub("calc(var(--a) * 2)").as_deref(), Some("calc(1px * 2)"));
        assert_eq!(sub("var(--missing, 3px 4px)").as_deref(), Some("3px 4px"));
        assert_eq!(
            sub("var(--missing, var(--color))").as_deref(),
            Some("rgb(1, 2, 3)")
        );
        assert_eq!(sub("var(--a, ignored)").as_deref(), Some("1px"));
        assert_eq!(sub("var(--missing)"), None);
        assert_eq!(sub("var(--missing, var(--nope))"), None);
        assert_eq!(sub("var(a)"), None, "names start with --");
    }

    #[test]
    fn finds_var_anywhere() {
        let has = |css: &str| contains_var(&mut Parser::new(css));
        assert!(has("var(--a)"));
        assert!(has("1px solid rgb(var(--r), 0, 0)"));
        assert!(!has("1px solid red"));
        assert!(!has("'var(--a)'"), "inside a string it's just text");
    }
}
