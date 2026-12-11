//! DOM §4.4 Node and §4.11 CharacterData (Blink `v8_node.cc`, `v8_character_data.cc`).

use dom::{DOCUMENT, Document, NodeData, NodeId};
use v8::MapFnTo;

use super::{Interface, accessor, convert, doc, getter, guard, many, method, one, string};

pub(super) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prototype: v8::Local<'s, v8::ObjectTemplate>,
) {
    getter(scope, prototype, "nodeType", node_type);
    getter(scope, prototype, "nodeName", node_name);
    getter(scope, prototype, "nodeValue", node_value);
    getter(scope, prototype, "parentNode", parent_node);
    getter(scope, prototype, "parentElement", parent_element);
    getter(scope, prototype, "firstChild", first_child);
    getter(scope, prototype, "lastChild", last_child);
    getter(scope, prototype, "previousSibling", previous_sibling);
    getter(scope, prototype, "nextSibling", next_sibling);
    getter(scope, prototype, "childNodes", child_nodes);
    getter(scope, prototype, "ownerDocument", owner_document);
    getter(scope, prototype, "isConnected", is_connected);
    accessor(
        scope,
        prototype,
        "textContent",
        text_content,
        Some(set_text_content.map_fn_to()),
    );
    method(scope, prototype, "appendChild", 1, append_child);
    method(scope, prototype, "insertBefore", 2, insert_before);
    method(scope, prototype, "removeChild", 1, remove_child);
    method(scope, prototype, "contains", 1, contains);
    method(scope, prototype, "hasChildNodes", 0, has_child_nodes);
}

binding! {
    fn node_type(scope, this: Node) {
        let kind = match doc(scope).borrow().nodes[this].data {
            NodeData::Element { .. } => 1,
            NodeData::Text(_) => 3,
            NodeData::Comment(_) => 8,
            NodeData::Document => 9,
            NodeData::Doctype { .. } => 10,
            NodeData::Fragment => 11,
        };
        Ok(Some(v8::Integer::new(scope, kind).into()))
    }
}

binding! {
    fn node_name(scope, this: Node) {
        let document = doc(scope).borrow();
        let name = match &document.nodes[this].data {
            NodeData::Element { .. } => {
                return string(scope, Some(&super::element::tag_name_of(&document, this)));
            }
            NodeData::Document => "#document",
            NodeData::Doctype { name, .. } => name,
            NodeData::Text(_) => "#text",
            NodeData::Comment(_) => "#comment",
            NodeData::Fragment => "#document-fragment",
        };
        string(scope, Some(name))
    }
}

binding! {
    fn node_value(scope, this: Node) {
        string(scope, character_data(&doc(scope).borrow(), this))
    }
}

binding! {
    fn parent_node(scope, this: Node) {
        let parent = doc(scope).borrow().nodes[this].parent;
        one(scope, parent)
    }
}

binding! {
    fn parent_element(scope, this: Node) {
        let parent = doc(scope).borrow().parent_element(this);
        one(scope, parent)
    }
}

binding! {
    fn first_child(scope, this: Node) {
        let child = doc(scope).borrow().nodes[this].children.first().copied();
        one(scope, child)
    }
}

binding! {
    fn last_child(scope, this: Node) {
        let child = doc(scope).borrow().nodes[this].children.last().copied();
        one(scope, child)
    }
}

binding! {
    fn previous_sibling(scope, this: Node) {
        let sibling = sibling(&doc(scope).borrow(), this, usize::checked_sub);
        one(scope, sibling)
    }
}

binding! {
    fn next_sibling(scope, this: Node) {
        let sibling = sibling(&doc(scope).borrow(), this, usize::checked_add);
        one(scope, sibling)
    }
}

fn sibling(
    document: &Document,
    node: NodeId,
    offset: fn(usize, usize) -> Option<usize>,
) -> Option<NodeId> {
    let siblings = &document.nodes[document.nodes[node].parent?].children;
    let index = siblings.iter().position(|&other| other == node)?;
    siblings.get(offset(index, 1)?).copied()
}

binding! {
    fn child_nodes(scope, this: Node) {
        // TODO(spec): Return a live NodeList.
        let children = doc(scope).borrow().nodes[this].children.clone();
        many(scope, children)
    }
}

binding! {
    fn owner_document(scope, this: Node) {
        one(scope, (this != DOCUMENT).then_some(DOCUMENT))
    }
}

binding! {
    fn is_connected(scope, this: Node) {
        let connected = doc(scope).borrow().is_connected(this);
        Ok(Some(v8::Boolean::new(scope, connected).into()))
    }
}

binding! {
    fn text_content(scope, this: Node) {
        let document = doc(scope).borrow();
        match document.nodes[this].data {
            NodeData::Element { .. } | NodeData::Fragment => {
                string(scope, Some(&document.text_content(this)))
            }
            _ => string(scope, character_data(&document, this)),
        }
    }
}

binding! {
    fn set_text_content(scope, this: Node, args) {
        let value = args.get(0);
        let text = if value.is_null_or_undefined() {
            String::new()
        } else {
            convert::dom_string(scope, value)?
        };
        doc(scope).borrow_mut().set_text_content(this, &text);
        Ok(None)
    }
}

binding! {
    fn append_child(scope, this: Node, args) {
        convert::require(scope, &args, "Node", "appendChild", 1)?;
        let child = convert::node(scope, &args, 0, "appendChild")?;
        doc(scope).borrow_mut().append_child(this, child)?;
        one(scope, Some(child))
    }
}

binding! {
    fn insert_before(scope, this: Node, args) {
        convert::require(scope, &args, "Node", "insertBefore", 2)?;
        let child = convert::node(scope, &args, 0, "insertBefore")?;
        let reference = convert::nullable_node(scope, &args, 1, "insertBefore")?;
        doc(scope).borrow_mut().insert_before(this, child, reference)?;
        one(scope, Some(child))
    }
}

binding! {
    fn remove_child(scope, this: Node, args) {
        convert::require(scope, &args, "Node", "removeChild", 1)?;
        let child = convert::node(scope, &args, 0, "removeChild")?;
        doc(scope).borrow_mut().remove_child(this, child)?;
        one(scope, Some(child))
    }
}

binding! {
    fn contains(scope, this: Node, args) {
        convert::require(scope, &args, "Node", "contains", 1)?;
        let other = convert::nullable_node(scope, &args, 0, "contains")?;
        let document = doc(scope).borrow();
        let contains = std::iter::successors(other, |&id| document.nodes[id].parent)
            .any(|id| id == this);
        Ok(Some(v8::Boolean::new(scope, contains).into()))
    }
}

binding! {
    fn has_child_nodes(scope, this: Node) {
        let has_children = !doc(scope).borrow().nodes[this].children.is_empty();
        Ok(Some(v8::Boolean::new(scope, has_children).into()))
    }
}

pub(super) fn install_character_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prototype: v8::Local<'s, v8::ObjectTemplate>,
) {
    accessor(scope, prototype, "data", data, Some(set_data.map_fn_to()));
    getter(scope, prototype, "length", length);
}

fn character_data(document: &Document, node: NodeId) -> Option<&str> {
    match &document.nodes[node].data {
        NodeData::Text(data) | NodeData::Comment(data) => Some(data),
        _ => None,
    }
}

binding! {
    fn data(scope, this: CharacterData) {
        string(scope, character_data(&doc(scope).borrow(), this))
    }
}

binding! {
    fn set_data(scope, this: CharacterData, args) {
        let value = args.get(0);
        let text = if value.is_null() {
            String::new()
        } else {
            convert::dom_string(scope, value)?
        };
        doc(scope).borrow_mut().set_text_content(this, &text);
        Ok(None)
    }
}

binding! {
    fn length(scope, this: CharacterData) {
        let document = doc(scope).borrow();
        let length = character_data(&document, this).unwrap().encode_utf16().count() as u32;
        Ok(Some(v8::Integer::new_from_unsigned(scope, length).into()))
    }
}
