//! HTML §8.1.8. One ordered listener slot per active event handler.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use dom::{DOCUMENT, NodeId};

use super::events::{self, Callback, Listener, ListenerKey};
use super::{Interface, State, Throw, convert, doc, guard, wrap};

// TODO(spec): the other handler names and special signatures (onerror, onbeforeunload).
const NAMES: [&str; 5] = ["onclick", "onload", "oninput", "onchange", "onsubmit"];

#[derive(Default)]
pub(super) struct ContentAttributes {
    scanned: usize,
    seen: HashSet<(NodeId, &'static str)>,
}

pub(super) enum Handler {
    Source(String),
    Function(v8::Global<v8::Function>),
    Failed,
}

pub(super) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prototype: v8::Local<'s, v8::ObjectTemplate>,
) {
    for name in NAMES {
        let key = v8::String::new(scope, name).unwrap();
        let get = v8::FunctionTemplate::builder(get_handler)
            .data(key.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope);
        let set = v8::FunctionTemplate::builder(set_handler)
            .data(key.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .length(1)
            .build(scope);
        prototype.set_accessor_property(
            key.into(),
            Some(get),
            Some(set),
            v8::PropertyAttribute::NONE,
        );
    }
}

pub(super) fn install_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'s, v8::Object>,
    event_target: &v8::Global<v8::FunctionTemplate>,
) {
    let window = v8::ObjectTemplate::new(scope);
    install(scope, window);
    let window = window.new_instance(scope).unwrap();
    let constructor = v8::Local::new(scope, event_target)
        .get_function(scope)
        .unwrap();
    let key = v8::String::new(scope, "prototype").unwrap();
    let prototype = constructor.get(scope, key.into()).unwrap();
    assert_eq!(window.set_prototype(scope, prototype), Some(true));
    assert_eq!(global.set_prototype(scope, window.into()), Some(true));
}

fn event_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    element: NodeId,
    name: &str,
) -> Result<v8::Local<'s, v8::Object>, Throw<'s>> {
    if name == "onload" {
        let doc = doc(scope).borrow();
        if doc.is_html_element(element) && matches!(doc.tag(element), Some("body" | "frameset")) {
            return Ok(scope.get_current_context().global(scope));
        }
    }
    wrap(scope, element)
}

fn property_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Result<ListenerKey, Throw<'s>> {
    let name = args.data().to_rust_string_lossy(scope);
    let global = scope.get_current_context().global(scope);
    let target = if args.this() == global {
        global
    } else {
        let id = convert::receiver(scope, args.this(), Interface::Node)?;
        if id != DOCUMENT && !doc(scope).borrow().is_html_element(id) {
            return Err(convert::type_error(scope, "Illegal invocation"));
        }
        event_target(scope, id, &name)?
    };
    Ok(events::key(scope, target, name[2..].to_owned()))
}

fn active(scope: &v8::PinScope<'_, '_>, key: &ListenerKey) -> Option<Rc<Listener>> {
    scope
        .get_slot::<State>()
        .unwrap()
        .bindings
        .events
        .get(key)?
        .iter()
        .find(|entry| matches!(entry.callback, Callback::Handler(_)))
        .cloned()
}

fn set(scope: &mut v8::PinScope<'_, '_>, key: ListenerKey, value: Option<Handler>) {
    match (active(scope, &key), value) {
        (Some(listener), Some(value)) => {
            let Callback::Handler(handler) = &listener.callback else {
                unreachable!()
            };
            handler.replace(value);
        }
        (Some(listener), None) => events::remove(scope, &key, &listener),
        (None, Some(value)) => {
            scope
                .get_slot_mut::<State>()
                .unwrap()
                .bindings
                .events
                .entry(key)
                .or_default()
                .push(Rc::new(Listener::handler(value)));
        }
        (None, None) => {}
    }
}

fn get_handler<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        let key = property_key(scope, &args)?;
        if let Some(listener) = active(scope, &key)
            && let Callback::Handler(handler) = &listener.callback
        {
            v8::tc_scope!(let scope, scope);
            scope.set_verbose(true);
            // Syntax errors are reported when the content handler is first accessed.
            let value = function(scope, handler).ok().flatten();
            return Ok(Some(
                value.map_or_else(|| v8::null(scope).into(), Into::into),
            ));
        }
        Ok(Some(v8::null(scope).into()))
    });
}

fn set_handler<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        let key = property_key(scope, &args)?;
        let value = v8::Local::<v8::Function>::try_from(args.get(0))
            .ok()
            .map(|function| Handler::Function(v8::Global::new(scope, function)));
        set(scope, key, value);
        Ok(None)
    });
}

pub(super) fn function<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    handler: &RefCell<Handler>,
) -> Result<Option<v8::Local<'s, v8::Function>>, Throw<'s>> {
    let source = {
        let mut handler = handler.borrow_mut();
        match &*handler {
            Handler::Function(function) => return Ok(Some(v8::Local::new(scope, function))),
            Handler::Failed => return Ok(None),
            Handler::Source(_) => match std::mem::replace(&mut *handler, Handler::Failed) {
                Handler::Source(source) => source,
                _ => unreachable!(),
            },
        }
    };
    let source = v8::String::new(scope, &source).ok_or(Throw::StringTooLong)?;
    let mut source = v8::script_compiler::Source::new(source, None);
    let event = v8::String::new(scope, "event").unwrap();
    // TODO(spec): element, form owner and document scope for inline handlers.
    let function = v8::script_compiler::compile_function(
        scope,
        &mut source,
        &[event],
        &[],
        v8::script_compiler::CompileOptions::NoCompileOptions,
        v8::script_compiler::NoCacheReason::NoReason,
    )
    .ok_or(Throw::Pending)?;
    handler.replace(Handler::Function(v8::Global::new(scope, function)));
    Ok(Some(function))
}

/// Activate parser-inserted attributes before the next script runs.
pub(in crate::v8) fn sync(scope: &mut v8::PinScope<'_, '_>) {
    let scanned = scope.get_slot::<State>().unwrap().bindings.handlers.scanned;
    let (end, attributes) = {
        let doc = doc(scope).borrow();
        let end = doc.nodes.len();
        // html5ever can add missing attributes to an existing html/body.
        let root = doc.nodes[DOCUMENT]
            .children
            .iter()
            .copied()
            .find(|&id| doc.tag(id) == Some("html"));
        let body = root.and_then(|id| {
            doc.nodes[id]
                .children
                .iter()
                .copied()
                .find(|&id| matches!(doc.tag(id), Some("body" | "frameset")))
        });
        let mut attributes = Vec::new();
        for id in root
            .into_iter()
            .chain(body)
            .filter(|&id| id < scanned)
            .chain(scanned..end)
        {
            if doc.is_html_element(id) {
                for name in NAMES {
                    if let Some(source) = doc.attr(id, name) {
                        attributes.push((id, name, source.to_owned()));
                    }
                }
            }
        }
        (end, attributes)
    };
    guard(scope, None, |scope| {
        for (id, name, source) in attributes {
            if !scope
                .get_slot::<State>()
                .unwrap()
                .bindings
                .handlers
                .seen
                .contains(&(id, name))
            {
                attribute_changed(scope, id, name, Some(&source))?;
            }
        }
        scope
            .get_slot_mut::<State>()
            .unwrap()
            .bindings
            .handlers
            .scanned = end;
        Ok(None)
    });
}

pub(super) fn attribute_changed<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    id: NodeId,
    name: &str,
    source: Option<&str>,
) -> Result<(), Throw<'s>> {
    let Some(name) = NAMES
        .into_iter()
        .find(|&candidate| name.eq_ignore_ascii_case(candidate))
        .filter(|_| doc(scope).borrow().is_html_element(id))
    else {
        return Ok(());
    };
    let target = event_target(scope, id, name)?;
    let key = events::key(scope, target, name[2..].to_owned());
    let seen = &mut scope
        .get_slot_mut::<State>()
        .unwrap()
        .bindings
        .handlers
        .seen;
    if source.is_some() {
        seen.insert((id, name));
    } else {
        seen.remove(&(id, name));
    }
    set(
        scope,
        key,
        source.map(|source| Handler::Source(source.to_owned())),
    );
    Ok(())
}
