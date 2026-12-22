//! Web MIDI over `midir` (ALSA sequencer on Linux).
//!
//! The ALSA client is created on the first call. Input messages go into a
//! per-origin queue that the page drains with `midi.drain`. System exclusive
//! messages are dropped in both directions unless the user granted `sysex`.

use crate::error::{DeviceError, Result};
use crate::permission::{self, DeviceKind};
use crate::util::{arg_bytes, arg_str, b64, lock};
use midir::{Ignore, MidiInput, MidiInputConnection, MidiOutput, MidiOutputConnection};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

const QUEUE_LIMIT: usize = 4096;
const CLIENT: &str = "Aries";

type Events = Arc<Mutex<HashMap<String, VecDeque<(String, Vec<u8>, u64)>>>>;

#[derive(Default)]
struct State {
    inputs: HashMap<String, MidiInputConnection<()>>,
    outputs: HashMap<String, MidiOutputConnection>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static EVENTS: Mutex<Option<Events>> = Mutex::new(None);

fn events() -> Events {
    lock(&EVENTS).get_or_insert_with(|| Arc::new(Mutex::new(HashMap::new()))).clone()
}

fn midi_error(message: impl ToString) -> DeviceError {
    DeviceError::network(message.to_string())
}

fn ports() -> Result<(Vec<(String, String)>, Vec<(String, String)>)> {
    let input = MidiInput::new(CLIENT).map_err(midi_error)?;
    let output = MidiOutput::new(CLIENT).map_err(midi_error)?;
    let inputs = input
        .ports()
        .iter()
        .map(|p| (p.id(), input.port_name(p).unwrap_or_else(|_| "MIDI input".into())))
        .collect();
    let outputs = output
        .ports()
        .iter()
        .map(|p| (p.id(), output.port_name(p).unwrap_or_else(|_| "MIDI output".into())))
        .collect();
    Ok((inputs, outputs))
}

fn port_list(origin: &str) -> Result<Value> {
    require(origin)?;
    let (inputs, outputs) = ports()?;
    let describe = |list: Vec<(String, String)>| -> Vec<Value> {
        list.into_iter()
            .map(|(id, name)| json!({ "id": id, "name": name, "manufacturer": "", "version": "" }))
            .collect()
    };
    Ok(json!({ "inputs": describe(inputs), "outputs": describe(outputs) }))
}

fn require(origin: &str) -> Result<()> {
    if permission::is_granted(origin, DeviceKind::Midi, "*") {
        Ok(())
    } else {
        Err(DeviceError::not_allowed("this site has no MIDI access"))
    }
}

fn sysex_allowed(origin: &str) -> bool {
    permission::is_granted(origin, DeviceKind::Midi, "sysex")
}

pub(crate) fn call(origin: &str, op: &str, args: &Value) -> Option<Result<Value>> {
    Some(match op {
        "request" => request(origin, args),
        "ports" => port_list(origin),
        "open" => open(origin, args),
        "close" => (|| -> Result<Value> {
            require(origin)?;
            let id = connection_id(origin, args)?;
            let mut state = lock(&STATE);
            if let Some(state) = state.as_mut() {
                if let Some(conn) = state.inputs.remove(&id) {
                    conn.close();
                }
                if let Some(conn) = state.outputs.remove(&id) {
                    conn.close();
                }
            }
            Ok(json!({}))
        })(),
        "send" => (|| -> Result<Value> {
            require(origin)?;
            let id = connection_id(origin, args)?;
            let data = arg_bytes(args, "data")?;
            if data.first() == Some(&0xF0) && !sysex_allowed(origin) {
                return Err(DeviceError::invalid_access("system exclusive messages need the sysex permission"));
            }
            let mut state = lock(&STATE);
            let output = state
                .as_mut()
                .and_then(|s| s.outputs.get_mut(&id))
                .ok_or_else(|| DeviceError::invalid_state("the MIDI output is not open"))?;
            output.send(&data).map_err(midi_error)?;
            Ok(json!({}))
        })(),
        // Non-blocking: messages received since the last drain.
        "drain" => (|| -> Result<Value> {
            require(origin)?;
            let all = events();
            let mut all = lock(&all);
            let messages: Vec<(String, Vec<u8>, u64)> =
                all.get_mut(origin).map(|q| q.drain(..).collect()).unwrap_or_default();
            Ok(json!({ "messages": messages
                .iter()
                .map(|(port, data, ts)| json!({ "port": port, "data": b64(data), "timestamp": ts }))
                .collect::<Vec<_>>() }))
        })(),
        _ => return None,
    })
}

fn connection_id(origin: &str, args: &Value) -> Result<String> {
    Ok(format!("{origin}|{}", arg_str(args, "id")?))
}

fn request(origin: &str, args: &Value) -> Result<Value> {
    let sysex = args.get("sysex").and_then(Value::as_bool).unwrap_or(false);
    let have = permission::is_granted(origin, DeviceKind::Midi, "*")
        && (!sysex || sysex_allowed(origin));
    if !have {
        permission::request(origin, DeviceKind::Midi, args.clone(), Vec::new())?;
        permission::grant(origin, DeviceKind::Midi, "*");
        if sysex {
            permission::grant(origin, DeviceKind::Midi, "sysex");
        }
    }
    port_list(origin)
}

fn open(origin: &str, args: &Value) -> Result<Value> {
    require(origin)?;
    let id = arg_str(args, "id")?.to_owned();
    let kind = arg_str(args, "type")?;
    let key = connection_id(origin, args)?;
    let mut guard = lock(&STATE);
    let state = guard.get_or_insert_with(State::default);
    match kind {
        "input" => {
            if state.inputs.contains_key(&key) {
                return Ok(json!({}));
            }
            let mut input = MidiInput::new(CLIENT).map_err(midi_error)?;
            input.ignore(if sysex_allowed(origin) { Ignore::ActiveSense } else { Ignore::SysexAndActiveSense });
            let port = input
                .ports()
                .into_iter()
                .find(|p| p.id() == id)
                .ok_or_else(|| DeviceError::not_found("the MIDI input is gone"))?;
            let (queue, owner, port_id) = (events(), origin.to_owned(), id);
            let connection = input
                .connect(
                    &port,
                    "aries-input",
                    move |timestamp, message, _| {
                        let mut all = lock(&queue);
                        let q = all.entry(owner.clone()).or_default();
                        if q.len() >= QUEUE_LIMIT {
                            q.pop_front();
                        }
                        q.push_back((port_id.clone(), message.to_vec(), timestamp));
                    },
                    (),
                )
                .map_err(|e| midi_error(e))?;
            state.inputs.insert(key, connection);
        }
        "output" => {
            if state.outputs.contains_key(&key) {
                return Ok(json!({}));
            }
            let output = MidiOutput::new(CLIENT).map_err(midi_error)?;
            let port = output
                .ports()
                .into_iter()
                .find(|p| p.id() == id)
                .ok_or_else(|| DeviceError::not_found("the MIDI output is gone"))?;
            let connection = output.connect(&port, "aries-output").map_err(|e| midi_error(e))?;
            state.outputs.insert(key, connection);
        }
        _ => return Err(DeviceError::type_error("MIDI port type must be input or output")),
    }
    Ok(json!({}))
}
