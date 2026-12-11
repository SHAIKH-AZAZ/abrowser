//! DOM Standard §4.2.3 tree mutations and §4.9 attribute changes.

use std::borrow::Cow;

use html5ever::{QualName, ns};

use crate::{Attribute, DOCUMENT, Document, NodeData, NodeId};

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomError {
    HierarchyRequest,
    NotFound,
    InvalidCharacter,
}

impl Document {
    /// Revision of tree, attribute and character data mutations, including detached nodes.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Revision of connected mutations that can affect author stylesheets.
    pub fn sheets_version(&self) -> u64 {
        self.sheets_version
    }

    /// DOM §4.5 `createElement` for an HTML document.
    pub fn create_element(&mut self, local: &str) -> Result<NodeId, DomError> {
        if !valid_element_name(local) {
            return Err(DomError::InvalidCharacter);
        }
        let local = local.to_ascii_lowercase();
        let template_contents = (local == "template").then(|| self.push(NodeData::Fragment));
        Ok(self.push(NodeData::Element {
            name: QualName::new(None, ns!(html), local.into()),
            attrs: Vec::new(),
            template_contents,
        }))
    }

    /// DOM §4.5 `createTextNode`.
    pub fn create_text(&mut self, data: &str) -> NodeId {
        self.push(NodeData::Text(data.into()))
    }

    /// DOM §4.5 `createComment`.
    pub fn create_comment(&mut self, data: &str) -> NodeId {
        self.push(NodeData::Comment(data.into()))
    }

    /// DOM §4.2.3 append.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), DomError> {
        self.insert_before(parent, child, None)
    }

    /// DOM §4.2.3 pre-insert. Existing children move without changing their IDs.
    pub fn insert_before(
        &mut self,
        parent: NodeId,
        child: NodeId,
        reference: Option<NodeId>,
    ) -> Result<(), DomError> {
        let parent_node = &self.nodes[parent];
        if !matches!(
            parent_node.data,
            NodeData::Document | NodeData::Element { .. } | NodeData::Fragment
        ) || self.would_create_cycle(parent, child)
        {
            return Err(DomError::HierarchyRequest);
        }
        let index = self.index_in(parent, reference);
        if reference.is_some() && parent_node.children.get(index).copied() != reference {
            return Err(DomError::NotFound);
        }
        if reference == Some(child) {
            return Ok(());
        }

        let child_node = &self.nodes[child];
        // TODO(spec): splice in the children of a fragment and support replaceChild.
        match (&parent_node.data, &child_node.data) {
            (_, NodeData::Document | NodeData::Fragment)
            | (NodeData::Document, NodeData::Text(_)) => return Err(DomError::HierarchyRequest),
            (NodeData::Document, NodeData::Element { .. }) => {
                if parent_node.children.iter().enumerate().any(|(i, &id)| {
                    matches!(self.nodes[id].data, NodeData::Element { .. })
                        || (i >= index && matches!(self.nodes[id].data, NodeData::Doctype { .. }))
                }) {
                    return Err(DomError::HierarchyRequest);
                }
            }
            (NodeData::Document, NodeData::Doctype { .. }) => {
                if parent_node.children.iter().enumerate().any(|(i, &id)| {
                    matches!(self.nodes[id].data, NodeData::Doctype { .. })
                        || (i < index && matches!(self.nodes[id].data, NodeData::Element { .. }))
                }) {
                    return Err(DomError::HierarchyRequest);
                }
            }
            (_, NodeData::Doctype { .. }) => return Err(DomError::HierarchyRequest),
            _ => {}
        }
        if index
            .checked_sub(1)
            .and_then(|i| parent_node.children.get(i))
            == Some(&child)
        {
            return Ok(());
        }

        let sheets_changed = child_node
            .parent
            .is_some_and(|old| self.tree_affects_sheets(old, child))
            || self.tree_affects_sheets(parent, child);
        self.detach(child);
        let index = self.index_in(parent, reference);
        self.attach(parent, child, index);
        self.record_mutation(sheets_changed);
        Ok(())
    }

    /// DOM §4.2.3 pre-remove. The detached subtree stays in the arena.
    pub fn remove_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), DomError> {
        if self
            .nodes
            .get(child)
            .is_none_or(|node| node.parent != Some(parent))
        {
            return Err(DomError::NotFound);
        }
        let sheets_changed = self.tree_affects_sheets(parent, child);
        self.detach(child);
        self.record_mutation(sheets_changed);
        Ok(())
    }

    /// DOM §4.9 `getAttribute`, using the qualified name and HTML ASCII case folding.
    pub fn get_attribute(&self, el: NodeId, name: &str) -> Option<&str> {
        let (element, attrs) = self.element(el)?;
        let name = attribute_name(element, name);
        attrs
            .iter()
            .find(|attr| matches_name(&attr.name, &name))
            .map(|attr| attr.value.as_str())
    }

    /// DOM §4.9 `setAttribute`. Reuse an existing attribute's position.
    pub fn set_attribute(&mut self, el: NodeId, name: &str, value: &str) -> Result<(), DomError> {
        if name.is_empty() || name.bytes().any(|b| forbidden_name_byte(b) || b == b'=') {
            return Err(DomError::InvalidCharacter);
        }
        let NodeData::Element {
            name: element,
            attrs,
            ..
        } = &mut self.nodes[el].data
        else {
            return Err(DomError::HierarchyRequest);
        };
        let name = attribute_name(element, name);
        if let Some(attr) = attrs
            .iter_mut()
            .find(|attr| matches_name(&attr.name, &name))
        {
            if attr.value == value {
                return Ok(());
            }
            value.clone_into(&mut attr.value);
        } else {
            attrs.push(Attribute {
                name: QualName::new(None, ns!(), name.as_ref().into()),
                value: value.into(),
            });
        }
        self.record_mutation(self.attribute_affects_sheets(el, &name));
        Ok(())
    }

    /// DOM §4.9 `removeAttribute`.
    pub fn remove_attribute(&mut self, el: NodeId, name: &str) {
        let NodeData::Element {
            name: element,
            attrs,
            ..
        } = &mut self.nodes[el].data
        else {
            return;
        };
        let name = attribute_name(element, name);
        if let Some(index) = attrs
            .iter()
            .position(|attr| matches_name(&attr.name, &name))
        {
            attrs.remove(index);
            self.record_mutation(self.attribute_affects_sheets(el, &name));
        }
    }

    /// DOM §4.4 `textContent` setter and §4.2.3 string replace all.
    pub fn set_text_content(&mut self, node: NodeId, text: &str) {
        let sheets_changed = match &mut self.nodes[node].data {
            NodeData::Element { .. } | NodeData::Fragment => {
                let children = &self.nodes[node].children;
                if children.is_empty() && text.is_empty() {
                    return;
                }
                let sheets_changed = self.is_connected(node)
                    && (self.within_style(node)
                        || children.iter().any(|&id| self.contains_sheet(id)));
                for id in std::mem::take(&mut self.nodes[node].children) {
                    self.nodes[id].parent = None;
                }
                if !text.is_empty() {
                    let id = self.create_text(text);
                    self.attach(node, id, 0);
                }
                sheets_changed
            }
            NodeData::Text(data) | NodeData::Comment(data) => {
                if data == text {
                    return;
                }
                text.clone_into(data);
                matches!(self.nodes[node].data, NodeData::Text(_))
                    && self.is_connected(node)
                    && self.within_style(node)
            }
            NodeData::Document | NodeData::Doctype { .. } => return,
        };
        self.record_mutation(sheets_changed);
    }

    /// DOM §4.2.1 connectedness in this document's tree.
    pub fn is_connected(&self, id: NodeId) -> bool {
        self.ancestors(id).any(|node| node == DOCUMENT)
    }

    /// DOM §4.3 `getElementById`, in tree order.
    pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        self.descendants(DOCUMENT)
            .find(|&el| self.attr(el, "id") == Some(id))
    }

    fn ancestors(&self, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(Some(node), |&id| self.nodes[id].parent)
    }

    fn would_create_cycle(&self, parent: NodeId, child: NodeId) -> bool {
        let mut ancestors = std::iter::successors(Some(parent), |&id| {
            self.nodes[id].parent.or_else(|| {
                if !matches!(self.nodes[id].data, NodeData::Fragment) {
                    return None;
                }
                // Fragment hosts use the template's forward link, outside the connected tree.
                self.nodes.iter().position(|node| {
                    matches!(node.data, NodeData::Element { template_contents: Some(fragment), .. } if fragment == id)
                })
            })
        });
        ancestors.any(|id| id == child)
    }

    fn record_mutation(&mut self, sheets_changed: bool) {
        self.version += 1;
        self.sheets_version += u64::from(sheets_changed);
    }

    fn within_style(&self, node: NodeId) -> bool {
        self.ancestors(node).any(|id| self.tag(id) == Some("style"))
    }

    fn contains_sheet(&self, node: NodeId) -> bool {
        self.descendants(node)
            .any(|id| matches!(self.tag(id), Some("style" | "link")))
    }

    fn tree_affects_sheets(&self, parent: NodeId, child: NodeId) -> bool {
        self.is_connected(parent) && (self.within_style(parent) || self.contains_sheet(child))
    }

    fn attribute_affects_sheets(&self, el: NodeId, name: &str) -> bool {
        matches!(
            (self.tag(el), name),
            (Some("link"), "rel" | "href" | "media") | (Some("style"), "media")
        ) && self.is_connected(el)
    }
}

/// DOM §1.4 valid element local name.
fn valid_element_name(name: &str) -> bool {
    let Some((&first, rest)) = name.as_bytes().split_first() else {
        return false;
    };
    if first.is_ascii_alphabetic() {
        return !rest.iter().copied().any(forbidden_name_byte);
    }
    (matches!(first, b':' | b'_') || !first.is_ascii())
        && rest.iter().all(|&b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':' | b'_') || !b.is_ascii()
        })
}

fn forbidden_name_byte(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, 0 | b'/' | b'>')
}

fn attribute_name<'a>(element: &QualName, name: &'a str) -> Cow<'a, str> {
    if element.ns == ns!(html) && name.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(name)
    }
}

fn matches_name(attr: &QualName, name: &str) -> bool {
    match &attr.prefix {
        Some(prefix) => {
            name.strip_prefix(&**prefix)
                .and_then(|rest| rest.strip_prefix(':'))
                == Some(&attr.local)
        }
        None => name == &*attr.local,
    }
}
