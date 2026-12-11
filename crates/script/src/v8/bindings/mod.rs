//! Blink `bindings/core/v8/`: interface templates and per-isolate node wrappers.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use dom::{DOCUMENT, Document, NodeData, NodeId};
use v8::MapFnTo;

use super::{State, Throw, guard};

type BindingResult<'s> = Result<Option<v8::Local<'s, v8::Value>>, Throw<'s>>;

#[derive(Clone, Copy)]
enum Interface {
    EventTarget,
    Node,
    Document,
    Element,
    HTMLElement,
    CharacterData,
    Text,
    Comment,
    DocumentType,
    Event,
    MouseEvent,
    DOMTokenList,
}

macro_rules! binding {
    (fn $name:ident($scope:ident, $this:ident: $interface:ident $(, $args:ident)?) $body:block) => {
        fn $name<'s>(
            scope: &mut v8::PinScope<'s, '_>,
            args: v8::FunctionCallbackArguments<'s>,
            rv: v8::ReturnValue<'s>,
        ) {
            guard(scope, Some(rv), |$scope| {
                let $this = convert::receiver($scope, args.this(), Interface::$interface)?;
                $(let $args = args;)?
                $body
            });
        }
    };
}

mod convert;
mod document;
mod element;
mod events;
mod handlers;
mod node;
mod token_list;

pub(super) struct Bindings {
    document: Rc<RefCell<Document>>,
    interfaces: Vec<v8::Global<v8::FunctionTemplate>>,
    dom_exception: v8::Global<v8::Function>,
    // TODO(gc): Use weak handles once the arena collects detached nodes.
    wrappers: HashMap<NodeId, v8::Global<v8::Object>>,
    events: events::Listeners,
    handlers: handlers::ContentAttributes,
    class_lists: HashMap<NodeId, v8::Global<v8::Object>>,
    array_iterator: v8::Global<v8::Function>,
    ready_state: &'static str,
}

impl Bindings {
    pub(super) fn new(scope: &mut v8::PinScope<'_, '_>, document: Rc<RefCell<Document>>) -> Self {
        use Interface::*;

        // The table is in interface index order, with parents before children.
        let mut interfaces = Vec::new();
        let global = scope.get_current_context().global(scope);
        for (interface, name, parent) in [
            (EventTarget, "EventTarget", None),
            (Node, "Node", Some(EventTarget)),
            (Document, "Document", Some(Node)),
            (Element, "Element", Some(Node)),
            (HTMLElement, "HTMLElement", Some(Element)),
            (CharacterData, "CharacterData", Some(Node)),
            (Text, "Text", Some(CharacterData)),
            (Comment, "Comment", Some(CharacterData)),
            (DocumentType, "DocumentType", Some(Node)),
            (Event, "Event", None),
            (MouseEvent, "MouseEvent", Some(Event)),
            (DOMTokenList, "DOMTokenList", None),
        ] {
            let template = match interface {
                EventTarget => v8::FunctionTemplate::new(scope, events::target_constructor),
                Event | MouseEvent => {
                    events::event_template(scope, matches!(interface, MouseEvent))
                }
                _ => v8::FunctionTemplate::new(scope, illegal_constructor),
            };
            let name = v8::String::new(scope, name).unwrap();
            template.set_class_name(name);
            template.read_only_prototype();
            template
                .instance_template(scope)
                .set_internal_field_count(match interface {
                    Event | MouseEvent => events::FIELD_COUNT,
                    _ => 1,
                });
            let parent = parent.map(|parent| v8::Local::new(scope, &interfaces[parent as usize]));
            if let Some(parent) = parent {
                template.inherit(parent);
            }

            let prototype = template.prototype_template(scope);
            prototype.set_with_attr(
                v8::Symbol::get_to_string_tag(scope).into(),
                name.into(),
                v8::PropertyAttribute::READ_ONLY | v8::PropertyAttribute::DONT_ENUM,
            );
            match interface {
                EventTarget => events::install_target(scope, prototype),
                Node => node::install(scope, prototype),
                Document => document::install(scope, prototype),
                Element => element::install(scope, prototype),
                HTMLElement => handlers::install(scope, prototype),
                CharacterData => node::install_character_data(scope, prototype),
                Event => events::install_event(scope, template, prototype),
                MouseEvent => events::install_mouse(scope, prototype),
                DOMTokenList => token_list::install(scope, prototype),
                _ => {}
            }

            let constructor = template.get_function(scope).unwrap();
            if let Some(parent) = parent {
                let parent = parent.get_function(scope).unwrap();
                assert_eq!(constructor.set_prototype(scope, parent.into()), Some(true));
            }
            assert_eq!(
                global.define_own_property(
                    scope,
                    name.into(),
                    constructor.into(),
                    v8::PropertyAttribute::DONT_ENUM,
                ),
                Some(true)
            );
            assert_eq!(interfaces.len(), interface as usize);
            interfaces.push(v8::Global::new(scope, template));
        }

        // DOM §2.7. Keep the original constructor for exceptions thrown by bindings.
        let source = v8::String::new(
            scope,
            r#"globalThis.DOMException = class DOMException {
                name;
                message;
                code;
                constructor(message = "", name = "Error") {
                    this.message = `${message}`;
                    this.name = `${name}`;
                    switch (this.name) {
                        case "HierarchyRequestError": this.code = 3; break;
                        case "InvalidCharacterError": this.code = 5; break;
                        case "NotFoundError": this.code = 8; break;
                        case "InvalidStateError": this.code = 11; break;
                        case "SyntaxError": this.code = 12; break;
                        default: this.code = 0;
                    }
                }
            };
            Object.setPrototypeOf(DOMException.prototype, Error.prototype);
            DOMException"#,
        )
        .unwrap();
        let exception = v8::Script::compile(scope, source, None)
            .unwrap()
            .run(scope)
            .unwrap();
        let exception = v8::Local::<v8::Function>::try_from(exception).unwrap();
        for name in ["window", "self"] {
            let key = v8::String::new(scope, name).unwrap();
            assert_eq!(global.set(scope, key.into(), global.into()), Some(true));
        }
        handlers::install_window(scope, global, &interfaces[EventTarget as usize]);
        let array = v8::Array::new(scope, 0);
        let symbol = v8::Symbol::get_iterator(scope);
        let iterator =
            v8::Local::<v8::Function>::try_from(array.get(scope, symbol.into()).unwrap()).unwrap();
        Self {
            document,
            interfaces,
            dom_exception: v8::Global::new(scope, exception),
            wrappers: HashMap::new(),
            events: Default::default(),
            handlers: Default::default(),
            class_lists: HashMap::new(),
            array_iterator: v8::Global::new(scope, iterator),
            ready_state: "loading",
        }
    }
}

pub(super) use handlers::sync as sync_handlers;

pub(super) fn set_ready_state(scope: &mut v8::PinScope<'_, '_>, value: &'static str) {
    scope.get_slot_mut::<State>().unwrap().bindings.ready_state = value;
}

pub(super) fn install_document(scope: &mut v8::PinScope<'_, '_>) {
    let global = scope.get_current_context().global(scope);
    let key = v8::String::new(scope, "document").unwrap();
    let wrapper = wrap(scope, DOCUMENT).ok().expect("document wrapper");
    assert_eq!(global.set(scope, key.into(), wrapper.into()), Some(true));
}

pub(super) fn dom_exception<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
    message: &str,
) -> Option<v8::Local<'s, v8::Object>> {
    let constructor = v8::Local::new(scope, &scope.get_slot::<State>()?.bindings.dom_exception);
    let name = v8::String::new(scope, name)?;
    let message = v8::String::new(scope, message)?;
    constructor.new_instance(scope, &[message.into(), name.into()])
}

fn illegal_constructor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        Err(convert::type_error(scope, "Illegal constructor"))
    });
}

fn method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prototype: v8::Local<'s, v8::ObjectTemplate>,
    name: &str,
    length: i32,
    callback: impl MapFnTo<v8::FunctionCallback>,
) {
    let name = v8::String::new(scope, name).unwrap();
    named_method(scope, prototype, name.into(), length, callback);
}

fn named_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prototype: v8::Local<'s, v8::ObjectTemplate>,
    name: v8::Local<'s, v8::Name>,
    length: i32,
    callback: impl MapFnTo<v8::FunctionCallback>,
) {
    let function = v8::FunctionTemplate::builder(callback)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .length(length)
        .build(scope);
    prototype.set(name, function.into());
}

fn getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prototype: v8::Local<'s, v8::ObjectTemplate>,
    name: &str,
    get: impl MapFnTo<v8::FunctionCallback>,
) {
    accessor(scope, prototype, name, get, None);
}

fn accessor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prototype: v8::Local<'s, v8::ObjectTemplate>,
    name: &str,
    get: impl MapFnTo<v8::FunctionCallback>,
    set: Option<v8::FunctionCallback>,
) {
    let name = v8::String::new(scope, name).unwrap();
    let get = v8::FunctionTemplate::builder(get)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    let set = set.map(|set| {
        v8::FunctionTemplate::builder_raw(set)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .length(1)
            .build(scope)
    });
    prototype.set_accessor_property(name.into(), Some(get), set, v8::PropertyAttribute::NONE);
}

fn template<'s>(
    scope: &v8::PinScope<'s, '_>,
    interface: Interface,
) -> v8::Local<'s, v8::FunctionTemplate> {
    let bindings = &scope.get_slot::<State>().unwrap().bindings;
    v8::Local::new(scope, &bindings.interfaces[interface as usize])
}

fn doc<'a>(scope: &'a v8::PinScope<'_, '_>) -> &'a RefCell<Document> {
    &scope.get_slot::<State>().unwrap().bindings.document
}

fn wrap<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    id: NodeId,
) -> Result<v8::Local<'s, v8::Object>, Throw<'s>> {
    if let Some(wrapper) = scope
        .get_slot::<State>()
        .unwrap()
        .bindings
        .wrappers
        .get(&id)
    {
        return Ok(v8::Local::new(scope, wrapper));
    }

    let interface = {
        let doc = doc(scope).borrow();
        match doc.nodes[id].data {
            NodeData::Document => Interface::Document,
            // TODO(spec): Per-tag HTML interfaces and foreign element interfaces.
            NodeData::Element { .. } if doc.is_html_element(id) => Interface::HTMLElement,
            NodeData::Element { .. } => Interface::Element,
            NodeData::Text(_) => Interface::Text,
            NodeData::Comment(_) => Interface::Comment,
            NodeData::Doctype { .. } => Interface::DocumentType,
            // TODO(spec): DocumentFragment once template contents are exposed.
            NodeData::Fragment => Interface::Node,
        }
    };
    let field = v8::Integer::new_from_unsigned(scope, u32::try_from(id).expect("DOM node ID"));
    let wrapper = template(scope, interface)
        .instance_template(scope)
        .new_instance(scope)
        .ok_or(Throw::Pending)?;
    assert!(wrapper.set_internal_field(0, field.into()));
    let handle = v8::Global::new(scope, wrapper);
    scope
        .get_slot_mut::<State>()
        .unwrap()
        .bindings
        .wrappers
        .insert(id, handle);
    Ok(wrapper)
}

fn one<'s>(scope: &mut v8::PinScope<'s, '_>, node: Option<NodeId>) -> BindingResult<'s> {
    let value = match node {
        Some(id) => wrap(scope, id)?.into(),
        None => v8::null(scope).into(),
    };
    Ok(Some(value))
}

fn many<'s>(scope: &mut v8::PinScope<'s, '_>, nodes: Vec<NodeId>) -> BindingResult<'s> {
    let values = nodes
        .into_iter()
        .map(|id| wrap(scope, id).map(Into::into))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(v8::Array::new_with_elements(scope, &values).into()))
}

fn string<'s>(scope: &v8::PinScope<'s, '_>, text: Option<&str>) -> BindingResult<'s> {
    let value = match text {
        Some(text) => v8::String::new(scope, text)
            .ok_or(Throw::StringTooLong)?
            .into(),
        None => v8::null(scope).into(),
    };
    Ok(Some(value))
}
