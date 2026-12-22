//! One WebGL method invocation: argument readers, handle creation and the
//! result type the dispatcher turns into a JavaScript value.

use super::state::{
    KIND_SLOT, Kind, NAME_SLOT, OBJECTS_SLOT, OWNER_SLOT, WebGlState,
};
use crate::util::{get_private_value, global_constructor_prototype, set_private_value, throw_type_error};

/// What a method hands back to the dispatcher.
pub(super) enum Ret<'s> {
    Undefined,
    Null,
    Bool(bool),
    Int(i32),
    Uint(u32),
    Num(f64),
    Str(String),
    Val(v8::Local<'s, v8::Value>),
}

pub(super) struct Call<'a, 's, 'i> {
    pub(super) scope: &'a mut v8::PinScope<'s, 'i>,
    pub(super) args: &'a v8::FunctionCallbackArguments<'s>,
    pub(super) st: &'a mut WebGlState,
    pub(super) this: v8::Local<'s, v8::Object>,
}

/// Bytes copied out of an `ArrayBufferView` / `ArrayBuffer` argument.
pub(super) struct Bytes {
    pub(super) data: Vec<u8>,
    /// Size of one element of the source typed array (1 for DataView/ArrayBuffer).
    pub(super) element: usize,
}

/// Converts a script argument to the Rust type a GL entry point takes.
pub(super) trait ArgConv: Sized {
    fn conv(call: &mut Call<'_, '_, '_>, index: i32) -> Self;
}

impl ArgConv for u32 {
    fn conv(call: &mut Call<'_, '_, '_>, index: i32) -> Self {
        call.u32(index)
    }
}
impl ArgConv for i32 {
    fn conv(call: &mut Call<'_, '_, '_>, index: i32) -> Self {
        call.i32(index)
    }
}
impl ArgConv for f32 {
    fn conv(call: &mut Call<'_, '_, '_>, index: i32) -> Self {
        call.f64(index) as f32
    }
}
impl ArgConv for isize {
    fn conv(call: &mut Call<'_, '_, '_>, index: i32) -> Self {
        call.f64(index) as isize
    }
}
/// `GLboolean`: any script value, by truthiness.
impl ArgConv for u8 {
    fn conv(call: &mut Call<'_, '_, '_>, index: i32) -> Self {
        u8::from(call.bool(index))
    }
}

impl<'a, 's, 'i> Call<'a, 's, 'i> {
    pub(super) fn argc(&self) -> i32 {
        self.args.length()
    }

    pub(super) fn val(&self, index: i32) -> v8::Local<'s, v8::Value> {
        self.args.get(index)
    }

    pub(super) fn is_nullish(&self, index: i32) -> bool {
        self.args.get(index).is_null_or_undefined()
    }

    pub(super) fn u32(&mut self, index: i32) -> u32 {
        self.args
            .get(index)
            .uint32_value(self.scope)
            .unwrap_or_default()
    }

    pub(super) fn i32(&mut self, index: i32) -> i32 {
        self.args
            .get(index)
            .int32_value(self.scope)
            .unwrap_or_default()
    }

    pub(super) fn f64(&mut self, index: i32) -> f64 {
        self.args
            .get(index)
            .number_value(self.scope)
            .unwrap_or_default()
    }

    pub(super) fn bool(&mut self, index: i32) -> bool {
        self.args.get(index).boolean_value(self.scope)
    }

    pub(super) fn string(&mut self, index: i32) -> String {
        self.args
            .get(index)
            .to_string(self.scope)
            .map(|value| value.to_rust_string_lossy(self.scope))
            .unwrap_or_default()
    }

    pub(super) fn arg<T: ArgConv>(&mut self, index: i32) -> T {
        T::conv(&mut *self, index)
    }

    pub(super) fn err(&mut self, code: u32) {
        self.st.set_error(code);
    }

    pub(super) fn gl_error_invalid_value(&mut self) {
        self.err(0x0501);
    }

    pub(super) fn gl_error_invalid_operation(&mut self) {
        self.err(0x0502);
    }

    pub(super) fn gl_error_invalid_enum(&mut self) {
        self.err(0x0500);
    }

    /// A handle argument: `Some(0)` for null/undefined, `Some(name)` for a
    /// handle of `kind`, `None` (after throwing a TypeError) otherwise.
    pub(super) fn handle(&mut self, index: i32, kind: Kind) -> Option<u32> {
        let value = self.args.get(index);
        if value.is_null_or_undefined() {
            return Some(0);
        }
        if let Ok(object) = v8::Local::<v8::Object>::try_from(value)
            && let Some(kind_value) = get_private_value(self.scope, object, KIND_SLOT)
            && kind_value.int32_value(self.scope) == Some(kind as i32)
            && let Some(name) = get_private_value(self.scope, object, NAME_SLOT)
            && let Some(name) = name.uint32_value(self.scope)
        {
            return Some(name);
        }
        throw_type_error(
            self.scope,
            &format!(
                "Failed to execute on WebGL: parameter {} is not of type '{}'.",
                index + 1,
                kind.interface()
            ),
        );
        None
    }

    /// A WebGLUniformLocation argument: `None` for null (calls become no-ops).
    pub(super) fn location(&mut self, index: i32) -> Option<i32> {
        let name = self.handle(index, Kind::UniformLocation)?;
        // Location 0 is a valid GL location; handles store location + 1 so a
        // null handle (0) stays distinguishable.
        name.checked_sub(1).map(|location| location as i32)
    }

    /// Copy of the bytes of a typed array / DataView / ArrayBuffer argument.
    pub(super) fn bytes(&mut self, index: i32) -> Option<Bytes> {
        let value = self.args.get(index);
        let data = aries_v8_util::buffer_source_bytes_from_value(self.scope, value)?;
        let element = v8::Local::<v8::TypedArray>::try_from(value)
            .ok()
            .and_then(|array| {
                let length = array.length();
                (length > 0).then(|| data.len() / length)
            })
            .filter(|size| *size > 0)
            .unwrap_or(1);
        Some(Bytes { data, element })
    }

    /// A numeric list from a typed array or a plain JS array.
    fn numbers(&mut self, index: i32) -> Option<Vec<f64>> {
        let value = self.args.get(index);
        let array = v8::Local::<v8::Array>::try_from(value).ok()?;
        let mut out = Vec::with_capacity(array.length() as usize);
        for i in 0..array.length() {
            let item = array.get_index(self.scope, i)?;
            out.push(item.number_value(self.scope).unwrap_or_default());
        }
        Some(out)
    }

    pub(super) fn f32s(&mut self, index: i32) -> Option<Vec<f32>> {
        if let Some(bytes) = self.bytes(index) {
            return Some(
                bytes
                    .data
                    .chunks_exact(4)
                    .map(|chunk| f32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                    .collect(),
            );
        }
        self.numbers(index)
            .map(|values| values.into_iter().map(|value| value as f32).collect())
    }

    pub(super) fn i32s(&mut self, index: i32) -> Option<Vec<i32>> {
        if let Some(bytes) = self.bytes(index) {
            return Some(
                bytes
                    .data
                    .chunks_exact(4)
                    .map(|chunk| i32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                    .collect(),
            );
        }
        self.numbers(index)
            .map(|values| values.into_iter().map(|value| value as i32).collect())
    }

    pub(super) fn u32s(&mut self, index: i32) -> Option<Vec<u32>> {
        if let Some(bytes) = self.bytes(index) {
            return Some(
                bytes
                    .data
                    .chunks_exact(4)
                    .map(|chunk| u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                    .collect(),
            );
        }
        self.numbers(index)
            .map(|values| values.into_iter().map(|value| value as u32).collect())
    }

    /// A list of strings (for `transformFeedbackVaryings`).
    pub(super) fn strings(&mut self, index: i32) -> Option<Vec<String>> {
        let array = v8::Local::<v8::Array>::try_from(self.args.get(index)).ok()?;
        let mut out = Vec::new();
        for i in 0..array.length() {
            let item = array.get_index(self.scope, i)?;
            let text = item
                .to_string(self.scope)
                .map(|text| text.to_rust_string_lossy(self.scope))?;
            out.push(text);
        }
        Some(out)
    }

    // --- JavaScript object helpers -------------------------------------

    pub(super) fn new_string(&mut self, text: &str) -> v8::Local<'s, v8::Value> {
        match v8::String::new(self.scope, text) {
            Some(text) => text.into(),
            None => v8::String::empty(self.scope).into(),
        }
    }

    pub(super) fn array_buffer(&mut self, bytes: Vec<u8>) -> v8::Local<'s, v8::ArrayBuffer> {
        let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
        v8::ArrayBuffer::with_backing_store(self.scope, &store)
    }

    pub(super) fn f32_array(&mut self, values: &[f32]) -> Ret<'s> {
        let bytes: Vec<u8> = values.iter().flat_map(|value| value.to_ne_bytes()).collect();
        let buffer = self.array_buffer(bytes);
        match v8::Float32Array::new(self.scope, buffer, 0, values.len()) {
            Some(array) => Ret::Val(array.into()),
            None => Ret::Null,
        }
    }

    pub(super) fn i32_array(&mut self, values: &[i32]) -> Ret<'s> {
        let bytes: Vec<u8> = values.iter().flat_map(|value| value.to_ne_bytes()).collect();
        let buffer = self.array_buffer(bytes);
        match v8::Int32Array::new(self.scope, buffer, 0, values.len()) {
            Some(array) => Ret::Val(array.into()),
            None => Ret::Null,
        }
    }

    pub(super) fn u32_array(&mut self, values: &[u32]) -> Ret<'s> {
        let bytes: Vec<u8> = values.iter().flat_map(|value| value.to_ne_bytes()).collect();
        let buffer = self.array_buffer(bytes);
        match v8::Uint32Array::new(self.scope, buffer, 0, values.len()) {
            Some(array) => Ret::Val(array.into()),
            None => Ret::Null,
        }
    }

    pub(super) fn bool_array(&mut self, values: &[bool]) -> Ret<'s> {
        let items: Vec<v8::Local<'s, v8::Value>> = values
            .iter()
            .map(|value| v8::Boolean::new(self.scope, *value).into())
            .collect();
        Ret::Val(v8::Array::new_with_elements(self.scope, &items).into())
    }

    /// Create a handle object for a GL object name, registering it so
    /// `getParameter` can return the same object later.
    pub(super) fn new_handle(&mut self, kind: Kind, name: u32) -> v8::Local<'s, v8::Object> {
        let object = v8::Object::new(self.scope);
        if let Some(prototype) = global_constructor_prototype(self.scope, kind.interface()) {
            let _ = object.set_prototype(self.scope, prototype.into());
        }
        let kind_value = v8::Integer::new(self.scope, kind as i32);
        set_private_value(self.scope, object, KIND_SLOT, kind_value.into());
        let name_value = v8::Number::new(self.scope, f64::from(name));
        set_private_value(self.scope, object, NAME_SLOT, name_value.into());
        let owner = v8::Number::new(self.scope, f64::from(self.st.id));
        set_private_value(self.scope, object, OWNER_SLOT, owner.into());
        if !matches!(kind, Kind::UniformLocation | Kind::Sync) {
            self.remember(kind, name, object);
        }
        object
    }

    fn objects_table(&mut self) -> Option<v8::Local<'s, v8::Object>> {
        if let Some(table) = get_private_value(self.scope, self.this, OBJECTS_SLOT)
            && let Ok(table) = v8::Local::<v8::Object>::try_from(table)
        {
            return Some(table);
        }
        let table = v8::Object::new(self.scope);
        let null = v8::null(self.scope);
        let _ = table.set_prototype(self.scope, null.into());
        set_private_value(self.scope, self.this, OBJECTS_SLOT, table.into());
        Some(table)
    }

    fn table_key(&mut self, kind: Kind, name: u32) -> Option<v8::Local<'s, v8::Value>> {
        v8::String::new(self.scope, &format!("{}:{name}", kind as i32)).map(Into::into)
    }

    fn remember(&mut self, kind: Kind, name: u32, object: v8::Local<'s, v8::Object>) {
        let Some(table) = self.objects_table() else {
            return;
        };
        if let Some(key) = self.table_key(kind, name) {
            let _ = table.set(self.scope, key, object.into());
        }
    }

    /// Forget a deleted object.
    pub(super) fn forget(&mut self, kind: Kind, name: u32) {
        let Some(table) = self.objects_table() else {
            return;
        };
        if let Some(key) = self.table_key(kind, name) {
            let _ = table.delete(self.scope, key);
        }
    }

    /// The handle object the page created for `name`, or null.
    pub(super) fn find_handle(&mut self, kind: Kind, name: u32) -> Ret<'s> {
        if name == 0 {
            return Ret::Null;
        }
        let Some(table) = self.objects_table() else {
            return Ret::Null;
        };
        let Some(key) = self.table_key(kind, name) else {
            return Ret::Null;
        };
        match table.get(self.scope, key) {
            Some(value) if value.is_object() => Ret::Val(value),
            _ => Ret::Null,
        }
    }

    /// Plain object with own data properties (used for WebGLActiveInfo and
    /// WebGLShaderPrecisionFormat results).
    pub(super) fn info_object(
        &mut self,
        interface: &str,
        fields: &[(&str, v8::Local<'s, v8::Value>)],
    ) -> v8::Local<'s, v8::Object> {
        let object = v8::Object::new(self.scope);
        if let Some(prototype) = global_constructor_prototype(self.scope, interface) {
            let _ = object.set_prototype(self.scope, prototype.into());
        }
        for (name, value) in fields {
            if let Some(key) = v8::String::new(self.scope, name) {
                let _ = object.create_data_property(self.scope, key.into(), *value);
            }
        }
        object
    }

    /// Write bytes into the memory of a typed array argument (for readPixels
    /// and getBufferSubData). Returns false when the view is too small.
    pub(super) fn write_into_view(&mut self, index: i32, byte_offset: usize, data: &[u8]) -> bool {
        let value = self.args.get(index);
        let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(value) else {
            return false;
        };
        let Some(store) = view.get_backing_store() else {
            return false;
        };
        let Some(base) = store.data() else {
            return false;
        };
        let start = view.byte_offset() + byte_offset;
        if byte_offset > view.byte_length() || data.len() > view.byte_length() - byte_offset {
            return false;
        }
        // SAFETY: the range [start, start + data.len()) lies inside the view,
        // which lies inside the backing store. No script runs while writing.
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr(),
                base.as_ptr().cast::<u8>().add(start),
                data.len(),
            );
        }
        true
    }

    /// Byte length of a typed-array/ArrayBuffer argument, 0 when it is not one.
    pub(super) fn view_byte_length(&self, index: i32) -> usize {
        let value = self.args.get(index);
        if let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(value) {
            return view.byte_length();
        }
        if let Ok(buffer) = v8::Local::<v8::ArrayBuffer>::try_from(value) {
            return buffer.byte_length();
        }
        0
    }

    /// Run `f` with the context current. Used by every method that touches GL.
    pub(super) fn bind(&mut self) {
        self.st.ctx.make_current();
    }
}

/// Call a GL entry point on the call's context.
macro_rules! gl {
    ($call:expr, $function:ident ( $( $argument:expr ),* $(,)? )) => {{
        let function = $call.st.ctx.gl.$function;
        // SAFETY: the dispatcher made the context current and all pointer
        // arguments point at live data owned by the caller.
        #[allow(unused_unsafe)]
        let result = unsafe { function( $( $argument ),* ) };
        result
    }};
}
pub(super) use gl;

/// Define a method that forwards its arguments, converted to the given Rust
/// types, to one GL entry point and returns undefined.
macro_rules! simple {
    ($name:ident, $function:ident, ( $( $ty:ty ),* )) => {
        pub(super) fn $name<'s>(c: &mut super::call::Call<'_, 's, '_>) -> super::call::Ret<'s> {
            #[allow(unused_mut, unused_assignments, unused_variables)]
            let mut index = 0i32;
            let function = c.st.ctx.gl.$function;
            #[allow(unused_unsafe)]
            let _ = unsafe {
                function( $( { let value: $ty = c.arg::<$ty>(index); index += 1; value } ),* )
            };
            super::call::Ret::Undefined
        }
    };
}
pub(super) use simple;

/// Like `simple!` but the first argument is a WebGLUniformLocation; a null
/// location makes the call a no-op, as the WebGL specification requires.
macro_rules! uniform_scalar {
    ($name:ident, $function:ident, ( $( $ty:ty ),* )) => {
        pub(super) fn $name<'s>(c: &mut super::call::Call<'_, 's, '_>) -> super::call::Ret<'s> {
            let Some(location) = c.location(0) else {
                return super::call::Ret::Undefined;
            };
            #[allow(unused_mut, unused_assignments, unused_variables)]
            let mut index = 1i32;
            let function = c.st.ctx.gl.$function;
            #[allow(unused_unsafe)]
            let _ = unsafe {
                function(location, $( { let value: $ty = c.arg::<$ty>(index); index += 1; value } ),* )
            };
            super::call::Ret::Undefined
        }
    };
}
pub(super) use uniform_scalar;
