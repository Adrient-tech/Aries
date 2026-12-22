//! Screen capture: xdg-desktop-portal ScreenCast session (ashpd / zbus) gives a
//! PipeWire remote and node id; the `pipewire-stream` feature reads frames.

use crate::manager::CaptureError;
use crate::track::Track;
use std::sync::Arc;

#[cfg(not(all(feature = "screen", target_os = "linux")))]
pub(crate) fn open() -> Result<Arc<Track>, CaptureError> {
    Err(CaptureError::NotSupported("screen capture is not built in".into()))
}

#[cfg(all(feature = "screen", not(feature = "pipewire-stream"), target_os = "linux"))]
pub(crate) fn open() -> Result<Arc<Track>, CaptureError> {
    Err(CaptureError::NotSupported(
        "built without the `pipewire-stream` feature; the portal session works but frames cannot be read".into(),
    ))
}

#[cfg(all(feature = "pipewire-stream", target_os = "linux"))]
pub(crate) use imp::open;

#[cfg(all(feature = "pipewire-stream", target_os = "linux"))]
mod imp {
    use super::*;
    use crate::track::{MediaKind, register_local_track};
    use aries_image::RgbaImage;
    use ashpd::desktop::PersistMode;
    use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
    use pipewire as pw;
    use pw::{properties::properties, spa};
    use spa::pod::Pod;
    use std::os::fd::OwnedFd;

    struct Portal {
        fd: OwnedFd,
        node_id: u32,
        // Dropping the session closes the cast, so it lives as long as the thread.
        _session_keepalive: Box<dyn std::any::Any + Send>,
    }

    fn portal_session() -> Result<Portal, CaptureError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| CaptureError::NotReadable(e.to_string()))?;
        runtime.block_on(async {
            let map = |e: ashpd::Error| CaptureError::NotReadable(e.to_string());
            let proxy = Screencast::new().await.map_err(map)?;
            let session = proxy.create_session(Default::default()).await.map_err(map)?;
            proxy
                .select_sources(
                    &session,
                    SelectSourcesOptions::default()
                        .set_cursor_mode(CursorMode::EMBEDDED)
                        .set_sources(SourceType::MONITOR | SourceType::WINDOW)
                        .set_multiple(false)
                        .set_persist_mode(PersistMode::DoNot),
                )
                .await
                .map_err(map)?;
            // The portal shows its picker here. A cancelled picker is an error response.
            let streams = proxy
                .start(&session, None, Default::default())
                .await
                .map_err(map)?
                .response()
                .map_err(|_| CaptureError::NotAllowed("The screen share was cancelled".into()))?;
            let stream = streams
                .streams()
                .first()
                .ok_or_else(|| CaptureError::NotFound("No screen was selected".into()))?;
            let node_id = stream.pipe_wire_node_id();
            let fd = proxy
                .open_pipe_wire_remote(&session, Default::default())
                .await
                .map_err(map)?;
            Ok(Portal {
                fd,
                node_id,
                _session_keepalive: Box::new((proxy, session)),
            })
        })
    }

    #[derive(Default)]
    struct StreamState {
        format: spa::param::video::VideoInfoRaw,
    }

    pub(crate) fn open() -> Result<Arc<Track>, CaptureError> {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), CaptureError>>();
        let (track_tx, track_rx) = std::sync::mpsc::channel::<Arc<Track>>();
        let (quit_tx, quit_rx) = pw::channel::channel::<()>();

        std::thread::Builder::new()
            .name("aries-screen".into())
            .spawn(move || {
                // The portal session lives on this thread so it stays open while we read.
                let portal = match portal_session() {
                    Ok(portal) => portal,
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                        return;
                    }
                };
                pw::init();
                let run = || -> Result<(), pw::Error> {
                    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
                    let context = pw::context::ContextRc::new(&mainloop, None)?;
                    let core = context.connect_fd_rc(portal.fd, None)?;
                    let _quit = quit_rx.attach(mainloop.loop_(), {
                        let mainloop = mainloop.clone();
                        move |_| mainloop.quit()
                    });
                    let stream = pw::stream::StreamBox::new(
                        &core,
                        "aries-screen-capture",
                        properties! {
                            *pw::keys::MEDIA_TYPE => "Video",
                            *pw::keys::MEDIA_CATEGORY => "Capture",
                            *pw::keys::MEDIA_ROLE => "Screen",
                        },
                    )?;
                    let track_slot: std::rc::Rc<std::cell::RefCell<Option<std::sync::Weak<Track>>>> =
                        Default::default();
                    let track_for_process = track_slot.clone();
                    let track_for_state = track_slot.clone();
                    let _listener = stream
                        .add_local_listener_with_user_data(StreamState::default())
                        .state_changed(move |_, _, old, new| {
                            // The user stopped the share from the desktop's own indicator, or the
                            // compositor closed the stream: the track ends.
                            use pw::stream::StreamState as S;
                            let ended = matches!(new, S::Error(_))
                                || (matches!(new, S::Unconnected) && !matches!(old, S::Connecting));
                            if ended {
                                let weak = track_for_state.borrow().clone();
                                if let Some(track) = weak.and_then(|w| w.upgrade()) {
                                    track.end_from_source();
                                }
                            }
                        })
                        .param_changed(|_, state, id, param| {
                            let Some(param) = param else { return };
                            if id != spa::param::ParamType::Format.as_raw() {
                                return;
                            }
                            let Ok((media_type, media_subtype)) = spa::param::format_utils::parse_format(param)
                            else {
                                return;
                            };
                            if media_type != spa::param::format::MediaType::Video
                                || media_subtype != spa::param::format::MediaSubtype::Raw
                            {
                                return;
                            }
                            let _ = state.format.parse(param);
                        })
                        .process(move |stream, state| {
                            let Some(mut buffer) = stream.dequeue_buffer() else { return };
                            let datas = buffer.datas_mut();
                            let Some(data) = datas.first_mut() else { return };
                            let size = state.format.size();
                            let (width, height) = (size.width as usize, size.height as usize);
                            let stride = data.chunk().stride() as usize;
                            let Some(bytes) = data.data() else { return };
                            if width == 0 || height == 0 || stride == 0 {
                                return;
                            }
                            let format = state.format.format();
                            let rgba = convert_to_rgba(bytes, width, height, stride, format);
                            let Some(rgba) = rgba else { return };
                            let weak = track_for_process.borrow().clone();
                            if let Some(track) = weak.and_then(|w| w.upgrade()) {
                                let rate = state.format.framerate();
                                let fps = if rate.denom == 0 { 0.0 } else { rate.num as f32 / rate.denom as f32 };
                                track.set_settings(width as u32, height as u32, fps);
                                track.push_video(Arc::new(RgbaImage {
                                    width: width as u32,
                                    height: height as u32,
                                    rgba,
                                }));
                            }
                        })
                        .register()?;

                    let obj = spa::pod::object!(
                        spa::utils::SpaTypes::ObjectParamFormat,
                        spa::param::ParamType::EnumFormat,
                        spa::pod::property!(
                            spa::param::format::FormatProperties::MediaType,
                            Id,
                            spa::param::format::MediaType::Video
                        ),
                        spa::pod::property!(
                            spa::param::format::FormatProperties::MediaSubtype,
                            Id,
                            spa::param::format::MediaSubtype::Raw
                        ),
                        spa::pod::property!(
                            spa::param::format::FormatProperties::VideoFormat,
                            Choice,
                            Enum,
                            Id,
                            spa::param::video::VideoFormat::BGRx,
                            spa::param::video::VideoFormat::BGRx,
                            spa::param::video::VideoFormat::BGRA,
                            spa::param::video::VideoFormat::RGBx,
                            spa::param::video::VideoFormat::RGBA,
                            spa::param::video::VideoFormat::RGB,
                        ),
                        spa::pod::property!(
                            spa::param::format::FormatProperties::VideoSize,
                            Choice,
                            Range,
                            Rectangle,
                            spa::utils::Rectangle { width: 1280, height: 720 },
                            spa::utils::Rectangle { width: 1, height: 1 },
                            spa::utils::Rectangle { width: 8192, height: 8192 }
                        ),
                        spa::pod::property!(
                            spa::param::format::FormatProperties::VideoFramerate,
                            Choice,
                            Range,
                            Fraction,
                            spa::utils::Fraction { num: 30, denom: 1 },
                            spa::utils::Fraction { num: 0, denom: 1 },
                            spa::utils::Fraction { num: 120, denom: 1 }
                        ),
                    );
                    let values: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(
                        std::io::Cursor::new(Vec::new()),
                        &spa::pod::Value::Object(obj),
                    )
                    .map_err(|_| pw::Error::CreationFailed)?
                    .0
                    .into_inner();
                    let mut params = [Pod::from_bytes(&values).ok_or(pw::Error::CreationFailed)?];
                    stream.connect(
                        spa::utils::Direction::Input,
                        Some(portal.node_id),
                        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
                        &mut params,
                    )?;
                    let _ = ready_tx.send(Ok(()));
                    if let Ok(track) = track_rx.recv() {
                        *track_slot.borrow_mut() = Some(Arc::downgrade(&track));
                    }
                    mainloop.run();
                    Ok(())
                };
                if let Err(error) = run() {
                    let _ = ready_tx.send(Err(CaptureError::NotReadable(error.to_string())));
                }
                drop(portal._session_keepalive);
            })
            .map_err(|e| CaptureError::NotReadable(e.to_string()))?;

        ready_rx
            .recv()
            .map_err(|_| CaptureError::NotReadable("screen capture thread ended".into()))??;
        let track = register_local_track(MediaKind::Video, "Screen", "screen", move || {
            let _ = quit_tx.send(());
        });
        let _ = track_tx.send(Arc::clone(&track));
        Ok(track)
    }

    /// Copies one PipeWire frame into tightly packed RGBA. None for formats we did not request.
    fn convert_to_rgba(
        bytes: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        format: spa::param::video::VideoFormat,
    ) -> Option<Vec<u8>> {
        use spa::param::video::VideoFormat as F;
        let (bpp, bgr_order, has_alpha) = match format {
            F::BGRx => (4, true, false),
            F::BGRA => (4, true, true),
            F::RGBx => (4, false, false),
            F::RGBA => (4, false, true),
            F::RGB => (3, false, false),
            _ => return None,
        };
        if bytes.len() < stride * (height - 1) + width * bpp {
            return None;
        }
        let mut out = vec![255u8; width * height * 4];
        for y in 0..height {
            let row = &bytes[y * stride..y * stride + width * bpp];
            let out_row = &mut out[y * width * 4..(y + 1) * width * 4];
            for x in 0..width {
                let p = &row[x * bpp..x * bpp + bpp];
                let (r, g, b) = if bgr_order { (p[2], p[1], p[0]) } else { (p[0], p[1], p[2]) };
                out_row[x * 4] = r;
                out_row[x * 4 + 1] = g;
                out_row[x * 4 + 2] = b;
                if has_alpha {
                    out_row[x * 4 + 3] = p[3];
                }
            }
        }
        Some(out)
    }
}
