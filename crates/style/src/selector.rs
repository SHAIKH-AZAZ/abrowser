//! Selectors: parse a Selectors Level 3 subset and match it against the arena DOM.
//! The equivalent of Blink's `CSSSelectorParser` + `SelectorChecker`.
//!
//! Anything unsupported (unknown pseudo-classes and pseudo-elements, namespaces) makes the whole selector list invalid, so its rule is dropped, as the spec requires. Loosening it
//! instead would turn `a:hover { color: red }` into `a { color: red }`. Known pseudo-elements
//! parse but match no element: there is no generated content yet.

use cssparser::{ParseError, Parser, Token};
use dom::{DOCUMENT, Document, NodeId};

type Result<T> = std::result::Result<T, ParseError<()>>;

/// A selector list that could not be parsed by this engine.
#[derive(Debug)]
pub struct InvalidSelector;

/// Selectors §3.1, limited to the selector syntax supported by style rules.
pub struct SelectorList(Vec<Selector>);

impl SelectorList {
    pub fn parse(css: &str) -> std::result::Result<Self, InvalidSelector> {
        parse_list(&mut Parser::new(css))
            .map(Self)
            .map_err(|_| InvalidSelector)
    }

    pub fn matches(&self, doc: &Document, el: NodeId) -> bool {
        self.0.iter().any(|selector| selector.matches(doc, el))
    }
}

/// One complex selector, e.g. `ul > li.item a`.
#[derive(Debug, Clone)]
pub struct Selector {
    /// Left to right. `combinators[i]` joins `compounds[i]` and `compounds[i + 1]`.
    compounds: Vec<Compound>,
    combinators: Vec<Combinator>,
    /// Packed (ids, classes, types): compare as a plain number.
    pub specificity: u32,
}

#[derive(Debug, Clone, Default)]
struct Compound {
    /// Lower-cased tag name; `None` for `*` or no type selector.
    tag: Option<String>,
    simple: Vec<Simple>,
}

#[derive(Debug, Clone)]
enum Simple {
    Id(String),
    Class(String),
    Attr {
        name: String,
        op: AttrOp,
        value: String,
    },
    AnyLink,
    Root,
    FirstChild,
    LastChild,
    OnlyChild,
    Empty,
    /// `:nth-child(an+b)` and friends: from the end with `last`, same tag only with `of_type`.
    Nth {
        a: i32,
        b: i32,
        last: bool,
        of_type: bool,
    },
    /// `:not(list)`.
    Not(Vec<Selector>),
    /// `:is(list)` / `:where(list)`; `:where` adds no specificity.
    Is(Vec<Selector>, bool),
    /// Valid pseudo-classes that never match a static, unvisited page (`:hover`, `:visited`...).
    Never,
    /// A pseudo-element: no generated content yet, so it matches no element.
    PseudoElement,
}

#[derive(Debug, Clone, Copy)]
enum AttrOp {
    Exists,
    Equals,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Substring,
}

#[derive(Debug, Clone, Copy)]
enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

/// Parse a comma-separated selector list. Any invalid part invalidates the whole list.
pub fn parse_list(input: &mut Parser) -> Result<Vec<Selector>> {
    input.parse_comma_separated(parse_complex)
}

fn parse_complex(input: &mut Parser) -> Result<Selector> {
    let mut compounds = vec![parse_compound(input)?];
    let mut combinators = Vec::new();
    loop {
        let mut combinator = None;
        let mut saw_space = false;
        loop {
            let state = input.state();
            match input.next_including_whitespace().cloned() {
                Err(_) => {
                    let specificity = compounds
                        .iter()
                        .map(Compound::specificity)
                        .fold(0, u32::saturating_add);
                    return Ok(Selector {
                        compounds,
                        combinators,
                        specificity,
                    });
                }
                Ok(Token::WhiteSpace(_)) => saw_space = true,
                Ok(Token::Delim('>')) => combinator = Some(Combinator::Child),
                Ok(Token::Delim('+')) => combinator = Some(Combinator::NextSibling),
                Ok(Token::Delim('~')) => combinator = Some(Combinator::SubsequentSibling),
                Ok(_) => {
                    input.reset(&state);
                    break;
                }
            }
            if combinator.is_some() {
                break;
            }
        }
        combinators.push(match combinator {
            Some(c) => c,
            None if saw_space => Combinator::Descendant,
            None => return Err(ParseError::unexpected_token()),
        });
        compounds.push(parse_compound(input)?);
    }
}

fn parse_compound(input: &mut Parser) -> Result<Compound> {
    input.skip_whitespace();
    let mut compound = Compound::default();
    let state = input.state();
    let mut empty = match input.next_including_whitespace().cloned() {
        Ok(Token::Ident(name)) => {
            compound.tag = Some(name.to_ascii_lowercase());
            false
        }
        Ok(Token::Delim('*')) => false,
        _ => {
            input.reset(&state);
            true
        }
    };

    loop {
        let state = input.state();
        let simple = match input.next_including_whitespace().cloned() {
            Ok(Token::IDHash(id)) => Simple::Id(id.to_string()),
            Ok(Token::Delim('.')) => match input.next_including_whitespace()?.clone() {
                Token::Ident(class) => Simple::Class(class.to_string()),
                _ => return Err(ParseError::unexpected_token()),
            },
            Ok(Token::SquareBracketBlock) => input.parse_nested_block(parse_attr)?,
            Ok(Token::Colon) => match input.next_including_whitespace()?.clone() {
                Token::Ident(name) if is_pseudo_element(&name, false) => {
                    return pseudo_element(input, compound);
                }
                Token::Ident(name) => pseudo_class(&name).ok_or(ParseError::custom(()))?,
                Token::Function(name) => {
                    input.parse_nested_block(|i| functional_pseudo_class(&name, i))?
                }
                Token::Colon => match input.next_including_whitespace()?.clone() {
                    Token::Ident(name) if is_pseudo_element(&name, true) => {
                        return pseudo_element(input, compound);
                    }
                    _ => return Err(ParseError::custom(())),
                },
                _ => return Err(ParseError::unexpected_token()),
            },
            _ => {
                input.reset(&state);
                break;
            }
        };
        compound.simple.push(simple);
        empty = false;
    }
    if empty {
        return Err(ParseError::unexpected_token());
    }
    Ok(compound)
}

/// Pseudo-elements this engine knows: the legacy four also take one colon (Selectors §4.3).
fn is_pseudo_element(name: &str, double_colon: bool) -> bool {
    match name.to_ascii_lowercase().as_str() {
        "before" | "after" | "first-line" | "first-letter" => true,
        "marker" | "placeholder" | "selection" | "backdrop" | "file-selector-button" => {
            double_colon
        }
        _ => false,
    }
}

/// A pseudo-element ends the selector. Without generated content it matches nothing, but
/// the selector list stays valid: `*, ::before, ::after { box-sizing: border-box }` still
/// applies to `*`.
fn pseudo_element(input: &mut Parser, mut compound: Compound) -> Result<Compound> {
    input.expect_exhausted()?;
    compound.simple.push(Simple::PseudoElement);
    Ok(compound)
}

/// The selector list of `:not()`, `:is()` or `:where()`: pseudo-elements are invalid there.
fn arguments(input: &mut Parser) -> Result<Vec<Selector>> {
    let list = parse_list(input)?;
    let pseudo = |s: &Selector| {
        s.compounds
            .iter()
            .any(|c| c.simple.iter().any(|s| matches!(s, Simple::PseudoElement)))
    };
    if list.iter().any(pseudo) {
        return Err(ParseError::custom(()));
    }
    Ok(list)
}

fn parse_attr(input: &mut Parser) -> Result<Simple> {
    let name = input.expect_ident()?.to_ascii_lowercase();
    if input.is_exhausted() {
        return Ok(Simple::Attr {
            name,
            op: AttrOp::Exists,
            value: String::new(),
        });
    }
    let op = match input.next()?.clone() {
        Token::Delim('=') => AttrOp::Equals,
        Token::IncludeMatch => AttrOp::Includes,
        Token::DashMatch => AttrOp::DashMatch,
        Token::PrefixMatch => AttrOp::Prefix,
        Token::SuffixMatch => AttrOp::Suffix,
        Token::SubstringMatch => AttrOp::Substring,
        _ => return Err(ParseError::unexpected_token()),
    };
    let value = input.expect_ident_or_string()?.to_string();
    // TODO(spec): the `i` / `s` case-sensitivity flags.
    input.expect_exhausted()?;
    Ok(Simple::Attr { name, op, value })
}

fn pseudo_class(name: &str) -> Option<Simple> {
    Some(match name.to_ascii_lowercase().as_str() {
        "link" | "any-link" => Simple::AnyLink,
        "root" => Simple::Root,
        "first-child" => Simple::FirstChild,
        "last-child" => Simple::LastChild,
        "only-child" => Simple::OnlyChild,
        "empty" => Simple::Empty,
        "visited" | "hover" | "active" | "focus" | "focus-visible" | "focus-within" | "target" => {
            Simple::Never
        }
        _ => return None,
    })
}

fn functional_pseudo_class(name: &str, input: &mut Parser) -> Result<Simple> {
    let nth = |last, of_type, i: &mut Parser| {
        // TODO(spec): `:nth-child(An+B of S)`.
        let (a, b) = cssparser::parse_nth(i)?;
        i.expect_exhausted()?;
        Ok(Simple::Nth {
            a,
            b,
            last,
            of_type,
        })
    };
    match name.to_ascii_lowercase().as_str() {
        "nth-child" => nth(false, false, input),
        "nth-last-child" => nth(true, false, input),
        "nth-of-type" => nth(false, true, input),
        "nth-last-of-type" => nth(true, true, input),
        "not" => Ok(Simple::Not(arguments(input)?)),
        // TODO(spec): forgiving selector lists (an invalid argument is dropped, not fatal).
        "is" | "matches" | "-webkit-any" => Ok(Simple::Is(arguments(input)?, false)),
        "where" => Ok(Simple::Is(arguments(input)?, true)),
        _ => Err(ParseError::custom(())),
    }
}

impl Compound {
    fn specificity(&self) -> u32 {
        let types = u32::from(self.tag.is_some());
        let max = |list: &[Selector]| list.iter().map(|s| s.specificity).max().unwrap_or(0);
        self.simple
            .iter()
            .map(|s| match s {
                Simple::Id(_) => 1 << 20,
                Simple::Not(list) | Simple::Is(list, false) => max(list),
                Simple::Is(_, true) => 0,
                _ => 1 << 10,
            })
            .fold(types, u32::saturating_add)
    }

    fn matches(&self, doc: &Document, el: NodeId) -> bool {
        let Some((name, _)) = doc.element(el) else {
            return false;
        };
        if self.tag.as_ref().is_some_and(|tag| &*name.local != tag) {
            return false;
        }
        self.simple.iter().all(|simple| match simple {
            Simple::Id(id) => doc.attr(el, "id") == Some(id),
            Simple::Class(class) => doc
                .attr(el, "class")
                .is_some_and(|v| v.split_ascii_whitespace().any(|c| c == class)),
            Simple::Attr { name, op, value } => {
                doc.attr(el, name).is_some_and(|v| op.matches(v, value))
            }
            Simple::AnyLink => {
                matches!(&*name.local, "a" | "area") && doc.attr(el, "href").is_some()
            }
            Simple::Root => doc.nodes[el].parent == Some(DOCUMENT),
            Simple::FirstChild => prev_elements(doc, el).next().is_none(),
            Simple::LastChild => next_elements(doc, el).next().is_none(),
            Simple::OnlyChild => {
                prev_elements(doc, el).next().is_none() && next_elements(doc, el).next().is_none()
            }
            Simple::Empty => doc.nodes[el]
                .children
                .iter()
                .all(|&c| matches!(doc.nodes[c].data, dom::NodeData::Comment(_))),
            &Simple::Nth {
                a,
                b,
                last,
                of_type,
            } => {
                let same = |s: &NodeId| !of_type || doc.tag(*s) == Some(&*name.local);
                let before = if last {
                    next_elements(doc, el).filter(same).count()
                } else {
                    prev_elements(doc, el).filter(same).count()
                };
                // Is there an n >= 0 with a*n + b == position (1-based)?
                let position = before as i64 + 1;
                let (a, b) = (i64::from(a), i64::from(b));
                match a {
                    0 => position == b,
                    _ => (position - b) % a == 0 && (position - b) / a >= 0,
                }
            }
            Simple::Not(list) => !list.iter().any(|s| s.matches(doc, el)),
            Simple::Is(list, _) => list.iter().any(|s| s.matches(doc, el)),
            Simple::Never | Simple::PseudoElement => false,
        })
    }
}

impl AttrOp {
    fn matches(self, actual: &str, value: &str) -> bool {
        match self {
            AttrOp::Exists => true,
            AttrOp::Equals => actual == value,
            AttrOp::Includes => actual.split_ascii_whitespace().any(|w| w == value),
            AttrOp::DashMatch => {
                actual == value
                    || actual
                        .strip_prefix(value)
                        .is_some_and(|rest| rest.starts_with('-'))
            }
            // Empty values never match for these three.
            AttrOp::Prefix => !value.is_empty() && actual.starts_with(value),
            AttrOp::Suffix => !value.is_empty() && actual.ends_with(value),
            AttrOp::Substring => !value.is_empty() && actual.contains(value),
        }
    }
}

impl Selector {
    pub fn matches(&self, doc: &Document, el: NodeId) -> bool {
        self.matches_at(doc, self.compounds.len() - 1, el)
    }

    /// Right-to-left: does `compounds[i]` match `el`, with everything left of it matching too?
    fn matches_at(&self, doc: &Document, i: usize, el: NodeId) -> bool {
        if !self.compounds[i].matches(doc, el) {
            return false;
        }
        if i == 0 {
            return true;
        }
        let rest = |n: NodeId| self.matches_at(doc, i - 1, n);
        match self.combinators[i - 1] {
            Combinator::Child => doc.parent_element(el).is_some_and(rest),
            Combinator::Descendant => {
                std::iter::successors(doc.parent_element(el), |&p| doc.parent_element(p)).any(rest)
            }
            Combinator::NextSibling => prev_elements(doc, el).next().is_some_and(rest),
            Combinator::SubsequentSibling => prev_elements(doc, el).any(rest),
        }
    }
}

/// Element siblings before `el`, nearest first.
fn prev_elements(doc: &Document, el: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let (siblings, index) = siblings(doc, el);
    siblings[..index]
        .iter()
        .rev()
        .copied()
        .filter(|&s| doc.element(s).is_some())
}

/// Element siblings after `el`, nearest first.
fn next_elements(doc: &Document, el: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let (siblings, index) = siblings(doc, el);
    siblings
        .get(index + 1..)
        .unwrap_or_default()
        .iter()
        .copied()
        .filter(|&s| doc.element(s).is_some())
}

/// `el`'s parent's children and `el`'s index among them (empty for a detached node).
fn siblings(doc: &Document, el: NodeId) -> (&[NodeId], usize) {
    let Some(parent) = doc.nodes[el].parent else {
        return (&[], 0);
    };
    let children = &doc.nodes[parent].children;
    (
        children,
        children.iter().position(|&c| c == el).unwrap_or(0),
    )
}

#[cfg(test)]
mod tests {
    use super::parse_list;

    /// The ids of the elements `selector` matches, and its specificity.
    fn select(selector: &str) -> (Vec<String>, u32) {
        let html = "<ul id=list class=c><li id=a><li id=b class=x><li id=c><li id=d class=x><li id=e></ul>\
                    <p id=p1></p><span id=s1></span><p id=p2></p>";
        let doc = dom::parse(html);
        let list = parse_list(&mut cssparser::Parser::new(selector)).expect(selector);
        let ids = doc
            .descendants(dom::DOCUMENT)
            .filter(|&n| list.iter().any(|s| s.matches(&doc, n)))
            .filter_map(|n| doc.attr(n, "id").map(str::to_string))
            .collect();
        (ids, list[0].specificity)
    }

    fn ids(selector: &str) -> String {
        select(selector).0.join(" ")
    }

    #[test]
    fn structural_pseudo_classes() {
        assert_eq!(ids("li:nth-child(2n)"), "b d");
        assert_eq!(ids("li:nth-child(odd)"), "a c e");
        assert_eq!(ids("li:nth-child(3)"), "c");
        assert_eq!(ids("li:nth-child(-n+2)"), "a b");
        assert_eq!(ids("li:nth-last-child(1)"), "e");
        assert_eq!(ids("li:nth-last-child(-n+2)"), "d e");
        assert_eq!(ids("p:nth-of-type(2)"), "p2");
        assert_eq!(ids("p:nth-last-of-type(2)"), "p1");
        assert_eq!(ids("li:last-child"), "e");
    }

    #[test]
    fn logical_pseudo_classes() {
        assert_eq!(ids("li:not(.x)"), "a c e");
        assert_eq!(ids("li:not(.x, #a)"), "c e");
        assert_eq!(ids(":is(#a, #c)"), "a c");
        assert_eq!(ids("ul :where(.x)"), "b d");
        assert_eq!(
            ids(":not(li):not(ul)").split(' ').count(),
            3,
            "p1 s1 p2 (html etc. have no id)"
        );
        // Specificity: :is/:not take their most specific argument, :where adds nothing.
        assert_eq!(select(":is(#a, .x)").1, 1 << 20);
        assert_eq!(select("li:not(.x)").1, (1 << 10) + 1);
        assert_eq!(select("li:where(#a)").1, 1);
    }

    #[test]
    fn pseudo_elements_match_nothing_but_keep_the_list() {
        let parses = |s| parse_list(&mut cssparser::Parser::new(s)).is_ok();
        // The universal box-sizing reset: the list keeps `*`.
        assert_eq!(ids("#a, :before, ::after"), "a");
        assert_eq!(
            ids("li::before, li:after, p::first-line, p:first-letter"),
            ""
        );
        assert_eq!(ids("input::placeholder, li.x"), "b d");
        // Unknown ones, the newer ones with one colon, and anything after one still drop it.
        assert!(!parses("p::-moz-selection, p"));
        assert!(!parses("p:placeholder"));
        assert!(!parses("p::before.x"));
        assert!(!parses("p::before span"));
        // Not inside `:not()`, where matching nothing would mean matching everything.
        assert!(!parses("li:not(::before)"));
        assert!(!parses("li:not(.x, :after)"));
    }
}
