//! blink/core/html/parser + core/dom: parse and mutate an arena DOM tree.
//!
//! html5ever runs the spec tokenizer and tree builder; [`Sink`] is our `TreeSink`,
//! the equivalent of Blink's `HTMLConstructionSite`, building nodes into [`Document::nodes`].

use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;

use html5ever::interface::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::{
    Attribute as ParsedAttribute, ExpandedName, QualName, TokenizerResult, ns, parse_document,
};

mod mutation;

pub use mutation::DomError;

/// Index into [`Document::nodes`].
pub type NodeId = usize;

/// The document node is always `nodes[0]`.
pub const DOCUMENT: NodeId = 0;

/// How deep the parser nests elements, as in Blink.
const MAX_PARSER_DEPTH: usize = 512;

#[derive(Debug)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub data: NodeData,
}

#[derive(Debug)]
pub struct Attribute {
    pub name: QualName,
    pub value: String,
}

impl From<ParsedAttribute> for Attribute {
    fn from(attr: ParsedAttribute) -> Self {
        Self {
            name: attr.name,
            value: attr.value.to_string(),
        }
    }
}

#[derive(Debug)]
pub enum NodeData {
    Document,
    Doctype {
        name: String,
        public_id: String,
        system_id: String,
    },
    Element {
        name: QualName,
        attrs: Vec<Attribute>,
        /// For `<template>`: the fragment holding its contents.
        template_contents: Option<NodeId>,
    },
    Text(String),
    Comment(String),
    /// A `<template>`'s contents. Not attached to the main tree.
    Fragment,
}

#[derive(Debug)]
pub struct Document {
    pub nodes: Vec<Node>,
    pub quirks_mode: QuirksMode,
    version: u64,
    sheets_version: u64,
}

/// Parse a whole HTML document.
pub fn parse(html: &str) -> Document {
    parse_document(Sink::default(), Default::default()).one(html)
}

/// Pause at each script end tag so the host can run it against the partial tree.
pub fn parse_with_scripts(
    html: &str,
    mut run: impl FnMut(&Rc<RefCell<Document>>, NodeId),
) -> Rc<RefCell<Document>> {
    let sink = Sink::default();
    let doc = Rc::clone(&sink.doc);
    let parser = parse_document(sink, Default::default());
    parser.input_buffer.push_back(html.into());
    loop {
        match parser.tokenizer.feed(&parser.input_buffer) {
            // TODO(spec): document.write needs an insertion point in the tokenizer input.
            TokenizerResult::Script(node) => run(&doc, node.id),
            TokenizerResult::Done => break,
            TokenizerResult::EncodingIndicator(_) => {}
        }
    }
    parser.tokenizer.end();
    doc
}

impl Document {
    /// Name and attributes, if `id` is an element.
    pub fn element(&self, id: NodeId) -> Option<(&QualName, &[Attribute])> {
        match &self.nodes[id].data {
            NodeData::Element { name, attrs, .. } => Some((name, attrs)),
            _ => None,
        }
    }

    /// Local name, if `id` is an element.
    pub fn tag(&self, id: NodeId) -> Option<&str> {
        self.element(id).map(|(name, _)| &*name.local)
    }

    /// Whether an element belongs to the HTML namespace.
    pub fn is_html_element(&self, id: NodeId) -> bool {
        self.element(id)
            .is_some_and(|(name, _)| name.ns == ns!(html))
    }

    /// Value of attribute `name` (no namespace) on element `id`.
    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        let (_, attrs) = self.element(id)?;
        attrs
            .iter()
            .find(|a| a.name.ns == ns!() && &*a.name.local == name)
            .map(|a| a.value.as_str())
    }

    /// Parent, if it is an element.
    pub fn parent_element(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].parent.filter(|&p| self.element(p).is_some())
    }

    /// `id` and everything under it, in tree order. Template contents are not included.
    pub fn descendants(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut stack = vec![id];
        std::iter::from_fn(move || {
            let next = stack.pop()?;
            stack.extend(self.nodes[next].children.iter().rev());
            Some(next)
        })
    }

    /// Concatenated text of all text nodes under `id`.
    pub fn text_content(&self, id: NodeId) -> String {
        self.descendants(id)
            .filter_map(|n| match &self.nodes[n].data {
                NodeData::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// The tree in html5lib-tests tree-construction format, as Chromium's parser tests use.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        for &child in &self.nodes[DOCUMENT].children {
            self.dump_node(child, 0, &mut out);
        }
        out
    }

    fn dump_node(&self, id: NodeId, depth: usize, out: &mut String) {
        let pad = "  ".repeat(depth);
        match &self.nodes[id].data {
            NodeData::Doctype {
                name,
                public_id,
                system_id,
            } => {
                if public_id.is_empty() && system_id.is_empty() {
                    writeln!(out, "| {pad}<!DOCTYPE {name}>")
                } else {
                    writeln!(
                        out,
                        "| {pad}<!DOCTYPE {name} \"{public_id}\" \"{system_id}\">"
                    )
                }
            }
            NodeData::Element {
                name,
                attrs,
                template_contents,
            } => {
                let prefix = if name.ns == ns!(svg) {
                    "svg "
                } else if name.ns == ns!(mathml) {
                    "math "
                } else {
                    ""
                };
                writeln!(out, "| {pad}<{prefix}{}>", name.local).unwrap();
                let mut attrs: Vec<_> = attrs
                    .iter()
                    .map(|a| (a.name.local.to_string(), a.value.to_string()))
                    .collect();
                attrs.sort();
                for (key, value) in attrs {
                    writeln!(out, "| {pad}  {key}=\"{value}\"").unwrap();
                }
                if let Some(contents) = *template_contents {
                    writeln!(out, "| {pad}  content").unwrap();
                    for &child in &self.nodes[contents].children {
                        self.dump_node(child, depth + 2, out);
                    }
                }
                Ok(())
            }
            NodeData::Text(text) => writeln!(out, "| {pad}\"{text}\""),
            NodeData::Comment(text) => writeln!(out, "| {pad}<!-- {text} -->"),
            NodeData::Document | NodeData::Fragment => Ok(()),
        }
        .unwrap();
        for &child in &self.nodes[id].children {
            self.dump_node(child, depth + 1, out);
        }
    }

    fn push(&mut self, data: NodeData) -> NodeId {
        self.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            data,
        });
        self.nodes.len() - 1
    }

    /// Whether `node` is `other` or one of its ancestors.
    fn is_inclusive_ancestor(&self, node: NodeId, other: NodeId) -> bool {
        std::iter::successors(Some(other), |&n| self.nodes[n].parent).any(|n| n == node)
    }

    /// The number of ancestors `id` has.
    fn depth(&self, id: NodeId) -> usize {
        std::iter::successors(self.nodes[id].parent, |&n| self.nodes[n].parent).count()
    }

    fn detach(&mut self, id: NodeId) {
        if let Some(parent) = self.nodes[id].parent.take() {
            self.nodes[parent].children.retain(|&c| c != id);
        }
    }

    /// Index of `before` among `parent`'s children, or the end.
    fn index_in(&self, parent: NodeId, before: Option<NodeId>) -> usize {
        let children = &self.nodes[parent].children;
        before
            .and_then(|b| children.iter().position(|&c| c == b))
            .unwrap_or(children.len())
    }

    /// Insert into `parent` before `before` (or at the end). Text merges into a preceding
    /// text node, as the spec's "insert a character" requires.
    fn insert(
        &mut self,
        mut parent: NodeId,
        mut before: Option<NodeId>,
        child: NodeOrText<Handle>,
    ) {
        let id = match child {
            NodeOrText::AppendNode(handle) => {
                // A script paused at `</script>` can move nodes the parser still holds;
                // inserting a node into its own subtree would make a cycle. Blink ignores
                // the insertion the same way.
                if self.is_inclusive_ancestor(handle.id, parent) {
                    return;
                }
                // Like Blink's kMaximumHTMLParserDOMTreeDepth: past the cap, elements
                // become siblings instead of children. TODO(spec): script-built trees.
                if self.depth(parent) >= MAX_PARSER_DEPTH
                    && let Some(grandparent) = self.nodes[parent].parent
                {
                    (parent, before) = (grandparent, None);
                }
                self.detach(handle.id);
                handle.id
            }
            NodeOrText::AppendText(text) => {
                let index = self.index_in(parent, before);
                if let Some(prev) = index.checked_sub(1).map(|i| self.nodes[parent].children[i])
                    && let NodeData::Text(existing) = &mut self.nodes[prev].data
                {
                    existing.push_str(&text);
                    return;
                }
                self.push(NodeData::Text(text.to_string()))
            }
        };
        let index = self.index_in(parent, before);
        self.attach(parent, id, index);
    }

    fn attach(&mut self, parent: NodeId, id: NodeId, index: usize) {
        self.nodes[id].parent = Some(parent);
        self.nodes[parent].children.insert(index, id);
    }
}

/// html5ever's handle to a node. Elements carry their name so `elem_name` can lend it
/// without borrowing the `RefCell`.
#[derive(Clone)]
struct Handle {
    id: NodeId,
    name: Option<Rc<QualName>>,
}

impl Handle {
    fn node(id: NodeId) -> Self {
        Handle { id, name: None }
    }
}

struct Sink {
    doc: Rc<RefCell<Document>>,
}

impl Default for Sink {
    fn default() -> Self {
        let mut doc = Document {
            nodes: Vec::new(),
            quirks_mode: QuirksMode::NoQuirks,
            version: 0,
            sheets_version: 0,
        };
        doc.push(NodeData::Document);
        Sink {
            doc: Rc::new(RefCell::new(doc)),
        }
    }
}

impl TreeSink for Sink {
    type Handle = Handle;
    type Output = Document;
    type ElemName<'a> = ExpandedName<'a>;

    fn finish(self) -> Document {
        Rc::try_unwrap(self.doc).unwrap().into_inner()
    }

    // Browsers recover from parse errors silently; so do we.
    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Handle {
        Handle::node(DOCUMENT)
    }

    fn elem_name<'a>(&'a self, target: &'a Handle) -> ExpandedName<'a> {
        target
            .name
            .as_ref()
            .expect("elem_name called on a non-element")
            .expanded()
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<ParsedAttribute>,
        flags: ElementFlags,
    ) -> Handle {
        let mut doc = self.doc.borrow_mut();
        let template_contents = flags.template.then(|| doc.push(NodeData::Fragment));
        let id = doc.push(NodeData::Element {
            name: name.clone(),
            attrs: attrs.into_iter().map(Attribute::from).collect(),
            template_contents,
        });
        Handle {
            id,
            name: Some(Rc::new(name)),
        }
    }

    fn create_comment(&self, text: StrTendril) -> Handle {
        Handle::node(
            self.doc
                .borrow_mut()
                .push(NodeData::Comment(text.to_string())),
        )
    }

    // Processing instructions exist only in XML; the HTML parser never makes one.
    fn create_pi(&self, _target: StrTendril, data: StrTendril) -> Handle {
        self.create_comment(data)
    }

    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        self.doc.borrow_mut().insert(parent.id, None, child);
    }

    fn append_based_on_parent_node(
        &self,
        element: &Handle,
        prev_element: &Handle,
        child: NodeOrText<Handle>,
    ) {
        if self.doc.borrow().nodes[element.id].parent.is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        public_id: StrTendril,
        system_id: StrTendril,
    ) {
        let mut doc = self.doc.borrow_mut();
        let id = doc.push(NodeData::Doctype {
            name: name.to_string(),
            public_id: public_id.to_string(),
            system_id: system_id.to_string(),
        });
        doc.insert(DOCUMENT, None, NodeOrText::AppendNode(Handle::node(id)));
    }

    fn get_template_contents(&self, target: &Handle) -> Handle {
        match self.doc.borrow().nodes[target.id].data {
            NodeData::Element {
                template_contents: Some(id),
                ..
            } => Handle::node(id),
            _ => panic!("get_template_contents called on a non-template"),
        }
    }

    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        x.id == y.id
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.doc.borrow_mut().quirks_mode = mode;
    }

    fn append_before_sibling(&self, sibling: &Handle, new_node: NodeOrText<Handle>) {
        let mut doc = self.doc.borrow_mut();
        // A script may have removed the sibling the parser remembers.
        let Some(parent) = doc.nodes[sibling.id].parent else {
            return;
        };
        doc.insert(parent, Some(sibling.id), new_node);
    }

    fn add_attrs_if_missing(&self, target: &Handle, attrs: Vec<ParsedAttribute>) {
        if let NodeData::Element {
            attrs: existing, ..
        } = &mut self.doc.borrow_mut().nodes[target.id].data
        {
            for attr in attrs {
                if !existing.iter().any(|e| e.name == attr.name) {
                    existing.push(attr.into());
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &Handle) {
        self.doc.borrow_mut().detach(target.id);
    }

    fn reparent_children(&self, node: &Handle, new_parent: &Handle) {
        let mut doc = self.doc.borrow_mut();
        let children = std::mem::take(&mut doc.nodes[node.id].children);
        // A child that holds `new_parent` (moved there by a script) stays put: no cycles.
        let (stay, moving): (Vec<_>, Vec<_>) = children
            .into_iter()
            .partition(|&child| doc.is_inclusive_ancestor(child, new_parent.id));
        for &child in &moving {
            doc.nodes[child].parent = Some(new_parent.id);
        }
        doc.nodes[node.id].children = stay;
        doc.nodes[new_parent.id].children.extend(moving);
    }
}

#[cfg(test)]
#[test]
fn scripts_pause_with_the_partial_tree() {
    let html = "<!doctype html><p id=before>Before</p><script>first</script>+                <p id=later>Later</p><script>second</script><p id=last>Last";
    let mut scripts = Vec::new();
    let doc = parse_with_scripts(html, |doc, script| {
        let doc = doc.borrow_mut();
        assert!(doc.get_element_by_id("before").is_some());
        assert_eq!(
            doc.get_element_by_id("later").is_some(),
            !scripts.is_empty()
        );
        assert!(doc.get_element_by_id("last").is_none());
        scripts.push(doc.text_content(script));
    });
    assert_eq!(scripts, ["first", "second"]);
    assert_eq!(doc.borrow().dump(), parse(html).dump());
}

#[cfg(test)]
#[test]
fn parser_caps_tree_depth_like_blink() {
    let html = "<div>".repeat(2000);
    let doc = parse(&html);
    let depth = (0..doc.nodes.len()).map(|id| doc.depth(id)).max().unwrap();
    assert_eq!(depth, MAX_PARSER_DEPTH);
    // Every div is kept: past the cap they become siblings.
    let divs = (0..doc.nodes.len())
        .filter(|&id| doc.tag(id) == Some("div"))
        .count();
    assert_eq!(divs, 2000);
}
