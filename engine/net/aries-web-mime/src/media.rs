use crate::parse::{mime_essence, mime_parameter};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaMimeSupport {
    Unsupported,
    Maybe,
    Probably,
}

impl MediaMimeSupport {
    pub fn as_can_play_type(self) -> &'static str {
        match self {
            Self::Unsupported => "",
            Self::Maybe => "maybe",
            Self::Probably => "probably",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Track {
    Video,
    Audio,
}

/// Containers Aries can play, and whether they may hold video.
fn container(essence: &str) -> Option<(&'static str, bool)> {
    Some(match essence {
        "video/mp4" => ("mp4", true),
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => ("mp4", false),
        "video/webm" => ("webm", true),
        "audio/webm" => ("webm", false),
        "video/ogg" => ("ogg", true),
        "audio/ogg" | "application/ogg" => ("ogg", false),
        "audio/mpeg" | "audio/mp3" => ("mp3", false),
        "audio/flac" | "audio/x-flac" => ("flac", false),
        "audio/wav" | "audio/wave" | "audio/x-wav" => ("wav", false),
        "audio/aac" => ("aac", false),
        _ => return None,
    })
}

/// The track a codec string decodes to inside `container`, if supported.
/// Matches the decoders built into Aries: H.264, H.265, VP8, VP9, AV1,
/// Theora, AAC, MP3, Opus, Vorbis, FLAC and PCM.
fn codec_track(container: &str, codec: &str) -> Option<Track> {
    let codec = codec.trim().to_ascii_lowercase();
    let has = |prefix: &str| codec == prefix.trim_end_matches('.') || codec.starts_with(prefix);
    let video = match container {
        "mp4" => has("avc1.") || has("avc3.") || has("hev1.") || has("hvc1.") || has("vp09.")
            || has("av01."),
        "webm" => codec == "vp8" || codec == "vp9" || has("vp8.") || has("vp09.") || has("av01."),
        "ogg" => codec == "theora",
        _ => false,
    };
    if video {
        return Some(Track::Video);
    }
    let audio = match container {
        "mp4" => has("mp4a.40.") || codec == "mp4a.69" || codec == "mp4a.6b" || codec == "opus"
            || codec == "flac" || codec == "mp3" || codec == "ac-3" || codec == "ec-3"
            || codec == "mp4a.a5" || codec == "mp4a.a6",
        "webm" => codec == "opus" || codec == "vorbis",
        "ogg" => codec == "opus" || codec == "vorbis" || codec == "flac",
        "mp3" => codec == "mp3" || codec == "mp4a.69" || codec == "mp4a.6b",
        "flac" => codec == "flac",
        "wav" => codec == "1",
        "aac" => has("mp4a.40."),
        _ => false,
    };
    audio.then_some(Track::Audio)
}

/// Splits a `codecs` parameter and checks every entry. Returns whether the
/// list has video and audio, or `None` if any codec is unsupported.
fn checked_codecs(container: &str, allows_video: bool, codecs: &str) -> Option<(bool, bool)> {
    let mut video = false;
    let mut audio = false;
    for codec in codecs.split(',').filter(|codec| !codec.trim().is_empty()) {
        match codec_track(container, codec)? {
            Track::Video if allows_video && !video => video = true,
            Track::Audio if !audio => audio = true,
            _ => return None,
        }
    }
    Some((video, audio))
}

/// Answers `HTMLMediaElement.canPlayType()`.
pub fn media_mime_support(input: &str) -> MediaMimeSupport {
    let Some(mime) = mime_essence(input) else {
        return MediaMimeSupport::Unsupported;
    };
    let Some((name, allows_video)) = container(mime.as_str()) else {
        return MediaMimeSupport::Unsupported;
    };
    match mime_parameter(input, "codecs") {
        Some(codecs) => match checked_codecs(name, allows_video, &codecs) {
            Some((false, false)) | None => MediaMimeSupport::Unsupported,
            Some(_) => MediaMimeSupport::Probably,
        },
        // Single-codec formats are certain; others depend on the codecs.
        None if matches!(name, "mp3" | "flac" | "wav" | "aac") => MediaMimeSupport::Probably,
        None => MediaMimeSupport::Maybe,
    }
}

pub fn is_media_source_type_supported(input: &str) -> bool {
    media_source_tracks(input, true).is_some()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaSourceTracks {
    Video,
    Audio,
    VideoAndAudio,
}

impl MediaSourceTracks {
    pub fn has_video(self) -> bool {
        matches!(self, Self::Video | Self::VideoAndAudio)
    }

    pub fn has_audio(self) -> bool {
        matches!(self, Self::Audio | Self::VideoAndAudio)
    }
}

/// Answers `MediaSource.isTypeSupported()` and `addSourceBuffer()`.
/// Media Source accepts MP4 and WebM with explicit codecs. `supported` is
/// false in builds without the media decoders.
pub fn media_source_tracks(input: &str, supported: bool) -> Option<MediaSourceTracks> {
    if !supported {
        return None;
    }
    let mime = mime_essence(input)?;
    let (name, allows_video) = container(mime.as_str())?;
    if !matches!(name, "mp4" | "webm") {
        return None;
    }
    let codecs = mime_parameter(input, "codecs")?;
    match checked_codecs(name, allows_video, &codecs)? {
        (true, false) => Some(MediaSourceTracks::Video),
        (false, true) => Some(MediaSourceTracks::Audio),
        (true, true) => Some(MediaSourceTracks::VideoAndAudio),
        (false, false) => None,
    }
}
