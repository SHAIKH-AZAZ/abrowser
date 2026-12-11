//! Web IDL §3.2.8 operations and §3.2.17 ECMAScript conversions.

use dom::{DomError, NodeId};

use super::{Interface, Throw, template};

pub(super) fn receiver<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: v8::Local<'s, v8::Object>,
    interface: Interface,
) -> Result<NodeId, Throw<'s>> {
    wrapped_node(scope, this.into(), interface)
        .ok_or_else(|| type_error(scope, "Illegal invocation"))
}

pub(super) fn wrapped_node<'s>(
    scope: &v8::PinScope<'s, '_>,
    value: v8::Local<'s, v8::Value>,
    interface: Interface,
) -> Option<NodeId> {
    if !template(scope, interface).has_instance(value) {
        return None;
    }
    let this = v8::Local::<v8::Object>::try_from(value).ok()?;
    let field = v8::Local::<v8::Integer>::try_from(this.get_internal_field(scope, 0)?).ok()?;
    NodeId::try_from(field.value()).ok()
}

pub(super) fn type_error<'s>(scope: &mut v8::PinScope<'s, '_>, message: &str) -> Throw<'s> {
    let message = v8::String::new(scope, message).unwrap();
    Throw::Exception(v8::Exception::type_error(scope, message))
}

pub(super) fn require<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    interface: &str,
    operation: &str,
    count: i32,
) -> Result<(), Throw<'s>> {
    let actual = args.length();
    if actual >= count {
        return Ok(());
    }
    let noun = if count == 1 { "argument" } else { "arguments" };
    Err(type_error(
        scope,
        &format!(
            "Failed to execute '{operation}' on '{interface}': {count} {noun} required, but only {actual} present."
        ),
    ))
}

pub(super) fn node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    index: i32,
    operation: &str,
) -> Result<NodeId, Throw<'s>> {
    wrapped_node(scope, args.get(index), Interface::Node).ok_or_else(|| {
        type_error(
            scope,
            &format!(
                "Failed to execute '{operation}' on 'Node': parameter {} is not of type 'Node'.",
                index + 1
            ),
        )
    })
}

pub(super) fn nullable_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    index: i32,
    operation: &str,
) -> Result<Option<NodeId>, Throw<'s>> {
    if args.get(index).is_null_or_undefined() {
        Ok(None)
    } else {
        node(scope, args, index, operation).map(Some)
    }
}

pub(super) fn dom_string<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<'s, v8::Value>,
) -> Result<String, Throw<'s>> {
    // TODO(spec): Preserve lone UTF-16 surrogates once the DOM can store them.
    let value = value.to_string(scope).ok_or(Throw::Pending)?;
    Ok(value.to_rust_string_lossy(scope))
}

impl From<DomError> for Throw<'_> {
    fn from(error: DomError) -> Self {
        let (name, message) = match error {
            DomError::HierarchyRequest => {
                ("HierarchyRequestError", "The node cannot be inserted here.")
            }
            DomError::NotFound => ("NotFoundError", "The node is not a child of this parent."),
            DomError::InvalidCharacter => (
                "InvalidCharacterError",
                "The name contains invalid characters.",
            ),
        };
        Self::DomException { name, message }
    }
}
