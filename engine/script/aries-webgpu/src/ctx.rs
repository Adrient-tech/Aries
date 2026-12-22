//! Call context and descriptor-reading helpers shared by the WebGPU classes.

use std::{any::Any, rc::Rc};

use aries_v8_util::{get_private_value, set_private_value, throw_type_error};

use crate::{classes, store};

/// Private slot holding the id of the native object behind a script wrapper.
pub(crate) const ID_SLOT: &str = "__ariesGpuId";

/// What a method returns to the dispatcher.
pub(crate) enum Out<'s> {
    Undefined,
    Value(v8::Local<'s, v8::Value>),
    /// An exception is already pending on the isolate.
    Fail,
}

pub(crate) struct Ctx<'a, 's, 'i> {
    pub(crate) scope: &'a mut v8::PinScope<'s, 'i>,
    pub(crate) args: &'a v8::FunctionCallbackArguments<'s>,
    pub(crate) this: v8::Local<'s, v8::Object>,
}

pub(crate) type Method = for<'a, 's, 'i> fn(&mut Ctx<'a, 's, 'i>) -> Out<'s>;

pub(crate) fn object_id<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
) -> Option<u32> {
    get_private_value(scope, object, ID_SLOT)?.uint32_value(scope)
}

/// The native object a script value stands for, if it is a `T`.
pub(crate) fn entry_of<'s, T: Any>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<'s, v8::Value>,
) -> Option<Rc<T>> {
    let object = v8::Local::<v8::Object>::try_from(value).ok()?;
    store::get::<T>(object_id(scope, object)?)
}

impl<'a, 's, 'i> Ctx<'a, 's, 'i> {
    pub(crate) fn argc(&self) -> i32 {
        self.args.length()
    }

    pub(crate) fn arg(&self, index: i32) -> v8::Local<'s, v8::Value> {
        self.args.get(index)
    }

    pub(crate) fn throw_type(&mut self, message: &str) -> Out<'s> {
        throw_type_error(self.scope, message);
        Out::Fail
    }

    /// The native object behind `this`.
    pub(crate) fn entry<T: Any>(&mut self) -> Option<Rc<T>> {
        let found = object_id(self.scope, self.this).and_then(store::get::<T>);
        if found.is_none() {
            throw_type_error(self.scope, "Illegal invocation");
        }
        found
    }

    /// The native object behind argument `index`, which must be a `T`.
    pub(crate) fn arg_entry<T: Any>(&mut self, index: i32, interface: &str) -> Option<Rc<T>> {
        let value = self.args.get(index);
        let found = entry_of::<T>(self.scope, value);
        if found.is_none() {
            throw_type_error(
                self.scope,
                &format!("Argument {} is not of type '{interface}'.", index + 1),
            );
        }
        found
    }

    /// Argument `index` as an object, or `None` when it is undefined.
    /// Anything else that is not an object is a TypeError.
    pub(crate) fn dictionary(&mut self, index: i32) -> Result<Option<v8::Local<'s, v8::Object>>, ()> {
        let value = self.args.get(index);
        if value.is_undefined() {
            return Ok(None);
        }
        match v8::Local::<v8::Object>::try_from(value) {
            Ok(object) => Ok(Some(object)),
            Err(_) => {
                throw_type_error(self.scope, &format!("Argument {} is not an object.", index + 1));
                Err(())
            }
        }
    }

    pub(crate) fn number(&mut self, index: i32) -> f64 {
        self.args
            .get(index)
            .number_value(self.scope)
            .unwrap_or_default()
    }

    pub(crate) fn uint(&mut self, index: i32) -> u32 {
        self.args
            .get(index)
            .uint32_value(self.scope)
            .unwrap_or_default()
    }

    pub(crate) fn string(&mut self, index: i32) -> String {
        self.args
            .get(index)
            .to_string(self.scope)
            .map(|text| text.to_rust_string_lossy(self.scope))
            .unwrap_or_default()
    }

    /// A promise already resolved with `value`.
    pub(crate) fn resolved(&mut self, value: v8::Local<'s, v8::Value>) -> Out<'s> {
        let Some(resolver) = v8::PromiseResolver::new(self.scope) else {
            return Out::Undefined;
        };
        let _ = resolver.resolve(self.scope, value);
        Out::Value(resolver.get_promise(self.scope).into())
    }

    /// A promise already rejected with a DOMException of the given name.
    pub(crate) fn rejected(&mut self, name: &'static str, message: &str) -> Out<'s> {
        let Some(resolver) = v8::PromiseResolver::new(self.scope) else {
            return Out::Undefined;
        };
        let error = aries_v8_util::dom_exception_value(self.scope, name, message);
        let _ = resolver.reject(self.scope, error);
        Out::Value(resolver.get_promise(self.scope).into())
    }

    /// Wrap a native object in a script object of the given WebGPU class.
    pub(crate) fn wrap<T: Any>(
        &mut self,
        class: &str,
        label: Option<String>,
        entry: T,
    ) -> Option<v8::Local<'s, v8::Object>> {
        wrap(self.scope, class, label, entry)
    }

    pub(crate) fn text(&mut self, text: &str) -> v8::Local<'s, v8::Value> {
        match v8::String::new(self.scope, text) {
            Some(text) => text.into(),
            None => v8::String::empty(self.scope).into(),
        }
    }
}

/// Create the script object for `entry`: prototype of `class`, the id slot and
/// an own `label` attribute.
pub(crate) fn wrap<'s, T: Any>(
    scope: &mut v8::PinScope<'s, '_>,
    class: &str,
    label: Option<String>,
    entry: T,
) -> Option<v8::Local<'s, v8::Object>> {
    let prototype = classes::prototype(scope, class)?;
    let id = store::insert(entry);
    let object = v8::Object::new(scope);
    object.set_prototype(scope, prototype.into())?;
    let id_value = v8::Number::new(scope, f64::from(id));
    set_private_value(scope, object, ID_SLOT, id_value.into());
    let label = v8::String::new(scope, &label.unwrap_or_default())?;
    set_data(scope, object, "label", label.into());
    Some(object)
}

/// Define an own, writable, enumerable data property.
pub(crate) fn set_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
    value: v8::Local<'s, v8::Value>,
) {
    if let Some(key) = v8::String::new(scope, name) {
        let _ = object.create_data_property(scope, key.into(), value);
    }
}

pub(crate) fn set_number<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
    value: f64,
) {
    let value = v8::Number::new(scope, value);
    set_data(scope, object, name, value.into());
}

pub(crate) fn set_string<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
    value: &str,
) {
    if let Some(value) = v8::String::new(scope, value) {
        set_data(scope, object, name, value.into());
    }
}

// --- Dictionary readers ------------------------------------------------------

pub(crate) fn prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
) -> Option<v8::Local<'s, v8::Value>> {
    let key = v8::String::new(scope, name)?;
    let value = object.get(scope, key.into())?;
    (!value.is_undefined()).then_some(value)
}

pub(crate) fn prop_string<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
) -> Option<String> {
    let value = prop(scope, object, name)?;
    value
        .to_string(scope)
        .map(|text| text.to_rust_string_lossy(scope))
}

pub(crate) fn prop_f64<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
) -> Option<f64> {
    prop(scope, object, name)?.number_value(scope)
}

pub(crate) fn prop_u32<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
) -> Option<u32> {
    prop(scope, object, name)?.uint32_value(scope)
}

pub(crate) fn prop_bool<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
) -> Option<bool> {
    Some(prop(scope, object, name)?.boolean_value(scope))
}

pub(crate) fn prop_object<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
) -> Option<v8::Local<'s, v8::Object>> {
    v8::Local::<v8::Object>::try_from(prop(scope, object, name)?).ok()
}

/// Items of a script array (sequence).
pub(crate) fn array_items<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<'s, v8::Value>,
) -> Option<Vec<v8::Local<'s, v8::Value>>> {
    let array = v8::Local::<v8::Array>::try_from(value).ok()?;
    let mut items = Vec::with_capacity(array.length() as usize);
    for index in 0..array.length() {
        items.push(array.get_index(scope, index)?);
    }
    Some(items)
}

/// Parse an enum-valued member; unknown text throws a TypeError.
pub(crate) fn prop_enum<'s, T>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
    parse: fn(&str) -> Option<T>,
    interface: &str,
) -> Result<Option<T>, ()> {
    let Some(text) = prop_string(scope, object, name) else {
        return Ok(None);
    };
    match parse(&text) {
        Some(value) => Ok(Some(value)),
        None => {
            throw_type_error(
                scope,
                &format!("The provided value '{text}' is not a valid enum value of type {interface}."),
            );
            Err(())
        }
    }
}
