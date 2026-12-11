//! DOM §4.5 Document and HTML §3.1.3 (Blink `v8_document.cc`).

use dom::{Document, NodeId};

use super::element::{element_children, query};
use super::{Interface, convert, doc, getter, guard, method, one};

pub(super) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prototype: v8::Local<'s, v8::ObjectTemplate>,
) {
    getter(scope, prototype, "documentElement", document_element);
    getter(scope, prototype, "readyState", ready_state);
    super::handlers::install(scope, prototype);
    getter(scope, prototype, "head", head);
    getter(scope, prototype, "body", body);
    method(scope, prototype, "getElementById", 1, get_element_by_id);
    method(scope, prototype, "createElement", 1, create_element);
    method(scope, prototype, "createTextNode", 1, create_text_node);
    method(scope, prototype, "createComment", 1, create_comment);
    method(scope, prototype, "querySelector", 1, query_selector);
    method(scope, prototype, "querySelectorAll", 1, query_selector_all);
}

binding! {
    fn ready_state(scope, _this: Document) {
        let state = scope.get_slot::<super::State>().unwrap().bindings.ready_state;
        super::string(scope, Some(state))
    }
}

binding! {
    fn document_element(scope, this: Document) {
        let root = element_children(&doc(scope).borrow(), this).next();
        one(scope, root)
    }
}

binding! {
    fn head(scope, this: Document) {
        let head = html_child(&doc(scope).borrow(), this, &["head"]);
        one(scope, head)
    }
}

binding! {
    fn body(scope, this: Document) {
        let body = html_child(&doc(scope).borrow(), this, &["body", "frameset"]);
        one(scope, body)
    }
}

fn html_child(document: &Document, node: NodeId, tags: &[&str]) -> Option<NodeId> {
    let root = element_children(document, node).next()?;
    if !document.is_html_element(root) || document.tag(root) != Some("html") {
        return None;
    }
    element_children(document, root).find(|&child| {
        document.is_html_element(child) && tags.contains(&document.tag(child).unwrap())
    })
}

binding! {
    fn get_element_by_id(scope, _this: Document, args) {
        convert::require(scope, &args, "Document", "getElementById", 1)?;
        let id = convert::dom_string(scope, args.get(0))?;
        let element = doc(scope).borrow().get_element_by_id(&id);
        one(scope, element)
    }
}

binding! {
    fn create_element(scope, _this: Document, args) {
        convert::require(scope, &args, "Document", "createElement", 1)?;
        let name = convert::dom_string(scope, args.get(0))?;
        let element = doc(scope).borrow_mut().create_element(&name)?;
        one(scope, Some(element))
    }
}

binding! {
    fn create_text_node(scope, _this: Document, args) {
        convert::require(scope, &args, "Document", "createTextNode", 1)?;
        let text = convert::dom_string(scope, args.get(0))?;
        let node = doc(scope).borrow_mut().create_text(&text);
        one(scope, Some(node))
    }
}

binding! {
    fn create_comment(scope, _this: Document, args) {
        convert::require(scope, &args, "Document", "createComment", 1)?;
        let text = convert::dom_string(scope, args.get(0))?;
        let node = doc(scope).borrow_mut().create_comment(&text);
        one(scope, Some(node))
    }
}

binding! {
    fn query_selector(scope, this: Document, args) {
        query(scope, &args, this, "Document", false)
    }
}

binding! {
    fn query_selector_all(scope, this: Document, args) {
        query(scope, &args, this, "Document", true)
    }
}
