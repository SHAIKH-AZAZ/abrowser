//! The box tree: which boxes the styled DOM generates (Blink's `LayoutObject` tree).
//!
//! Block-level elements become [`BlockBox`]es. Inline-level elements generate no box of their
//! own yet: their text joins the surrounding paragraph with their style. A block container
//! holding both blocks and inline content wraps each inline run in an anonymous block.

use dom::{DOCUMENT, Document, NodeData, NodeId};
use style::{ComputedStyle, Display, WhiteSpace};

pub struct BlockBox {
    /// The element, or `None` for an anonymous block.
    pub node: Option<NodeId>,
    /// Whose style applies: `node`, or the parent of an anonymous block.
    pub style_node: NodeId,
    pub content: Content,
}

pub enum Content {
    Blocks(Vec<BlockBox>),
    /// An inline formatting context: a paragraph.
    Inline(Vec<InlineItem>),
}

pub enum InlineItem {
    /// Text, styled like element `style`.
    Text { text: String, style: NodeId },
    /// A forced line break (`<br>`).
    LineBreak { style: NodeId },
}

enum Child {
    Block(BlockBox),
    Inline(InlineItem),
}

/// The root element's box, if it generates one.
pub fn build(doc: &Document, styles: &[Option<ComputedStyle>]) -> Option<BlockBox> {
    let root = doc.nodes[DOCUMENT]
        .children
        .iter()
        .copied()
        .find(|&n| doc.element(n).is_some())?;
    (styles[root].as_ref()?.display != Display::None).then(|| block(doc, styles, root))
}

fn block(doc: &Document, styles: &[Option<ComputedStyle>], el: NodeId) -> BlockBox {
    let mut children = Vec::new();
    collect(doc, styles, el, &mut children);
    BlockBox {
        node: Some(el),
        style_node: el,
        content: content(children, el, styles),
    }
}

/// `parent`'s children in tree order. Inline-level elements are transparent.
fn collect(doc: &Document, styles: &[Option<ComputedStyle>], parent: NodeId, out: &mut Vec<Child>) {
    for &child in &doc.nodes[parent].children {
        match &doc.nodes[child].data {
            NodeData::Text(text) => out.push(Child::Inline(InlineItem::Text {
                text: text.clone(),
                style: parent,
            })),
            NodeData::Element { .. } => {
                let Some(style) = &styles[child] else {
                    continue;
                };
                if style.display == Display::None {
                    continue;
                }
                if is_block_level(style.display) {
                    out.push(Child::Block(block(doc, styles, child)));
                } else if doc.tag(child) == Some("br") {
                    out.push(Child::Inline(InlineItem::LineBreak { style: child }));
                } else {
                    // TODO(spec): inline-block, inline-flex and replaced elements (img)
                    // need atomic inline boxes; their contents flow inline for now.
                    collect(doc, styles, child, out);
                }
            }
            _ => {}
        }
    }
}

/// TODO(spec): list items, tables, flex and grid are laid out as plain blocks for now.
fn is_block_level(display: Display) -> bool {
    !matches!(
        display,
        Display::Inline
            | Display::InlineBlock
            | Display::InlineFlex
            | Display::InlineGrid
            | Display::InlineTable
            | Display::Contents
            | Display::None
    )
}

fn content(children: Vec<Child>, el: NodeId, styles: &[Option<ComputedStyle>]) -> Content {
    if children.iter().all(|c| matches!(c, Child::Inline(_))) {
        let items = children.into_iter().filter_map(|c| match c {
            Child::Inline(item) => Some(item),
            Child::Block(_) => None,
        });
        return Content::Inline(items.collect());
    }
    let mut blocks = Vec::new();
    let mut run = Vec::new();
    for child in children {
        match child {
            Child::Inline(item) => run.push(item),
            Child::Block(b) => {
                flush(&mut run, &mut blocks, el, styles);
                blocks.push(b);
            }
        }
    }
    flush(&mut run, &mut blocks, el, styles);
    Content::Blocks(blocks)
}

/// Wrap an inline run in an anonymous block, unless it is only collapsible white space.
fn flush(
    run: &mut Vec<InlineItem>,
    blocks: &mut Vec<BlockBox>,
    el: NodeId,
    styles: &[Option<ComputedStyle>],
) {
    let items = std::mem::take(run);
    let blank = items.iter().all(|item| match item {
        InlineItem::Text { text, style } => {
            collapses_spaces(
                styles[*style]
                    .as_ref()
                    .map_or(WhiteSpace::Normal, |s| s.white_space),
            ) && text.chars().all(is_space)
        }
        InlineItem::LineBreak { .. } => false,
    });
    if !blank {
        blocks.push(BlockBox {
            node: None,
            style_node: el,
            content: Content::Inline(items),
        });
    }
}

pub fn collapses_spaces(ws: WhiteSpace) -> bool {
    matches!(
        ws,
        WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine
    )
}

/// CSS document white space.
pub fn is_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0c')
}
