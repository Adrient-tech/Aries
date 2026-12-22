use super::super::*;
use crate::util::get_private_value;
use crate::web_api_interfaces;
use aries_webapi_declare::{WebApiFunctionTemplate, WebApiObject};

use aries_webapi::media_device_info as info;

const MEDIA_DEVICES_ONDEVICECHANGE_SLOT: &str = "__ariesMediaDevicesOndevicechange";

#[derive(Default, WebApiObject)]
#[webapi(interface = web_api_interfaces::MediaDevices)]
struct MediaDevicesObjectDeclaration {
    #[webapi(slot = SIMPLE_EVENT_TARGET_LISTENERS_SLOT, init = "null_object")]
    event_listeners: (),

    #[webapi(slot = MEDIA_DEVICES_ONDEVICECHANGE_SLOT, init = "null")]
    ondevicechange: (),
}

#[derive(WebApiFunctionTemplate)]
#[webapi(interface = web_api_interfaces::MediaDevices, enumerable)]
struct MediaDevicesPrototypeDeclaration {
    // enumerateDevices, getUserMedia and getDisplayMedia are installed by
    // media_capture/media_capture.js on top of aries-capture.
    #[webapi(accessor_property, getter = ondevicechange_getter, setter = ondevicechange_setter)]
    ondevicechange: (),
}

pub(super) fn build_media_devices_object<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<v8::Local<'s, v8::Object>> {
    MediaDevicesObjectDeclaration::default().bind(scope).ok()
}

pub(super) fn install_media_devices_template_bindings<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    template: v8::Local<'s, v8::FunctionTemplate>,
    name: &str,
) {
    if name == "MediaDevices" {
        MediaDevicesPrototypeDeclaration::initialize_prototype_template(
            scope,
            template.prototype_template(scope),
        );
    } else {
        info::install(scope, template, name);
    }
}

fn ondevicechange_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let value = get_private_value(scope, args.this(), MEDIA_DEVICES_ONDEVICECHANGE_SLOT)
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(value);
}

fn ondevicechange_setter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'s, v8::Value>,
) {
    simple_object_event_set_handler(
        scope,
        args.this(),
        "devicechange",
        MEDIA_DEVICES_ONDEVICECHANGE_SLOT,
        args.get(0),
    );
}
