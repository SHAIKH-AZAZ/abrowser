//! DOM §2.2, §2.7 and §2.9, and the UI Events MouseEvent subset.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use dom::DOCUMENT;

use super::{BindingResult, Interface, State, Throw, convert, doc, guard, method, template, wrap};
use crate::Target;

type Object<'s> = v8::Local<'s, v8::Object>;
type Value<'s> = v8::Local<'s, v8::Value>;
pub(super) type ListenerKey = (v8::Global<v8::Object>, String);
// TODO(gc): Release registrations with unreachable standalone EventTargets.
pub(super) type Listeners = HashMap<ListenerKey, Vec<Rc<Listener>>>;

#[derive(Default)]
struct Options {
    capture: bool,
    once: bool,
    passive: bool,
}

pub(super) enum Callback {
    Listener(v8::Global<v8::Object>),
    Handler(RefCell<super::handlers::Handler>),
}

pub(super) struct Listener {
    pub(super) callback: Callback,
    options: Options,
    removed: Cell<bool>,
}

impl Listener {
    pub(super) fn handler(value: super::handlers::Handler) -> Self {
        Self {
            callback: Callback::Handler(RefCell::new(value)),
            options: Options::default(),
            removed: Cell::new(false),
        }
    }
}

pub(super) fn key(
    scope: &mut v8::PinScope<'_, '_>,
    target: Object<'_>,
    kind: String,
) -> ListenerKey {
    (v8::Global::new(scope, target), kind)
}

pub(super) fn remove(scope: &mut v8::PinScope<'_, '_>, key: &ListenerKey, listener: &Rc<Listener>) {
    listener.removed.set(true);
    let listeners = &mut scope.get_slot_mut::<State>().unwrap().bindings.events;
    if let Some(list) = listeners.get_mut(key) {
        list.retain(|entry| !Rc::ptr_eq(entry, listener));
        if list.is_empty() {
            listeners.remove(key);
        }
    }
}

pub(super) fn install_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: v8::Local<'s, v8::ObjectTemplate>,
) {
    method(scope, proto, "addEventListener", 2, add_listener);
    method(scope, proto, "removeEventListener", 2, remove_listener);
    method(scope, proto, "dispatchEvent", 1, dispatch_event);
}

pub(super) fn target_constructor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        if !args.is_construct_call() {
            return Err(convert::type_error(scope, "EventTarget requires 'new'"));
        }
        Ok(None)
    });
}

fn target_receiver<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Object<'s>,
) -> Result<Object<'s>, Throw<'s>> {
    if this == scope.get_current_context().global(scope)
        || template(scope, Interface::EventTarget).has_instance(this.into())
    {
        Ok(this)
    } else {
        Err(convert::type_error(scope, "Illegal invocation"))
    }
}

fn property<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: Object<'s>,
    name: &str,
) -> Result<Value<'s>, Throw<'s>> {
    let name = v8::String::new(scope, name).unwrap();
    object.get(scope, name.into()).ok_or(Throw::Pending)
}

fn listener_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: Value<'s>,
    adding: bool,
) -> Result<Options, Throw<'s>> {
    if let Ok(object) = Object::try_from(value) {
        let capture = property(scope, object, "capture")?.boolean_value(scope);
        let once = adding && property(scope, object, "once")?.boolean_value(scope);
        let passive = adding && property(scope, object, "passive")?.boolean_value(scope);
        // TODO(spec): AbortSignal and default passive touch/wheel listeners.
        Ok(Options {
            capture,
            once,
            passive,
        })
    } else {
        Ok(Options {
            capture: value.boolean_value(scope),
            ..Options::default()
        })
    }
}

fn change_listener<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    adding: bool,
) -> BindingResult<'s> {
    let target = target_receiver(scope, args.this())?;
    let name = if adding {
        "addEventListener"
    } else {
        "removeEventListener"
    };
    convert::require(scope, &args, "EventTarget", name, 2)?;
    let kind = convert::dom_string(scope, args.get(0))?;
    let callback = args.get(1);
    let callback = if callback.is_null_or_undefined() {
        None
    } else {
        Some(
            Object::try_from(callback)
                .map_err(|_| convert::type_error(scope, "EventListener must be an object"))?,
        )
    };
    let options = listener_options(scope, args.get(2), adding)?;
    let Some(callback) = callback else {
        return Ok(None);
    };
    let key = key(scope, target, kind);
    let match_callback = |entry: &&Rc<Listener>| {
        entry.options.capture == options.capture
            && matches!(&entry.callback, Callback::Listener(value) if *value == callback)
    };
    let events = &scope.get_slot::<State>().unwrap().bindings.events;
    let existing = events
        .get(&key)
        .and_then(|list| list.iter().find(match_callback))
        .cloned();
    match (adding, existing) {
        (true, None) => {
            let callback = Callback::Listener(v8::Global::new(scope, callback));
            scope
                .get_slot_mut::<State>()
                .unwrap()
                .bindings
                .events
                .entry(key)
                .or_default()
                .push(Rc::new(Listener {
                    callback,
                    options,
                    removed: Cell::new(false),
                }));
        }
        (false, Some(listener)) => remove(scope, &key, &listener),
        _ => {}
    }
    Ok(None)
}

fn add_listener<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| change_listener(scope, args, true));
}

fn remove_listener<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| change_listener(scope, args, false));
}

#[repr(usize)]
#[derive(Clone, Copy)]
enum Field {
    Type,
    Target,
    CurrentTarget,
    Phase,
    Bubbles,
    Cancelable,
    Canceled,
    TimeStamp,
    Trusted,
    ClientX,
    ClientY,
    Button,
    Flags,
}
pub(super) const FIELD_COUNT: usize = Field::Flags as usize + 1;

const DISPATCHING: u32 = 1;
const STOP: u32 = 2;
const STOP_IMMEDIATE: u32 = 4;
const PASSIVE: u32 = 8;

#[derive(Clone, Copy)]
struct Event<'s>(Object<'s>);

impl<'s> Event<'s> {
    fn get(self, scope: &v8::PinScope<'s, '_>, field: Field) -> Value<'s> {
        self.0
            .get_internal_field(scope, field as usize)
            .unwrap()
            .try_into()
            .unwrap()
    }

    fn set(self, field: Field, value: Value<'s>) {
        assert!(self.0.set_internal_field(field as usize, value.into()));
    }

    fn flags(self, scope: &v8::PinScope<'s, '_>) -> u32 {
        self.get(scope, Field::Flags).uint32_value(scope).unwrap()
    }

    fn set_flags(self, scope: &v8::PinScope<'s, '_>, flags: u32) {
        self.set(
            Field::Flags,
            v8::Integer::new_from_unsigned(scope, flags).into(),
        );
    }

    fn flag(self, scope: &v8::PinScope<'s, '_>, flag: u32) -> bool {
        self.flags(scope) & flag != 0
    }

    fn cancel(self, scope: &v8::PinScope<'s, '_>) {
        if self.get(scope, Field::Cancelable).is_true() && !self.flag(scope, PASSIVE) {
            self.set(Field::Canceled, v8::Boolean::new(scope, true).into());
        }
    }
}

fn event_receiver<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: Value<'s>,
    interface: Interface,
) -> Result<Event<'s>, Throw<'s>> {
    if template(scope, interface).has_instance(value) {
        let object = Object::try_from(value).unwrap();
        if object
            .get_internal_field(scope, Field::Type as usize)
            .and_then(|field| Value::try_from(field).ok())
            .is_some_and(|value| value.is_string())
        {
            return Ok(Event(object));
        }
    }
    Err(convert::type_error(scope, "Expected an Event object"))
}

#[derive(Default)]
struct Init {
    bubbles: bool,
    cancelable: bool,
    trusted: bool,
    mouse: Option<(f64, f64, i16)>,
}

fn initialize<'s>(scope: &mut v8::PinScope<'s, '_>, event: Event<'s>, kind: Value<'s>, init: Init) {
    let now = scope.get_slot::<State>().unwrap().timers.now();
    let (x, y, button) = init.mouse.unwrap_or_default();
    let null = v8::null(scope);
    for (field, value) in [
        (Field::Type, kind),
        (Field::Target, null.into()),
        (Field::CurrentTarget, null.into()),
        (Field::Phase, v8::Integer::new(scope, 0).into()),
        (Field::Bubbles, v8::Boolean::new(scope, init.bubbles).into()),
        (
            Field::Cancelable,
            v8::Boolean::new(scope, init.cancelable).into(),
        ),
        (Field::Canceled, v8::Boolean::new(scope, false).into()),
        (Field::TimeStamp, v8::Number::new(scope, now).into()),
        (Field::Trusted, v8::Boolean::new(scope, init.trusted).into()),
        (Field::ClientX, v8::Number::new(scope, x).into()),
        (Field::ClientY, v8::Number::new(scope, y).into()),
        (
            Field::Button,
            v8::Integer::new(scope, i32::from(button)).into(),
        ),
    ] {
        event.set(field, value);
    }
    event.set_flags(scope, 0);
}

pub(super) fn event_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    mouse: bool,
) -> v8::Local<'s, v8::FunctionTemplate> {
    let data = v8::Boolean::new(scope, mouse);
    let template = v8::FunctionTemplate::builder(event_constructor)
        .data(data.into())
        .length(1)
        .build(scope);
    field_getter(
        scope,
        template.instance_template(scope),
        "isTrusted",
        Field::Trusted,
        v8::PropertyAttribute::DONT_DELETE,
    );
    template
}

fn event_constructor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        let mouse = args.data().is_true();
        let name = if mouse { "MouseEvent" } else { "Event" };
        if !args.is_construct_call() {
            return Err(convert::type_error(
                scope,
                "Event constructors require 'new'",
            ));
        }
        convert::require(scope, &args, name, "constructor", 1)?;
        let kind = args.get(0).to_string(scope).ok_or(Throw::Pending)?;
        let mut init = Init::default();
        let options = args.get(1);
        if !options.is_null_or_undefined() {
            let object = Object::try_from(options)
                .map_err(|_| convert::type_error(scope, "EventInit must be an object"))?;
            init.bubbles = property(scope, object, "bubbles")?.boolean_value(scope);
            init.cancelable = property(scope, object, "cancelable")?.boolean_value(scope);
            if mouse {
                let button = property(scope, object, "button")?
                    .int32_value(scope)
                    .ok_or(Throw::Pending)? as i16;
                let coordinate = |scope: &mut v8::PinScope<'s, '_>, name| {
                    let value = property(scope, object, name)?;
                    if value.is_undefined() {
                        return Ok(0.0);
                    }
                    let value = value.number_value(scope).ok_or(Throw::Pending)?;
                    if !value.is_finite() {
                        return Err(convert::type_error(
                            scope,
                            "Mouse coordinates must be finite",
                        ));
                    }
                    Ok(value)
                };
                init.mouse = Some((
                    coordinate(scope, "clientX")?,
                    coordinate(scope, "clientY")?,
                    button,
                ));
            }
        }
        initialize(scope, Event(args.this()), kind.into(), init);
        Ok(None)
    });
}

fn field_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prototype: v8::Local<'s, v8::ObjectTemplate>,
    name: &str,
    field: Field,
    attrs: v8::PropertyAttribute,
) {
    let key = v8::String::new(scope, name).unwrap();
    let data = v8::Integer::new_from_unsigned(scope, field as u32);
    let getter = v8::FunctionTemplate::builder(get_field)
        .data(data.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    prototype.set_accessor_property(key.into(), Some(getter), None, attrs);
}

fn get_field<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        let index = args.data().uint32_value(scope).unwrap() as usize;
        let interface = if (Field::ClientX as usize..=Field::Button as usize).contains(&index) {
            Interface::MouseEvent
        } else {
            Interface::Event
        };
        let event = event_receiver(scope, args.this().into(), interface)?;
        Ok(event
            .0
            .get_internal_field(scope, index)
            .and_then(|value| Value::try_from(value).ok()))
    });
}

pub(super) fn install_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    template: v8::Local<'s, v8::FunctionTemplate>,
    prototype: v8::Local<'s, v8::ObjectTemplate>,
) {
    for (name, field) in [
        ("type", Field::Type),
        ("target", Field::Target),
        ("currentTarget", Field::CurrentTarget),
        ("eventPhase", Field::Phase),
        ("bubbles", Field::Bubbles),
        ("cancelable", Field::Cancelable),
        ("defaultPrevented", Field::Canceled),
        ("timeStamp", Field::TimeStamp),
    ] {
        field_getter(scope, prototype, name, field, v8::PropertyAttribute::NONE);
    }
    for (value, name) in ["NONE", "CAPTURING_PHASE", "AT_TARGET", "BUBBLING_PHASE"]
        .into_iter()
        .enumerate()
    {
        let key = v8::String::new(scope, name).unwrap();
        let number = v8::Integer::new(scope, value as i32);
        let attrs = || v8::PropertyAttribute::READ_ONLY | v8::PropertyAttribute::DONT_DELETE;
        template.set_with_attr(key.into(), number.into(), attrs());
        prototype.set_with_attr(key.into(), number.into(), attrs());
    }
    method(scope, prototype, "stopPropagation", 0, stop_propagation);
    method(
        scope,
        prototype,
        "stopImmediatePropagation",
        0,
        stop_immediate,
    );
    method(scope, prototype, "preventDefault", 0, prevent_default);
}

pub(super) fn install_mouse<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prototype: v8::Local<'s, v8::ObjectTemplate>,
) {
    for (name, field) in [
        ("clientX", Field::ClientX),
        ("clientY", Field::ClientY),
        ("button", Field::Button),
    ] {
        field_getter(scope, prototype, name, field, v8::PropertyAttribute::NONE);
    }
}

fn stop_propagation<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        let event = event_receiver(scope, args.this().into(), Interface::Event)?;
        event.set_flags(scope, event.flags(scope) | STOP);
        Ok(None)
    });
}

fn stop_immediate<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        let event = event_receiver(scope, args.this().into(), Interface::Event)?;
        event.set_flags(scope, event.flags(scope) | STOP | STOP_IMMEDIATE);
        Ok(None)
    });
}

fn prevent_default<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        event_receiver(scope, args.this().into(), Interface::Event)?.cancel(scope);
        Ok(None)
    });
}

fn dispatch_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        let target = target_receiver(scope, args.this())?;
        convert::require(scope, &args, "EventTarget", "dispatchEvent", 1)?;
        let event = event_receiver(scope, args.get(0), Interface::Event)?;
        if event.flag(scope, DISPATCHING) {
            return Err(Throw::DomException {
                name: "InvalidStateError",
                message: "The event is being dispatched.",
            });
        }
        event.set(Field::Trusted, v8::Boolean::new(scope, false).into());
        // TODO(spec): Run activation behavior for script-dispatched MouseEvent clicks.
        let uncanceled = dispatch(scope, target, event, None)?;
        Ok(Some(v8::Boolean::new(scope, uncanceled).into()))
    });
}

fn dispatch<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Object<'s>,
    event: Event<'s>,
    target_override: Option<Object<'s>>,
) -> Result<bool, Throw<'s>> {
    let kind = event.get(scope, Field::Type).to_rust_string_lossy(scope);
    let mut path = vec![target];
    if let Some(node) = convert::wrapped_node(scope, target.into(), Interface::Node) {
        let ancestors = {
            let doc = doc(scope).borrow();
            std::iter::successors(doc.nodes[node].parent, |&id| doc.nodes[id].parent)
                .collect::<Vec<_>>()
        };
        let root = ancestors.last().copied().unwrap_or(node);
        for id in ancestors {
            path.push(wrap(scope, id)?);
        }
        if root == DOCUMENT && kind != "load" {
            path.push(scope.get_current_context().global(scope));
        }
    }

    event.set(Field::Target, target_override.unwrap_or(target).into());
    event.set_flags(scope, event.flags(scope) | DISPATCHING);
    for (index, &current) in path.iter().enumerate().rev() {
        invoke(
            scope,
            event,
            current,
            &kind,
            true,
            if index == 0 { 2 } else { 1 },
        );
    }
    for (index, &current) in path.iter().enumerate() {
        if index > 0 && !event.get(scope, Field::Bubbles).is_true() {
            break;
        }
        invoke(
            scope,
            event,
            current,
            &kind,
            false,
            if index == 0 { 2 } else { 3 },
        );
    }
    event.set(Field::CurrentTarget, v8::null(scope).into());
    event.set(Field::Phase, v8::Integer::new(scope, 0).into());
    event.set_flags(scope, 0);
    Ok(!event.get(scope, Field::Canceled).is_true())
}

fn invoke<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    event: Event<'s>,
    current: Object<'s>,
    kind: &str,
    capture: bool,
    phase: i32,
) {
    if event.flag(scope, STOP) {
        return;
    }
    event.set(Field::Phase, v8::Integer::new(scope, phase).into());
    event.set(Field::CurrentTarget, current.into());
    let key = key(scope, current, kind.to_owned());
    // Snapshot this invocation only. Removals mark entries in existing snapshots.
    let listeners = scope
        .get_slot::<State>()
        .unwrap()
        .bindings
        .events
        .get(&key)
        .cloned()
        .unwrap_or_default();
    for listener in listeners {
        if listener.removed.get() || listener.options.capture != capture {
            continue;
        }
        if listener.options.once {
            remove(scope, &key, &listener);
        }
        if listener.options.passive {
            event.set_flags(scope, event.flags(scope) | PASSIVE);
        }
        {
            v8::tc_scope!(let scope, scope);
            scope.set_verbose(true);
            guard(scope, None, |scope| {
                let (function, receiver, handler) = match &listener.callback {
                    Callback::Listener(callback) => {
                        let callback = v8::Local::new(scope, callback);
                        if let Ok(function) = v8::Local::<v8::Function>::try_from(callback) {
                            (function, current, false)
                        } else {
                            let method = property(scope, callback, "handleEvent")?;
                            let function =
                                v8::Local::<v8::Function>::try_from(method).map_err(|_| {
                                    convert::type_error(scope, "handleEvent is not callable")
                                })?;
                            (function, callback, false)
                        }
                    }
                    Callback::Handler(handler) => {
                        let Some(function) = super::handlers::function(scope, handler)? else {
                            return Ok(None);
                        };
                        (function, current, true)
                    }
                };
                let result = function
                    .call(scope, receiver.into(), &[event.0.into()])
                    .ok_or(Throw::Pending)?;
                if handler && result.is_false() {
                    event.cancel(scope);
                }
                Ok(None)
            });
        }
        event.set_flags(scope, event.flags(scope) & !PASSIVE);
        if event.flag(scope, STOP_IMMEDIATE) {
            break;
        }
    }
}

fn fire(scope: &mut v8::PinScope<'_, '_>, target: Target, kind: &str, mut init: Init) -> bool {
    let mut uncanceled = true;
    v8::tc_scope!(let scope, scope);
    scope.set_verbose(true);
    guard(scope, None, |scope| {
        let kind_value = v8::String::new(scope, kind).ok_or(Throw::StringTooLong)?;
        let window = scope.get_current_context().global(scope);
        let (target, override_target) = match target {
            Target::Window => (
                window,
                if kind == "load" {
                    Some(wrap(scope, DOCUMENT)?)
                } else {
                    None
                },
            ),
            Target::Document => (wrap(scope, DOCUMENT)?, None),
            Target::Node(node) => {
                if doc(scope).borrow().nodes.get(node).is_none() {
                    return Ok(None);
                }
                (wrap(scope, node)?, None)
            }
        };
        init.trusted = true;
        let interface = if init.mouse.is_some() {
            Interface::MouseEvent
        } else {
            Interface::Event
        };
        let event = Event(
            template(scope, interface)
                .instance_template(scope)
                .new_instance(scope)
                .ok_or(Throw::Pending)?,
        );
        initialize(scope, event, kind_value.into(), init);
        uncanceled = dispatch(scope, target, event, override_target)?;
        Ok(None)
    });
    uncanceled
}

impl super::super::Runtime {
    pub(crate) fn sync_handlers(&mut self) {
        self.with_context(super::sync_handlers);
    }

    pub(crate) fn set_ready_state(&mut self, value: &'static str) {
        self.with_context(|scope| super::set_ready_state(scope, value));
    }

    pub(crate) fn dispatch_click(&mut self, target: dom::NodeId, x: f32, y: f32) -> bool {
        let init = Init {
            bubbles: true,
            cancelable: true,
            mouse: Some((f64::from(x), f64::from(y), 0)),
            ..Init::default()
        };
        self.with_context(|scope| {
            super::super::with_checkpoint(scope, |scope| {
                fire(scope, Target::Node(target), "click", init)
            })
        })
    }

    pub(crate) fn fire(&mut self, target: Target, kind: &str) {
        let init = Init {
            bubbles: matches!(target, Target::Document | Target::Node(DOCUMENT))
                && kind == "DOMContentLoaded",
            ..Init::default()
        };
        self.with_context(|scope| {
            super::super::with_checkpoint(scope, |scope| fire(scope, target, kind, init))
        });
    }
}
