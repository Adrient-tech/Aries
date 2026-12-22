use crate::util::v8_string;

pub(super) const ADOPTED_STYLE_SHEETS_SLOT: &str = "__ariesAdoptedStyleSheets";
pub(super) const STYLE_SHEETS_SLOT: &str = "__ariesStyleSheets";
pub(super) const FONTS_SLOT: &str = "__ariesFonts";
pub(super) const FONT_FACE_SET_CONNECTED_FACES_SLOT: &str = "__ariesFontFaceSetConnectedFaces";
pub(super) const FONT_FACE_SET_CONNECTED_OWNER_FACES_SLOT: &str =
    "__ariesFontFaceSetConnectedOwnerFaces";
pub(super) const FONT_FACE_SET_OWNER_DOCUMENT_SLOT: &str = "__ariesFontFaceSetOwnerDocument";

pub(super) fn object_bool_property(
    scope: &mut v8::PinScope<'_, '_>,
    object: v8::Local<'_, v8::Object>,
    key: &str,
) -> Option<bool> {
    let key = v8_string(scope, key)?;
    let value = object.get(scope, key.into())?;
    if value.is_null_or_undefined() {
        return None;
    }
    Some(value.boolean_value(scope))
}
