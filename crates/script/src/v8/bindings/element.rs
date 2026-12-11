//! DOM §4.9 Element and §4.2.6 ParentNode (Blink `v8_element.cc`).

use dom::{Document, NodeId};
use style::SelectorList;
use v8::MapFnTo;

use super::{
    BindingResult, Interface, Throw, accessor, convert, doc, getter, guard, many, method, one,
    string,
};

pub(super) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prototype: v8::Local<'s, v8::ObjectTemplate>,
) {
    getter(scope, prototype, "tagName", tag_name);
    getter(scope, prototype, "classList", super::token_list::class_list);
    getter(scope, prototype, "localName", local_name);
    accessor(scope, prototype, "id", id, Some(set_id.map_fn_to()));
    accessor(
        scope,
        prototype,
        "className",
        class_name,
        Some(set_class_name.map_fn_to()),
    );
    method(scope, prototype, "getAttribute", 1, get_attribute);
    method(scope, prototype, "setAttribute", 2, set_attribute);
    method(scope, prototype, "removeAttribute", 1, remove_attribute);
    method(scope, prototype, "hasAttribute", 1, has_attribute);
    getter(scope, prototype, "children", children);
    getter(scope, prototype, "firstElementChild", first_element_child);
    method(scope, prototype, "querySelector", 1, query_selector);
    method(scope, prototype, "querySelectorAll", 1, query_selector_all);
}

pub(super) fn tag_name_of(document: &Document, node: NodeId) -> String {
    let (name, _) = document.element(node).unwrap();
    let name = match &name.prefix {
        Some(prefix) => format!("{prefix}:{}", name.local),
        None => name.local.to_string(),
    };
    if document.is_html_element(node) {
        name.to_ascii_uppercase()
    } else {
        name
    }
}

binding! {
    fn tag_name(scope, this: Element) {
        string(scope, Some(&tag_name_of(&doc(scope).borrow(), this)))
    }
}

binding! {
    fn local_name(scope, this: Element) {
        string(scope, doc(scope).borrow().tag(this))
    }
}

binding! {
    fn id(scope, this: Element) {
        string(scope, Some(doc(scope).borrow().attr(this, "id").unwrap_or_default()))
    }
}

binding! {
    fn set_id(scope, this: Element, args) {
        let value = convert::dom_string(scope, args.get(0))?;
        doc(scope).borrow_mut().set_attribute(this, "id", &value)?;
        Ok(None)
    }
}

binding! {
    fn class_name(scope, this: Element) {
        string(scope, Some(doc(scope).borrow().attr(this, "class").unwrap_or_default()))
    }
}

binding! {
    fn set_class_name(scope, this: Element, args) {
        let value = convert::dom_string(scope, args.get(0))?;
        doc(scope).borrow_mut().set_attribute(this, "class", &value)?;
        Ok(None)
    }
}

binding! {
    fn get_attribute(scope, this: Element, args) {
        convert::require(scope, &args, "Element", "getAttribute", 1)?;
        let name = convert::dom_string(scope, args.get(0))?;
        string(scope, doc(scope).borrow().get_attribute(this, &name))
    }
}

binding! {
    fn set_attribute(scope, this: Element, args) {
        convert::require(scope, &args, "Element", "setAttribute", 2)?;
        let name = convert::dom_string(scope, args.get(0))?;
        let value = convert::dom_string(scope, args.get(1))?;
        doc(scope).borrow_mut().set_attribute(this, &name, &value)?;
        super::handlers::attribute_changed(scope, this, &name, Some(&value))?;
        Ok(None)
    }
}

binding! {
    fn remove_attribute(scope, this: Element, args) {
        convert::require(scope, &args, "Element", "removeAttribute", 1)?;
        let name = convert::dom_string(scope, args.get(0))?;
        let removed = {
            let mut doc = doc(scope).borrow_mut();
            let present = doc.get_attribute(this, &name).is_some();
            doc.remove_attribute(this, &name);
            present
        };
        if removed {
            super::handlers::attribute_changed(scope, this, &name, None)?;
        }
        Ok(None)
    }
}

binding! {
    fn has_attribute(scope, this: Element, args) {
        convert::require(scope, &args, "Element", "hasAttribute", 1)?;
        let name = convert::dom_string(scope, args.get(0))?;
        let has_attribute = doc(scope).borrow().get_attribute(this, &name).is_some();
        Ok(Some(v8::Boolean::new(scope, has_attribute).into()))
    }
}

binding! {
    fn children(scope, this: Element) {
        // TODO(spec): Return a live HTMLCollection.
        let children = element_children(&doc(scope).borrow(), this).collect();
        many(scope, children)
    }
}

binding! {
    fn first_element_child(scope, this: Element) {
        let child = element_children(&doc(scope).borrow(), this).next();
        one(scope, child)
    }
}

pub(super) fn element_children(
    document: &Document,
    node: NodeId,
) -> impl Iterator<Item = NodeId> + '_ {
    document.nodes[node]
        .children
        .iter()
        .copied()
        .filter(|&child| document.element(child).is_some())
}

binding! {
    fn query_selector(scope, this: Element, args) {
        query(scope, &args, this, "Element", false)
    }
}

binding! {
    fn query_selector_all(scope, this: Element, args) {
        query(scope, &args, this, "Element", true)
    }
}

/// DOM §4.2.6 scope-match a selector; only descendants can be returned.
pub(super) fn query<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    root: NodeId,
    interface: &str,
    all: bool,
) -> BindingResult<'s> {
    let operation = if all {
        "querySelectorAll"
    } else {
        "querySelector"
    };
    convert::require(scope, args, interface, operation, 1)?;
    let css = convert::dom_string(scope, args.get(0))?;
    let selectors = SelectorList::parse(&css).map_err(|_| Throw::DomException {
        name: "SyntaxError",
        message: "The selector is invalid.",
    })?;
    if all {
        // TODO(spec): Return a static NodeList.
        let nodes = matching_descendants(&doc(scope).borrow(), root, &selectors).collect();
        many(scope, nodes)
    } else {
        let node = matching_descendants(&doc(scope).borrow(), root, &selectors).next();
        one(scope, node)
    }
}

fn matching_descendants<'a>(
    document: &'a Document,
    root: NodeId,
    selectors: &'a SelectorList,
) -> impl Iterator<Item = NodeId> + 'a {
    document
        .descendants(root)
        .skip(1)
        .filter(|&id| selectors.matches(document, id))
}
