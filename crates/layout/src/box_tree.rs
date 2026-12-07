//! The box tree: which boxes the styled DOM generates (Blink's `LayoutObject` tree).
//!
//! Block-level elements become [`BlockBox`]es. An inline element's text joins the surrounding
//! paragraph with its style, between `Open` and `Close` marks for its margins, borders,
//! padding and background. Inline-block, -flex and -grid elements are atomic inlines: boxes
//! laid out on their own and placed on a line like a glyph. A block container
//! holding both blocks and inline content wraps each inline run in an anonymous block.
//! Absolutely positioned and fixed elements are out of flow: they go on the nearest box's
//! `out_of_flow` list and are laid out once their containing block is.

use dom::{DOCUMENT, Document, NodeData, NodeId};
use style::{ComputedStyle, Display, Position, WhiteSpace};

pub struct BlockBox {
    /// The element, or `None` for an anonymous block.
    pub node: Option<NodeId>,
    /// Whose style applies: `node`, or the parent of an anonymous block.
    pub style_node: NodeId,
    pub content: Content,
    /// Out-of-flow boxes, each with the index of the in-flow child box it comes before (for
    /// its static position).
    pub out_of_flow: Vec<(usize, BlockBox)>,
}

impl BlockBox {
    /// The boxes in this one: blocks, flex or grid items, or atomic inlines.
    pub fn children(&self) -> impl Iterator<Item = &BlockBox> {
        let (boxes, items) = match &self.content {
            Content::Blocks(c) | Content::Items(c) => (&c[..], &[][..]),
            Content::Inline(items) => (&[][..], &items[..]),
        };
        let atomics = items.iter().filter_map(|i| match i {
            InlineItem::Atomic(b) => Some(b),
            _ => None,
        });
        boxes.iter().chain(atomics)
    }
}

pub enum Content {
    Blocks(Vec<BlockBox>),
    /// An inline formatting context: a paragraph.
    Inline(Vec<InlineItem>),
    /// A flex or grid container's items.
    Items(Vec<BlockBox>),
}

pub enum InlineItem {
    /// Text, styled like element `style`.
    Text {
        text: String,
        style: NodeId,
    },
    /// A forced line break (`<br>`).
    LineBreak {
        style: NodeId,
    },
    /// The start and end of inline element `el`'s box.
    Open {
        el: NodeId,
    },
    Close {
        el: NodeId,
    },
    /// An atomic inline: inline-block, inline-flex, inline-grid.
    Atomic(BlockBox),
}

enum Child {
    Block(BlockBox),
    Inline(InlineItem),
    OutOfFlow(BlockBox),
}

fn out_of_flow(style: &ComputedStyle) -> bool {
    matches!(style.position, Position::Absolute | Position::Fixed)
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
    let display = styles[el].as_ref().map(|s| s.display);
    let mut oof = Vec::new();
    let content = match display {
        Some(Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid) => {
            let (mut items, mut run) = (Vec::new(), Vec::new());
            collect_items(doc, styles, el, el, &mut items, &mut run, &mut oof);
            flush(&mut run, &mut items, el, styles);
            Content::Items(items)
        }
        _ => {
            let mut children = Vec::new();
            collect(doc, styles, el, &mut children);
            content(children, el, styles, &mut oof)
        }
    };
    BlockBox {
        node: Some(el),
        style_node: el,
        content,
        out_of_flow: oof,
    }
}

/// A flex or grid container's items: each child element, whatever its display (they are
/// blockified), and each run of text, wrapped in an anonymous item.
/// TODO(spec): absolutely positioned children are not items (phase 5c); `order`.
fn collect_items(
    doc: &Document,
    styles: &[Option<ComputedStyle>],
    container: NodeId,
    parent: NodeId,
    items: &mut Vec<BlockBox>,
    run: &mut Vec<InlineItem>,
    oof: &mut Vec<(usize, BlockBox)>,
) {
    for &child in &doc.nodes[parent].children {
        match &doc.nodes[child].data {
            NodeData::Text(text) => run.push(InlineItem::Text {
                text: text.clone(),
                style: parent,
            }),
            NodeData::Element { .. } => match styles[child].as_ref().map(|s| s.display) {
                None | Some(Display::None) => {}
                Some(Display::Contents) => {
                    collect_items(doc, styles, container, child, items, run, oof)
                }
                // TODO(spec): the static position of an abspos child of a flex container.
                Some(_) if styles[child].as_ref().is_some_and(out_of_flow) => {
                    oof.push((0, block(doc, styles, child)))
                }
                Some(_) => {
                    flush(run, items, container, styles);
                    items.push(block(doc, styles, child));
                }
            },
            _ => {}
        }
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
                if out_of_flow(style) {
                    out.push(Child::OutOfFlow(block(doc, styles, child)));
                } else if is_block_level(style.display) {
                    out.push(Child::Block(block(doc, styles, child)));
                } else if doc.tag(child) == Some("br") {
                    out.push(Child::Inline(InlineItem::LineBreak { style: child }));
                } else if style.display == Display::Inline {
                    out.push(Child::Inline(InlineItem::Open { el: child }));
                    collect(doc, styles, child, out);
                    out.push(Child::Inline(InlineItem::Close { el: child }));
                } else if style.display == Display::Contents {
                    collect(doc, styles, child, out);
                } else {
                    // TODO(spec): inline tables are laid out as inline blocks.
                    let atomic = InlineItem::Atomic(block(doc, styles, child));
                    out.push(Child::Inline(atomic));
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

fn content(
    children: Vec<Child>,
    el: NodeId,
    styles: &[Option<ComputedStyle>],
    oof: &mut Vec<(usize, BlockBox)>,
) -> Content {
    if !children.iter().any(|c| matches!(c, Child::Block(_))) {
        // TODO(spec): an out-of-flow box in a paragraph statically sits where its text
        // would; it is put at the paragraph's start.
        let items = children.into_iter().filter_map(|c| match c {
            Child::Inline(item) => Some(item),
            Child::OutOfFlow(b) => {
                oof.push((0, b));
                None
            }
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
            // Within an inline run: before the anonymous block the run becomes.
            Child::OutOfFlow(b) => oof.push((blocks.len(), b)),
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
        InlineItem::LineBreak { .. } | InlineItem::Atomic(_) => false,
        // TODO(spec): an empty inline box with padding or borders still makes a line.
        InlineItem::Open { .. } | InlineItem::Close { .. } => true,
    });
    if !blank {
        blocks.push(BlockBox {
            node: None,
            style_node: el,
            content: Content::Inline(items),
            out_of_flow: Vec::new(),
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
