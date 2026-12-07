//! Stylesheets: rules of selectors + declarations, parsed with CSS Syntax error recovery.

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, Delimiter, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, StyleSheetParser, parse_important,
};

use std::sync::Arc;

use crate::media::MediaList;
use crate::properties::{self, Prop, Value};
use crate::selector::{self, Selector};

#[derive(Debug, Default)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
}

#[derive(Debug)]
pub struct Rule {
    pub selectors: Vec<Selector>,
    pub declarations: Vec<Declaration>,
    /// Enclosing `@media` conditions (and the sheet's `media` attribute): all must match.
    pub media: Vec<Arc<MediaList>>,
}

#[derive(Debug, Clone)]
pub struct Declaration {
    pub prop: Prop,
    pub value: Value,
    pub important: bool,
}

impl Stylesheet {
    pub fn parse(css: &str) -> Stylesheet {
        let mut input = Parser::new(css);
        Stylesheet {
            rules: rules(&mut input),
        }
    }

    /// Apply only where `media` matches, as `<style media>` and `<link media>` say.
    pub fn with_media(mut self, media: MediaList) -> Stylesheet {
        let media = Arc::new(media);
        for rule in &mut self.rules {
            rule.media.insert(0, media.clone());
        }
        self
    }
}

fn rules(input: &mut Parser) -> Vec<Rule> {
    StyleSheetParser::new(input, &mut TopLevel)
        .filter_map(Result::ok)
        .flatten()
        .collect()
}

/// A declaration list, e.g. a rule body or a `style=""` attribute. Invalid ones are skipped.
pub fn parse_declarations(input: &mut Parser) -> Vec<Declaration> {
    RuleBodyParser::new(input, &mut Declarations)
        .filter_map(Result::ok)
        .flatten()
        .collect()
}

struct TopLevel;

impl<'i> QualifiedRuleParser<'i> for TopLevel {
    type Prelude = Vec<Selector>;
    type QualifiedRule = Vec<Rule>;
    type Error = ();

    fn parse_prelude(&mut self, input: &mut Parser<'i>) -> Result<Vec<Selector>, ParseError<()>> {
        selector::parse_list(input)
    }

    fn parse_block(
        &mut self,
        selectors: Vec<Selector>,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Vec<Rule>, ParseError<()>> {
        Ok(vec![Rule {
            selectors,
            declarations: parse_declarations(input),
            media: Vec::new(),
        }])
    }
}

// TODO(spec): @import, @supports, @layer (cascade layers); @font-face in phase 5e.
// Other at-rules (@keyframes...) are skipped.
impl<'i> AtRuleParser<'i> for TopLevel {
    type Prelude = MediaList;
    type AtRule = Vec<Rule>;
    type Error = ();

    fn parse_prelude(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> Result<MediaList, ParseError<()>> {
        if name.eq_ignore_ascii_case("media") {
            Ok(MediaList::parse(input))
        } else {
            Err(ParseError::custom(()))
        }
    }

    fn parse_block(
        &mut self,
        media: MediaList,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Vec<Rule>, ParseError<()>> {
        Ok(Stylesheet {
            rules: rules(input),
        }
        .with_media(media)
        .rules)
    }
}

struct Declarations;

impl<'i> DeclarationParser<'i> for Declarations {
    type Declaration = Vec<Declaration>;
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _start: &ParserState,
    ) -> Result<Vec<Declaration>, ParseError<()>> {
        let values = input.parse_until_before(Delimiter::Bang, |i| properties::parse(&name, i))?;
        let important = input.try_parse(parse_important).is_ok();
        input.expect_exhausted()?;
        Ok(values
            .into_iter()
            .map(|(prop, value)| Declaration {
                prop,
                value,
                important,
            })
            .collect())
    }
}

impl AtRuleParser<'_> for Declarations {
    type Prelude = ();
    type AtRule = Vec<Declaration>;
    type Error = ();
}

impl QualifiedRuleParser<'_> for Declarations {
    type Prelude = ();
    type QualifiedRule = Vec<Declaration>;
    type Error = ();
}

impl RuleBodyItemParser<'_, Vec<Declaration>, ()> for Declarations {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}
