//! Audio codecs for WebRTC (Opus, G.711), PCM helpers and the video sender settings.


/// Sender settings from `RTCRtpSender.setParameters()`.
#[derive(Clone, Copy, Debug)]
pub struct VideoSendParameters {
    pub max_bitrate_bps: Option<u32>,
    pub max_framerate: Option<f32>,
    /// `scaleResolutionDownBy`, at least 1.0.
    pub scale_down_by: f32,
}

impl Default for VideoSendParameters {
    fn default() -> Self {
        Self { max_bitrate_bps: None, max_framerate: None, scale_down_by: 1.0 }
    }
}

// ------------------------------------------------------------------- audio

/// Audio codecs Aries can send and receive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioCodec {
    Opus,
    Pcmu,
    Pcma,
}

impl AudioCodec {
    /// Static RTP payload type the media engine registers for the codec.
    pub fn payload_type(self) -> u8 {
        match self {
            Self::Opus => 111,
            Self::Pcmu => 0,
            Self::Pcma => 8,
        }
    }
    pub fn from_payload_type(payload_type: u8) -> Option<Self> {
        match payload_type {
            111 => Some(Self::Opus),
            0 => Some(Self::Pcmu),
            8 => Some(Self::Pcma),
            _ => None,
        }
    }
}

pub const OPUS_FRAME: usize = 960; // 20 ms at 48 kHz
pub const G711_FRAME: usize = 160; // 20 ms at 8 kHz

/// Encodes captured PCM for whichever audio codec the peer negotiated.
pub struct AudioEncoder {
    opus: opus::Encoder,
    resampler_48k: Resampler,
    resampler_8k: Resampler,
    pending_48k: Vec<f32>,
    pending_8k: Vec<f32>,
}

impl AudioEncoder {
    pub fn new() -> Result<Self, String> {
        let opus = opus::Encoder::new(48_000, opus::Channels::Mono, opus::Application::Voip)
            .map_err(|e| e.to_string())?;
        Ok(Self {
            opus,
            resampler_48k: Resampler::default(),
            resampler_8k: Resampler::default(),
            pending_48k: Vec::new(),
            pending_8k: Vec::new(),
        })
    }

    /// Feeds interleaved PCM and returns every complete 20 ms packet for `codec`.
    /// Only the buffer of the active codec fills, so switching codecs is cheap.
    pub fn push(&mut self, codec: AudioCodec, sample_rate: u32, channels: u16, interleaved: &[f32]) -> Vec<Vec<u8>> {
        let mono: Vec<f32> = interleaved
            .chunks(channels.max(1) as usize)
            .map(|frame| frame.iter().sum::<f32>() / frame.len() as f32)
            .collect();
        let mut packets = Vec::new();
        match codec {
            AudioCodec::Opus => {
                self.resampler_48k.process(sample_rate, 48_000, &mono, &mut self.pending_48k);
                while self.pending_48k.len() >= OPUS_FRAME {
                    let frame: Vec<f32> = self.pending_48k.drain(..OPUS_FRAME).collect();
                    let mut out = vec![0u8; 1275];
                    if let Ok(len) = self.opus.encode_float(&frame, &mut out) {
                        out.truncate(len);
                        packets.push(out);
                    }
                }
            }
            AudioCodec::Pcmu | AudioCodec::Pcma => {
                self.resampler_8k.process(sample_rate, 8_000, &mono, &mut self.pending_8k);
                while self.pending_8k.len() >= G711_FRAME {
                    let frame: Vec<f32> = self.pending_8k.drain(..G711_FRAME).collect();
                    packets.push(match codec {
                        AudioCodec::Pcmu => frame.iter().map(|s| linear_to_ulaw(to_i16(*s))).collect(),
                        _ => frame.iter().map(|s| linear_to_alaw(to_i16(*s))).collect(),
                    });
                }
            }
        }
        packets
    }
}

fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0) as i16
}

/// Decodes received audio to mono f32 at the codec's own rate.
pub struct AudioDecoder {
    opus: opus::Decoder,
}

impl AudioDecoder {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            opus: opus::Decoder::new(48_000, opus::Channels::Mono).map_err(|e| e.to_string())?,
        })
    }

    /// Returns (sample rate, mono samples).
    pub fn decode(&mut self, codec: AudioCodec, packet: &[u8]) -> Option<(u32, Vec<f32>)> {
        match codec {
            AudioCodec::Opus => {
                let mut pcm = vec![0f32; 5760]; // 120 ms, the largest Opus frame
                let len = self.opus.decode_float(packet, &mut pcm, false).ok()?;
                pcm.truncate(len);
                Some((48_000, pcm))
            }
            AudioCodec::Pcmu => Some((8_000, packet.iter().map(|b| f32::from(ulaw_to_linear(*b)) / 32768.0).collect())),
            AudioCodec::Pcma => Some((8_000, packet.iter().map(|b| f32::from(alaw_to_linear(*b)) / 32768.0).collect())),
        }
    }
}

// ITU-T G.711, as in the reference tables.

const ULAW_BIAS: i32 = 0x84;
const ULAW_CLIP: i32 = 32635;

pub fn linear_to_ulaw(sample: i16) -> u8 {
    let mut value = i32::from(sample);
    let sign = if value < 0 {
        value = -value;
        0x80
    } else {
        0
    };
    value = value.min(ULAW_CLIP) + ULAW_BIAS;
    let mut exponent = 7;
    let mut mask = 0x4000;
    while exponent > 0 && value & mask == 0 {
        exponent -= 1;
        mask >>= 1;
    }
    let mantissa = (value >> (exponent + 3)) & 0x0f;
    let byte = sign | (exponent << 4) | mantissa;
    !(byte as u8)
}

pub fn ulaw_to_linear(byte: u8) -> i16 {
    let byte = !byte;
    let sign = byte & 0x80;
    let exponent = i32::from((byte >> 4) & 0x07);
    let mantissa = i32::from(byte & 0x0f);
    let value = (((mantissa << 3) + ULAW_BIAS) << exponent) - ULAW_BIAS;
    (if sign != 0 { -value } else { value }) as i16
}

pub fn linear_to_alaw(sample: i16) -> u8 {
    let mut value = i32::from(sample);
    let sign = if value >= 0 {
        0x80
    } else {
        value = -value - 1;
        0
    };
    value = value.min(32767);
    let (exponent, mantissa) = if value >= 256 {
        let mut exponent = 7;
        let mut mask = 0x4000;
        while exponent > 1 && value & mask == 0 {
            exponent -= 1;
            mask >>= 1;
        }
        (exponent, (value >> (exponent + 3)) & 0x0f)
    } else {
        (0, value >> 4)
    };
    ((sign | (exponent << 4) | mantissa) as u8) ^ 0x55
}

pub fn alaw_to_linear(byte: u8) -> i16 {
    let byte = byte ^ 0x55;
    let sign = byte & 0x80;
    let exponent = i32::from((byte >> 4) & 0x07);
    let mantissa = i32::from(byte & 0x0f);
    let value = if exponent == 0 {
        (mantissa << 4) + 8
    } else {
        ((mantissa << 4) + 0x108) << (exponent - 1)
    };
    (if sign != 0 { value } else { -value }) as i16
}

/// Linear-interpolation resampler that keeps its phase between calls.
#[derive(Default)]
pub struct Resampler {
    position: f64,
    last: f32,
}

impl Resampler {
    pub fn process(&mut self, from: u32, to: u32, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() || from == 0 {
            return;
        }
        if from == to {
            out.extend_from_slice(input);
            return;
        }
        let step = f64::from(from) / f64::from(to);
        // `position` is relative to the start of `input`; negative means before it.
        while self.position < input.len() as f64 {
            let index = self.position.floor();
            let frac = (self.position - index) as f32;
            let a = if index < 0.0 { self.last } else { input[index as usize] };
            let b = input[((index + 1.0).max(0.0) as usize).min(input.len() - 1)];
            out.push(a + (b - a) * frac);
            self.position += step;
        }
        self.position -= input.len() as f64;
        self.last = input[input.len() - 1];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulaw_round_trip_is_close() {
        for sample in [-30000i16, -1000, -50, 0, 50, 1000, 30000] {
            let back = ulaw_to_linear(linear_to_ulaw(sample));
            assert!((i32::from(back) - i32::from(sample)).abs() <= (i32::from(sample).abs() / 16).max(16), "{sample} -> {back}");
        }
    }

    #[test]
    fn alaw_round_trip_is_close() {
        for sample in [-30000i16, -1000, -50, 0, 50, 1000, 30000] {
            let back = alaw_to_linear(linear_to_alaw(sample));
            assert!((i32::from(back) - i32::from(sample)).abs() <= (i32::from(sample).abs() / 16).max(16), "{sample} -> {back}");
        }
    }

    #[test]
    fn resampler_keeps_length_ratio() {
        let mut resampler = Resampler::default();
        let mut out = Vec::new();
        for _ in 0..10 {
            resampler.process(16_000, 48_000, &vec![0.5; 160], &mut out);
        }
        assert!((out.len() as i32 - 4800).abs() <= 3, "{}", out.len());
    }

    #[test]
    fn g711_payload_types_round_trip() {
        for codec in [AudioCodec::Opus, AudioCodec::Pcmu, AudioCodec::Pcma] {
            assert_eq!(AudioCodec::from_payload_type(codec.payload_type()), Some(codec));
        }
    }
}
