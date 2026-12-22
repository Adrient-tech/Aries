//! AudioWorklet transport.
//!
//! The graph's real-time thread cannot run JavaScript, so a worklet node is a
//! native processor that hands each 128-frame block to a dedicated worklet
//! thread (a worker with its own V8 isolate) and plays back the blocks that
//! thread has finished. The hand-off never blocks the render thread: if the
//! worklet thread is late the node outputs silence for that block, and if it
//! stalls, old blocks are dropped. The cost is a pipeline delay of a few
//! blocks, which is what a separate real-time thread costs without shared
//! memory.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::{Condvar, Mutex};
use web_audio_api::worklet::{AudioParamValues, AudioWorkletGlobalScope, AudioWorkletProcessor};
use web_audio_api::AudioParamDescriptor;

/// Most unprocessed blocks kept for a stalled worklet thread.
const MAX_PENDING_BLOCKS: usize = 32;
/// Most finished blocks kept waiting for the render thread.
const MAX_DONE_BLOCKS: usize = 8;

/// Messages for the worklet thread.
pub(crate) enum Msg {
    Construct { node: u32, name: String, options: String },
    Port { node: u32, message: String },
    Destroy { node: u32 },
    /// A block to process: JSON header plus raw f32 data.
    Process { header: String, data: Vec<u8> },
    /// Evaluate a worklet module (`audioWorklet.addModule`).
    Module { url: String, request: u32 },
    Shutdown,
}

/// The queue between a context's nodes and its worklet thread.
#[derive(Default)]
pub(crate) struct WorkletQueue {
    queue: Mutex<VecDeque<Msg>>,
    ready: Condvar,
    /// Parameter descriptors by processor name, filled by `registerProcessor`.
    pub(crate) descriptors: Mutex<std::collections::HashMap<String, Vec<AudioParamDescriptor>>>,
}

impl WorkletQueue {
    pub(crate) fn push(&self, message: Msg) {
        let mut queue = self.queue.lock();
        if matches!(message, Msg::Process { .. }) {
            let pending = queue
                .iter()
                .filter(|queued| matches!(queued, Msg::Process { .. }))
                .count();
            if pending >= MAX_PENDING_BLOCKS {
                return;
            }
        }
        queue.push_back(message);
        drop(queue);
        self.ready.notify_one();
    }

    /// Waits up to `timeout` for the next message.
    pub(crate) fn next(&self, timeout: Duration) -> Option<Msg> {
        let mut queue = self.queue.lock();
        if let Some(message) = queue.pop_front() {
            return Some(message);
        }
        self.ready.wait_for(&mut queue, timeout);
        queue.pop_front()
    }
}

/// State shared by one worklet node and its processor on the render thread.
pub(crate) struct NodeShared {
    pub(crate) node: u32,
    pub(crate) queue: Arc<WorkletQueue>,
    /// Finished blocks: outputs -> channels -> samples.
    done: Mutex<VecDeque<Vec<Vec<Vec<f32>>>>>,
    alive: AtomicBool,
}

impl NodeShared {
    pub(crate) fn new(node: u32, queue: Arc<WorkletQueue>) -> Self {
        Self {
            node,
            queue,
            done: Mutex::new(VecDeque::new()),
            alive: AtomicBool::new(true),
        }
    }

    /// Stores one block the worklet thread has finished.
    pub(crate) fn finish(&self, outputs: Vec<Vec<Vec<f32>>>, keep_alive: bool) {
        let mut done = self.done.lock();
        if done.len() >= MAX_DONE_BLOCKS {
            done.pop_front();
        }
        done.push_back(outputs);
        drop(done);
        self.alive.store(keep_alive, Ordering::Relaxed);
    }
}

/// Constructor options handed to the render-thread processor.
#[derive(Clone)]
pub(crate) struct ProcessorOptions(pub(crate) Arc<NodeShared>);

thread_local! {
    /// Parameter descriptors for the node being created on this thread.
    /// `parameter_descriptors` is an associated function without a receiver,
    /// so the descriptors of the processor class travel through here.
    static PENDING_DESCRIPTORS: RefCell<Vec<AudioParamDescriptor>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn set_pending_descriptors(descriptors: Vec<AudioParamDescriptor>) {
    PENDING_DESCRIPTORS.with(|pending| *pending.borrow_mut() = descriptors);
}

/// Render-thread side of an AudioWorkletNode.
pub(crate) struct JsProcessor {
    shared: Arc<NodeShared>,
}

impl AudioWorkletProcessor for JsProcessor {
    type ProcessorOptions = ProcessorOptions;

    fn constructor(options: ProcessorOptions) -> Self {
        Self { shared: options.0 }
    }

    fn parameter_descriptors() -> Vec<AudioParamDescriptor> {
        PENDING_DESCRIPTORS.with(|pending| pending.borrow().clone())
    }

    fn process<'a, 'b>(
        &mut self,
        inputs: &'b [&'a [&'a [f32]]],
        outputs: &'b mut [&'a mut [&'a mut [f32]]],
        params: AudioParamValues<'b>,
        scope: &'b AudioWorkletGlobalScope,
    ) -> bool {
        // Hand this block to the worklet thread.
        let mut data: Vec<u8> = Vec::new();
        let mut input_shape = String::new();
        for input in inputs {
            if !input_shape.is_empty() {
                input_shape.push(',');
            }
            input_shape.push_str(&input.len().to_string());
            for channel in *input {
                for sample in *channel {
                    data.extend_from_slice(&sample.to_ne_bytes());
                }
            }
        }
        let names: Vec<String> = params.keys().map(str::to_owned).collect();
        let mut param_json = String::new();
        for name in &names {
            let values = params.get(name);
            if !param_json.is_empty() {
                param_json.push(',');
            }
            param_json.push_str(&format!(
                "{{\"name\":{},\"length\":{}}}",
                serde_json::Value::String(name.clone()),
                values.len()
            ));
            for sample in values.iter() {
                data.extend_from_slice(&sample.to_ne_bytes());
            }
        }
        let frames = outputs
            .first()
            .and_then(|output| output.first())
            .map_or(128, |channel| channel.len());
        let header = format!(
            "{{\"node\":{},\"frame\":{},\"time\":{},\"rate\":{},\"frames\":{},\"inputs\":[{}],\"params\":[{}]}}",
            self.shared.node,
            scope.current_frame,
            scope.current_time,
            scope.sample_rate,
            frames,
            input_shape,
            param_json
        );
        self.shared.queue.push(Msg::Process { header, data });

        // Play the oldest finished block, or silence when none is ready.
        for output in outputs.iter_mut() {
            for channel in output.iter_mut() {
                channel.fill(0.0);
            }
        }
        if let Some(mut done) = self.shared.done.try_lock()
            && let Some(block) = done.pop_front()
        {
            for (index, output) in outputs.iter_mut().enumerate() {
                let Some(source) = block.get(index) else {
                    continue;
                };
                for (channel_index, channel) in output.iter_mut().enumerate() {
                    if let Some(samples) = source.get(channel_index) {
                        let count = channel.len().min(samples.len());
                        channel[..count].copy_from_slice(&samples[..count]);
                    }
                }
            }
        }
        self.shared.alive.load(Ordering::Relaxed)
    }
}
