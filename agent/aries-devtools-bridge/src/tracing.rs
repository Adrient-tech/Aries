//! Builds the trace of one `Tracing` recording (the Performance panel).
//!
//! A recording has four sources, all collected by the session:
//!
//! - the engine's own timeline (`aries_trace::timeline`): script, style,
//!   layout, paint and frame events with the monotonic clock of the page's
//!   process, delivered by `Aries.traceStop`;
//! - V8's CPU profile (`Profiler.stop`), which becomes `Profile` and
//!   `ProfileChunk` events on the main thread;
//! - the page agent's observers (paint timing, layout shifts, long tasks,
//!   event timing, user timing), stamped with `performance.now()`;
//! - the network events the session saw (`Network.*`).
//!
//! The output is the list of events of a trace-event JSON file (`{"traceEvents": [...]}`), the format the Performance panel saves and loads.

use std::collections::HashMap;

use serde_json::{Value, json};

/// One request seen by the session during the recording.
#[derive(Clone, Debug, Default)]
pub(crate) struct NetworkRecord {
    pub request_id: String,
    pub url: String,
    pub method: String,
    pub start_us: f64,
    pub response_us: Option<f64>,
    pub end_us: Option<f64>,
    pub status: Option<i64>,
    pub mime_type: String,
    pub encoded_length: f64,
    pub failed: bool,
}

pub(crate) struct TraceInputs {
    pub pid: u32,
    pub url: String,
    /// Events of the engine timeline, already in trace event form.
    pub engine_events: Vec<Value>,
    /// The CDP `Profile` (`nodes`, `startTime`, `endTime`, `samples`, `timeDeltas`), if profiling ran.
    pub profile: Option<Value>,
    /// Events from the page agent. `ts` is `performance.now()` in milliseconds.
    pub agent_events: Vec<Value>,
    /// `performance.now()` (ms) and the monotonic clock (µs) read at the same moment.
    pub agent_anchor: Option<(f64, f64)>,
    pub network: Vec<NetworkRecord>,
    pub start_us: f64,
    pub end_us: f64,
}

/// The thread that ran the most script is the page's main thread.
fn main_thread(events: &[Value]) -> Option<u64> {
    let mut counts: HashMap<u64, usize> = HashMap::new();
    for event in events {
        if matches!(event["name"].as_str(), Some("EvaluateScript" | "FunctionCall" | "v8.evaluateModule")) {
            if let Some(tid) = event["tid"].as_u64() {
                *counts.entry(tid).or_default() += 1;
            }
        }
    }
    counts.into_iter().max_by_key(|(_, count)| *count).map(|(tid, _)| tid)
}

/// CDP profile nodes list their children; trace `ProfileChunk` nodes name their parent.
fn trace_nodes(nodes: &[Value]) -> Vec<Value> {
    let mut parent_of: HashMap<i64, i64> = HashMap::new();
    for node in nodes {
        if let (Some(id), Some(children)) = (node["id"].as_i64(), node["children"].as_array()) {
            for child in children.iter().filter_map(Value::as_i64) {
                parent_of.insert(child, id);
            }
        }
    }
    nodes
        .iter()
        .map(|node| {
            let id = node["id"].as_i64().unwrap_or(0);
            let mut out = json!({"callFrame": node["callFrame"], "id": id});
            if let Some(parent) = parent_of.get(&id) {
                out["parent"] = json!(parent);
            }
            out
        })
        .collect()
}

fn profile_events(profile: &Value, pid: u32, tid: u64) -> Vec<Value> {
    const NODES_PER_CHUNK: usize = 500;
    const SAMPLES_PER_CHUNK: usize = 5000;
    let start = profile["startTime"].as_f64().unwrap_or(0.0);
    let end = profile["endTime"].as_f64().unwrap_or(start);
    let nodes = profile["nodes"].as_array().map(|nodes| trace_nodes(nodes)).unwrap_or_default();
    let samples: Vec<Value> = profile["samples"].as_array().cloned().unwrap_or_default();
    let deltas: Vec<Value> = profile["timeDeltas"].as_array().cloned().unwrap_or_default();
    let category = "disabled-by-default-v8.cpu_profiler";
    let mut out = vec![json!({
        "name": "Profile", "cat": category, "ph": "P", "id": "0x1", "pid": pid, "tid": tid, "ts": start,
        "args": {"data": {"startTime": start}},
    })];
    let chunks = nodes.len().div_ceil(NODES_PER_CHUNK).max(samples.len().div_ceil(SAMPLES_PER_CHUNK)).max(1);
    for index in 0..chunks {
        let slice = |all: &[Value], size: usize| -> Vec<Value> {
            all.iter().skip(index * size).take(size).cloned().collect()
        };
        out.push(json!({
            "name": "ProfileChunk", "cat": category, "ph": "P", "id": "0x1", "pid": pid, "tid": tid, "ts": end,
            "args": {"data": {"cpuProfile": {
                "nodes": slice(&nodes, NODES_PER_CHUNK),
                "samples": slice(&samples, SAMPLES_PER_CHUNK),
            }, "timeDeltas": slice(&deltas, SAMPLES_PER_CHUNK)}},
        }));
    }
    out
}

fn network_events(records: &[NetworkRecord], pid: u32, tid: u64) -> Vec<Value> {
    let mut out = Vec::new();
    for record in records {
        let data = |extra: Value| {
            let mut data = json!({"requestId": record.request_id, "frame": "main"});
            if let (Some(base), Some(more)) = (data.as_object_mut(), extra.as_object()) {
                base.extend(more.clone());
            }
            data
        };
        out.push(json!({
            "name": "ResourceSendRequest", "cat": "devtools.timeline", "ph": "I", "s": "t",
            "pid": pid, "tid": tid, "ts": record.start_us,
            "args": {"data": data(json!({"url": record.url, "requestMethod": record.method, "priority": "Medium"}))},
        }));
        if let Some(at) = record.response_us {
            out.push(json!({
                "name": "ResourceReceiveResponse", "cat": "devtools.timeline", "ph": "I", "s": "t",
                "pid": pid, "tid": tid, "ts": at,
                "args": {"data": data(json!({
                    "statusCode": record.status.unwrap_or(0), "mimeType": record.mime_type,
                    "encodedDataLength": record.encoded_length, "fromCache": false,
                }))},
            }));
        }
        if let Some(at) = record.end_us {
            out.push(json!({
                "name": "ResourceFinish", "cat": "devtools.timeline", "ph": "I", "s": "t",
                "pid": pid, "tid": tid, "ts": at,
                "args": {"data": data(json!({
                    "didFail": record.failed, "encodedDataLength": record.encoded_length,
                    "decodedBodyLength": record.encoded_length, "finishTime": at / 1_000_000.0,
                }))},
            }));
        }
    }
    out
}

/// Puts the agent's events on the monotonic clock of the engine's.
fn agent_events(events: &[Value], anchor: Option<(f64, f64)>, pid: u32, tid: u64) -> Vec<Value> {
    let Some((performance_ms, monotonic_us)) = anchor else { return Vec::new() };
    events
        .iter()
        .filter_map(|event| {
            let mut event = event.clone();
            let ts_ms = event["ts"].as_f64()?;
            let object = event.as_object_mut()?;
            object.insert("ts".to_owned(), json!(monotonic_us + (ts_ms - performance_ms) * 1000.0));
            if let Some(duration_ms) = object.get("dur").and_then(Value::as_f64) {
                object.insert("dur".to_owned(), json!(duration_ms * 1000.0));
            }
            object.insert("pid".to_owned(), json!(pid));
            object.insert("tid".to_owned(), json!(tid));
            Some(event)
        })
        .collect()
}

/// All events of the trace, in time order after the metadata.
pub(crate) fn build(inputs: TraceInputs) -> Vec<Value> {
    let pid = inputs.pid;
    let main = main_thread(&inputs.engine_events).unwrap_or(1);
    let mut threads: Vec<u64> = inputs.engine_events.iter().filter_map(|event| event["tid"].as_u64()).collect();
    threads.push(main);
    threads.sort_unstable();
    threads.dedup();

    let mut events: Vec<Value> = Vec::new();
    events.push(json!({
        "name": "process_name", "ph": "M", "cat": "__metadata", "pid": pid, "tid": 0, "ts": 0,
        "args": {"name": "Renderer"},
    }));
    for tid in &threads {
        let name = if *tid == main { "CrRendererMain".to_owned() } else { format!("Aries worker {tid}") };
        events.push(json!({
            "name": "thread_name", "ph": "M", "cat": "__metadata", "pid": pid, "tid": tid, "ts": 0,
            "args": {"name": name},
        }));
    }
    events.push(json!({
        "name": "TracingStartedInBrowser", "cat": "disabled-by-default-devtools.timeline", "ph": "I", "s": "t",
        "pid": pid, "tid": main, "ts": inputs.start_us,
        "args": {"data": {
            "frameTreeNodeId": 1,
            "persistentIds": true,
            "frames": [{"frame": "main", "url": inputs.url, "name": "", "processId": pid}],
        }},
    }));

    let mut timed: Vec<Value> = Vec::new();
    timed.extend(inputs.engine_events);
    timed.extend(network_events(&inputs.network, pid, main));
    timed.extend(agent_events(&inputs.agent_events, inputs.agent_anchor, pid, main));
    timed.retain(|event| event["ts"].as_f64().is_some_and(|ts| ts >= inputs.start_us - 1.0 && ts <= inputs.end_us + 1.0));
    timed.sort_by(|a, b| {
        let key = |event: &Value| (event["ts"].as_f64().unwrap_or(0.0), -event["dur"].as_f64().unwrap_or(0.0));
        let (a, b) = (key(a), key(b));
        a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal)
    });
    events.extend(timed);
    if let Some(profile) = &inputs.profile {
        events.extend(profile_events(profile, pid, main));
    }
    events
}

/// The whole trace file text.
pub(crate) fn file_text(events: &[Value]) -> String {
    json!({"traceEvents": events, "metadata": {"source": "Aries DevTools"}}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(name: &str, tid: u64, ts: f64, dur: f64) -> Value {
        json!({"name": name, "cat": "devtools.timeline", "ph": "X", "ts": ts, "dur": dur, "tid": tid, "pid": 5, "args": {}})
    }

    #[test]
    fn builds_a_trace_with_main_thread_profile_and_network() {
        let profile = json!({
            "startTime": 100.0, "endTime": 400.0,
            "nodes": [
                {"id": 1, "callFrame": {"functionName": "(root)", "scriptId": "0", "url": "", "lineNumber": -1, "columnNumber": -1}, "children": [2]},
                {"id": 2, "callFrame": {"functionName": "work", "scriptId": "3", "url": "a.js", "lineNumber": 0, "columnNumber": 0}},
            ],
            "samples": [2, 2], "timeDeltas": [100, 200],
        });
        let events = build(TraceInputs {
            pid: 5,
            url: "https://a.test/".into(),
            engine_events: vec![event("FunctionCall", 7, 120.0, 50.0), event("Paint", 9, 130.0, 10.0), event("Layout", 7, 10_000.0, 5.0)],
            profile: Some(profile),
            agent_events: vec![json!({"name": "firstPaint", "cat": "loading", "ph": "R", "ts": 10.25, "args": {}})],
            agent_anchor: Some((10.0, 150.0)),
            network: vec![NetworkRecord {
                request_id: "n1".into(),
                url: "https://a.test/x".into(),
                method: "GET".into(),
                start_us: 110.0,
                response_us: Some(200.0),
                end_us: Some(250.0),
                status: Some(200),
                ..Default::default()
            }],
            start_us: 100.0,
            end_us: 400.0,
        });
        let names: Vec<&str> = events.iter().filter_map(|event| event["name"].as_str()).collect();
        assert!(names.contains(&"TracingStartedInBrowser") && names.contains(&"ProfileChunk"));
        assert!(names.contains(&"ResourceSendRequest") && names.contains(&"ResourceFinish"));
        // Outside the recording window: dropped.
        assert!(!names.contains(&"Layout"));
        // The thread that ran script is the main thread.
        let thread_names: Vec<&str> = events
            .iter()
            .filter(|event| event["name"] == "thread_name")
            .filter_map(|event| event["args"]["name"].as_str())
            .collect();
        assert!(thread_names.contains(&"CrRendererMain") && thread_names.iter().any(|name| name.starts_with("Aries worker")));
        // The agent's `performance.now()` 10.25 ms is 0.25 ms after its anchor (10 ms at 150 µs).
        let paint = events.iter().find(|event| event["name"] == "firstPaint").unwrap();
        assert_eq!(paint["ts"].as_f64().unwrap(), 400.0);
        // Chunk nodes know their parent.
        let chunk = events.iter().find(|event| event["name"] == "ProfileChunk").unwrap();
        assert_eq!(chunk["args"]["data"]["cpuProfile"]["nodes"][1]["parent"], 1);
        let text = file_text(&events);
        assert!(text.starts_with("{\"traceEvents\":["));
    }
}
