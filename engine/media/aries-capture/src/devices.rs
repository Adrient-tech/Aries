//! `navigator.mediaDevices.enumerateDevices()` backend.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    VideoInput,
    AudioInput,
    AudioOutput,
}

impl DeviceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VideoInput => "videoinput",
            Self::AudioInput => "audioinput",
            Self::AudioOutput => "audiooutput",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub kind: DeviceKind,
    /// Stable per machine, derived from the device name.
    pub device_id: String,
    pub group_id: String,
    /// Empty unless the caller says the origin has capture permission.
    pub label: String,
    /// Native handle: V4L2 index for cameras, the cpal device name for audio.
    pub(crate) native: String,
}

fn fnv_hex(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Lists cameras, microphones and speakers. `with_labels` should be true only
/// when the origin already holds a capture permission (the web platform hides
/// labels otherwise, to limit fingerprinting).
pub fn enumerate_devices(with_labels: bool) -> Vec<DeviceInfo> {
    let mut devices = Vec::new();
    devices.extend(video_inputs(with_labels));
    #[cfg(all(feature = "microphone", target_os = "linux"))]
    devices.extend(audio_devices(with_labels));
    devices
}

pub(crate) fn find_device(kind: DeviceKind, device_id: Option<&str>) -> Option<DeviceInfo> {
    let all = enumerate_devices(true);
    let mut candidates = all.into_iter().filter(|device| device.kind == kind);
    match device_id {
        Some(id) if !id.is_empty() => candidates.find(|device| device.device_id == id),
        _ => candidates.next(),
    }
}

/// V4L2 capture nodes: /sys/class/video4linux/videoN with `index` 0 (the other
/// nodes of one camera are metadata streams).
fn video_inputs(with_labels: bool) -> Vec<DeviceInfo> {
    let Ok(entries) = std::fs::read_dir("/sys/class/video4linux") else {
        return Vec::new();
    };
    let mut found: Vec<(u32, String)> = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let Some(number) = file_name
            .strip_prefix("video")
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let path = entry.path();
        let index = std::fs::read_to_string(path.join("index")).unwrap_or_default();
        if index.trim() != "0" {
            continue;
        }
        let name = std::fs::read_to_string(path.join("name"))
            .map(|name| name.trim().to_owned())
            .unwrap_or_else(|_| format!("Camera {number}"));
        found.push((number, name));
    }
    found.sort();
    found
        .into_iter()
        .map(|(number, name)| DeviceInfo {
            kind: DeviceKind::VideoInput,
            device_id: fnv_hex(&format!("videoinput:{name}:{number}")),
            group_id: fnv_hex(&format!("group:{name}")),
            label: if with_labels { name } else { String::new() },
            native: number.to_string(),
        })
        .collect()
}

#[cfg(all(feature = "microphone", target_os = "linux"))]
fn audio_devices(with_labels: bool) -> Vec<DeviceInfo> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    let mut out = Vec::new();
    let mut push = |kind: DeviceKind, name: String| {
        out.push(DeviceInfo {
            kind,
            device_id: fnv_hex(&format!("{}:{name}", kind.as_str())),
            group_id: fnv_hex(&format!("group:{name}")),
            label: if with_labels { name.clone() } else { String::new() },
            native: name,
        });
    };
    if let Ok(inputs) = host.input_devices() {
        for device in inputs {
            if let Ok(name) = device.name() {
                push(DeviceKind::AudioInput, name);
            }
        }
    }
    if let Ok(outputs) = host.output_devices() {
        for device in outputs {
            if let Ok(name) = device.name() {
                push(DeviceKind::AudioOutput, name);
            }
        }
    }
    out
}

/// A "monitor" input (what the speakers play), for screen-share audio.
#[cfg(all(feature = "microphone", target_os = "linux"))]
pub(crate) fn find_monitor_input() -> Option<DeviceInfo> {
    audio_devices(true).into_iter().find(|device| {
        device.kind == DeviceKind::AudioInput && device.native.to_ascii_lowercase().contains("monitor")
    })
}
