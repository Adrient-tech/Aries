//! Gamepad API over Linux evdev (`/dev/input/event*`).
//!
//! `gamepad.snapshot` polls the kernel state of every pad (one ioctl each), so
//! nothing runs while no page asks. The device list is rescanned at most once
//! per second. Pads that look like the usual Xbox / PlayStation layout are
//! reported with the W3C "standard" mapping.
//!
//! Needs read access to `/dev/input/event*` (the `input` group or a udev
//! uaccess rule, which most desktop distributions already add for pads).
//! Not implemented: force feedback (`vibrationActuator` stays null).

use crate::error::Result;
use crate::util::lock;
use evdev::{AbsoluteAxisCode, Device, KeyCode};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Pad {
    path: PathBuf,
    device: Device,
    id: String,
}

#[derive(Default)]
struct State {
    /// Index in this vector is the Gamepad.index the page sees.
    slots: Vec<Option<Pad>>,
    scanned: Option<Instant>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn is_gamepad(device: &Device) -> bool {
    let keys = device.supported_keys();
    let has_button = keys.is_some_and(|k| k.contains(KeyCode::BTN_SOUTH) || k.contains(KeyCode::BTN_TRIGGER));
    let has_stick = device
        .supported_absolute_axes()
        .is_some_and(|a| a.contains(AbsoluteAxisCode::ABS_X));
    has_button && has_stick
}

fn rescan(state: &mut State) {
    if state.scanned.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
        return;
    }
    state.scanned = Some(Instant::now());
    for (path, device) in evdev::enumerate() {
        if !is_gamepad(&device) || state.slots.iter().flatten().any(|p| p.path == path) {
            continue;
        }
        let input = device.input_id();
        let name = device.name().unwrap_or("Gamepad").to_owned();
        let id = format!("{name} (Vendor: {:04x} Product: {:04x})", input.vendor(), input.product());
        let pad = Pad { path, device, id };
        match state.slots.iter().position(Option::is_none) {
            Some(free) => state.slots[free] = Some(pad),
            None => state.slots.push(Some(pad)),
        }
    }
}

fn button(pressed: bool) -> Value {
    json!({ "pressed": pressed, "touched": pressed, "value": if pressed { 1.0 } else { 0.0 } })
}

fn trigger(value: f64) -> Value {
    json!({ "pressed": value > 0.5, "touched": value > 0.0, "value": value })
}

fn read(pad: &Pad) -> Option<Value> {
    let keys = pad.device.get_key_state().ok()?;
    let abs = pad.device.get_abs_state().ok()?;
    let supported = pad.device.supported_absolute_axes();
    let has = |code: AbsoluteAxisCode| supported.is_some_and(|a| a.contains(code));
    let range = |code: AbsoluteAxisCode| {
        let info = abs[code.0 as usize];
        (info.value as f64, info.minimum as f64, info.maximum as f64)
    };
    let signed = |code: AbsoluteAxisCode| {
        if !has(code) {
            return 0.0;
        }
        let (v, lo, hi) = range(code);
        if hi <= lo { 0.0 } else { (2.0 * (v - lo) / (hi - lo) - 1.0).clamp(-1.0, 1.0) }
    };
    let unsigned = |code: AbsoluteAxisCode| {
        let (v, lo, hi) = range(code);
        if hi <= lo { 0.0 } else { ((v - lo) / (hi - lo)).clamp(0.0, 1.0) }
    };
    let key = |code: KeyCode| keys.contains(code);
    let hat_x = abs[AbsoluteAxisCode::ABS_HAT0X.0 as usize].value;
    let hat_y = abs[AbsoluteAxisCode::ABS_HAT0Y.0 as usize].value;
    let left_trigger = if has(AbsoluteAxisCode::ABS_Z) && !key(KeyCode::BTN_TL2) {
        trigger(unsigned(AbsoluteAxisCode::ABS_Z))
    } else {
        button(key(KeyCode::BTN_TL2))
    };
    let right_trigger = if has(AbsoluteAxisCode::ABS_RZ) && !key(KeyCode::BTN_TR2) {
        trigger(unsigned(AbsoluteAxisCode::ABS_RZ))
    } else {
        button(key(KeyCode::BTN_TR2))
    };
    // Standard mapping order: A B X Y LB RB LT RT Back Start LS RS Up Down Left Right Home.
    let buttons = vec![
        button(key(KeyCode::BTN_SOUTH)),
        button(key(KeyCode::BTN_EAST)),
        button(key(KeyCode::BTN_WEST)),
        button(key(KeyCode::BTN_NORTH)),
        button(key(KeyCode::BTN_TL)),
        button(key(KeyCode::BTN_TR)),
        left_trigger,
        right_trigger,
        button(key(KeyCode::BTN_SELECT)),
        button(key(KeyCode::BTN_START)),
        button(key(KeyCode::BTN_THUMBL)),
        button(key(KeyCode::BTN_THUMBR)),
        button(hat_y < 0 || key(KeyCode::BTN_DPAD_UP)),
        button(hat_y > 0 || key(KeyCode::BTN_DPAD_DOWN)),
        button(hat_x < 0 || key(KeyCode::BTN_DPAD_LEFT)),
        button(hat_x > 0 || key(KeyCode::BTN_DPAD_RIGHT)),
        button(key(KeyCode::BTN_MODE)),
    ];
    let axes = [
        signed(AbsoluteAxisCode::ABS_X),
        signed(AbsoluteAxisCode::ABS_Y),
        signed(AbsoluteAxisCode::ABS_RX),
        signed(AbsoluteAxisCode::ABS_RY),
    ];
    Some(json!({
        "id": pad.id,
        "mapping": "standard",
        "axes": axes,
        "buttons": buttons,
    }))
}

pub(crate) fn call(_origin: &str, op: &str, _args: &Value) -> Option<Result<Value>> {
    match op {
        "snapshot" => {
            let mut guard = lock(&STATE);
            let state = guard.get_or_insert_with(State::default);
            rescan(state);
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64() * 1000.0)
                .unwrap_or(0.0);
            let mut pads = Vec::new();
            for (index, slot) in state.slots.iter_mut().enumerate() {
                let Some(pad) = slot else {
                    pads.push(Value::Null);
                    continue;
                };
                match read(pad) {
                    Some(mut value) => {
                        value["index"] = json!(index);
                        value["connected"] = json!(true);
                        value["timestamp"] = json!(now);
                        pads.push(value);
                    }
                    None => {
                        // The device went away. Free the slot.
                        *slot = None;
                        pads.push(Value::Null);
                    }
                }
            }
            Some(Ok(json!({ "pads": pads })))
        }
        _ => None,
    }
}
