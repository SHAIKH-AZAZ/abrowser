//! DOM §7.1 DOMTokenList, backed by the owning element's class attribute.

use dom::NodeId;

use super::{
    BindingResult, Interface, State, Throw, accessor, convert, doc, getter, guard, method,
    named_method, string, template,
};
use v8::MapFnTo;

const SPACE: [char; 5] = [' ', '\t', '\n', '\x0c', '\r'];

pub(super) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prototype: v8::Local<'s, v8::ObjectTemplate>,
) {
    getter(scope, prototype, "length", length);
    accessor(
        scope,
        prototype,
        "value",
        value,
        Some(set_value.map_fn_to()),
    );
    method(scope, prototype, "item", 1, item);
    method(scope, prototype, "contains", 1, contains);
    method(scope, prototype, "add", 0, add);
    method(scope, prototype, "remove", 0, remove);
    method(scope, prototype, "toggle", 1, toggle);
    method(scope, prototype, "replace", 2, replace);
    let iterator = v8::Symbol::get_iterator(scope);
    named_method(scope, prototype, iterator.into(), 0, iterate);
}

pub(super) fn class_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        let id = convert::receiver(scope, args.this(), Interface::Element)?;
        if let Some(list) = scope
            .get_slot::<State>()
            .unwrap()
            .bindings
            .class_lists
            .get(&id)
        {
            return Ok(Some(v8::Local::new(scope, list).into()));
        }
        let list = template(scope, Interface::DOMTokenList)
            .instance_template(scope)
            .new_instance(scope)
            .ok_or(Throw::Pending)?;
        let field = v8::Integer::new_from_unsigned(scope, u32::try_from(id).expect("DOM node ID"));
        assert!(list.set_internal_field(0, field.into()));
        let handle = v8::Global::new(scope, list);
        scope
            .get_slot_mut::<State>()
            .unwrap()
            .bindings
            .class_lists
            .insert(id, handle);
        Ok(Some(list.into()))
    });
}

fn tokens(scope: &v8::PinScope<'_, '_>, id: NodeId) -> Vec<String> {
    let doc = doc(scope).borrow();
    let mut tokens = Vec::new();
    for token in doc
        .attr(id, "class")
        .unwrap_or_default()
        .split(SPACE)
        .filter(|s| !s.is_empty())
    {
        if !tokens.iter().any(|existing| existing == token) {
            tokens.push(token.to_owned());
        }
    }
    tokens
}

fn update<'s>(
    scope: &v8::PinScope<'s, '_>,
    id: NodeId,
    tokens: &[String],
) -> Result<(), Throw<'s>> {
    let mut doc = doc(scope).borrow_mut();
    if !tokens.is_empty() || doc.attr(id, "class").is_some() {
        doc.set_attribute(id, "class", &tokens.join(" "))?;
    }
    Ok(())
}

fn validate(token: &str) -> Result<(), Throw<'static>> {
    if token.is_empty() {
        Err(Throw::DomException {
            name: "SyntaxError",
            message: "The token is empty.",
        })
    } else if token.contains(SPACE) {
        Err(Throw::DomException {
            name: "InvalidCharacterError",
            message: "The token contains whitespace.",
        })
    } else {
        Ok(())
    }
}

binding! {
    fn length(scope, id: DOMTokenList) {
        Ok(Some(v8::Integer::new_from_unsigned(scope, tokens(scope, id).len() as u32).into()))
    }
}

binding! {
    fn value(scope, id: DOMTokenList) {
        string(scope, Some(doc(scope).borrow().attr(id, "class").unwrap_or_default()))
    }
}

binding! {
    fn set_value(scope, id: DOMTokenList, args) {
        let value = convert::dom_string(scope, args.get(0))?;
        doc(scope).borrow_mut().set_attribute(id, "class", &value)?;
        Ok(None)
    }
}

binding! {
    fn item(scope, id: DOMTokenList, args) {
        convert::require(scope, &args, "DOMTokenList", "item", 1)?;
        let index = args.get(0).uint32_value(scope).ok_or(Throw::Pending)?;
        string(scope, tokens(scope, id).get(index as usize).map(String::as_str))
    }
}

binding! {
    fn contains(scope, id: DOMTokenList, args) {
        convert::require(scope, &args, "DOMTokenList", "contains", 1)?;
        let token = convert::dom_string(scope, args.get(0))?;
        Ok(Some(v8::Boolean::new(scope, tokens(scope, id).contains(&token)).into()))
    }
}

fn change<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    id: NodeId,
    args: &v8::FunctionCallbackArguments<'s>,
    add: bool,
) -> BindingResult<'s> {
    let requested = (0..args.length())
        .map(|i| convert::dom_string(scope, args.get(i)))
        .collect::<Result<Vec<_>, _>>()?;
    for token in &requested {
        validate(token)?;
    }
    let mut tokens = tokens(scope, id);
    if add {
        for token in requested {
            if !tokens.contains(&token) {
                tokens.push(token);
            }
        }
    } else {
        tokens.retain(|token| !requested.contains(token));
    }
    update(scope, id, &tokens)?;
    Ok(None)
}

binding! {
    fn add(scope, id: DOMTokenList, args) {
        change(scope, id, &args, true)
    }
}

binding! {
    fn remove(scope, id: DOMTokenList, args) {
        change(scope, id, &args, false)
    }
}

binding! {
    fn toggle(scope, id: DOMTokenList, args) {
        convert::require(scope, &args, "DOMTokenList", "toggle", 1)?;
        let token = convert::dom_string(scope, args.get(0))?;
        validate(&token)?;
        let mut tokens = tokens(scope, id);
        let index = tokens.iter().position(|existing| *existing == token);
        let force = args.get(1);
        let present = if force.is_undefined() { index.is_none() } else { force.boolean_value(scope) };
        match (index, present) {
            (Some(index), false) => { tokens.remove(index); update(scope, id, &tokens)?; }
            (None, true) => { tokens.push(token); update(scope, id, &tokens)?; }
            _ => {}
        }
        Ok(Some(v8::Boolean::new(scope, present).into()))
    }
}

binding! {
    fn replace(scope, id: DOMTokenList, args) {
        convert::require(scope, &args, "DOMTokenList", "replace", 2)?;
        let old = convert::dom_string(scope, args.get(0))?;
        let new = convert::dom_string(scope, args.get(1))?;
        // The empty-token check precedes whitespace validation for both arguments.
        if old.is_empty() || new.is_empty() {
            validate("")?;
        }
        validate(&old)?;
        validate(&new)?;
        let mut tokens = tokens(scope, id);
        let index = tokens.iter().position(|token| *token == old);
        if let Some(index) = index {
            if let Some(existing) = tokens.iter().position(|token| *token == new) {
                if existing != index {
                    tokens.remove(existing.max(index));
                    tokens[existing.min(index)] = new;
                }
            } else {
                tokens[index] = new;
            }
            update(scope, id, &tokens)?;
        }
        Ok(Some(v8::Boolean::new(scope, index.is_some()).into()))
    }
}

binding! {
    fn iterate(scope, id: DOMTokenList) {
        // TODO(spec): Iterate live indexed properties.
        let values = tokens(scope, id).iter().map(|token| {
            v8::String::new(scope, token).map(Into::into).ok_or(Throw::StringTooLong)
        }).collect::<Result<Vec<_>, _>>()?;
        let array = v8::Array::new_with_elements(scope, &values);
        let iterator = v8::Local::new(scope, &scope.get_slot::<State>().unwrap().bindings.array_iterator);
        Ok(Some(iterator.call(scope, array.into(), &[]).ok_or(Throw::Pending)?))
    }
}
