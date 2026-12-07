//! Stylesheets: rules of selectors + declarations, parsed with CSS Syntax error recovery.

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, Delimiter, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, StyleSheetParser, parse_important,
};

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
        let rules = StyleSheetParser::new(&mut input, &mut TopLevel)
            .filter_map(Result::ok)
            .collect();
        Stylesheet { rules }
    }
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
    type QualifiedRule = Rule;
    type Error = ();

    fn parse_prelude(&mut self, input: &mut Parser<'i>) -> Result<Vec<Selector>, ParseError<()>> {
        selector::parse_list(input)
    }

    fn parse_block(
        &mut self,
        selectors: Vec<Selector>,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Rule, ParseError<()>> {
        Ok(Rule {
            selectors,
            declarations: parse_declarations(input),
        })
    }
}

// TODO(spec): @media, @import, @font-face, @supports. All at-rules are skipped for now.
impl AtRuleParser<'_> for TopLevel {
    type Prelude = ();
    type AtRule = Rule;
    type Error = ();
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
