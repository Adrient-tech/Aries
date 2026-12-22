//! Aries: Wayland colour management (`wp_color_manager_v1`) for HDR output.
//!
//! The compositor advertises what it can do (`Caps`) and, per `wl_output`, the image description
//! the output expects (`OutputColor`). A window that sits on an HDR output and whose renderer can
//! present `Rgba16Float` or `Rgb10a2Unorm` marks its surface with a matching image description:
//!
//! * scRGB FP16: `create_windows_scrgb` (sRGB primaries, extended linear, 1.0 = 80 nits).
//! * PQ 10-bit: a parametric description (`st2084_pq`, BT.2020), or `create_windows_bt2100`.
//!
//! X11 has no equivalent and stays SDR.

use std::collections::HashMap;

use gpui_wgpu::HdrOutputMode;
use wayland_backend::client::ObjectId;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1, wp_color_management_surface_v1, wp_color_manager_v1,
    wp_image_description_creator_params_v1, wp_image_description_info_v1, wp_image_description_v1,
};

use super::client::{WaylandClientStatePtr, get_window};

/// SDR reference white used when the output does not report one (ITU-R BT.2408).
pub(crate) const DEFAULT_REFERENCE_WHITE_NITS: f32 = 203.0;

/// What the compositor's colour manager supports.
#[derive(Clone, Debug, Default)]
pub(crate) struct Caps {
    pub parametric: bool,
    pub windows_scrgb: bool,
    pub windows_bt2100: bool,
    pub pq: bool,
    pub bt2020: bool,
    /// `wp_color_manager_v1.done` arrived, so the lists above are complete.
    pub done: bool,
}

/// The image description of one `wl_output`, reduced to what HDR output needs.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct OutputColor {
    /// The output is driven in an HDR encoding.
    pub hdr: bool,
    /// Peak luminance in cd/m2 (0 when unknown).
    pub peak_nits: f32,
    /// SDR reference white in cd/m2 (0 when unknown).
    pub reference_nits: f32,
}

impl OutputColor {
    pub(crate) fn headroom(&self) -> f32 {
        let reference = self.reference_white();
        if self.peak_nits > reference {
            self.peak_nits / reference
        } else {
            1.0
        }
    }

    pub(crate) fn reference_white(&self) -> f32 {
        if (100.0..=400.0).contains(&self.reference_nits) {
            self.reference_nits
        } else {
            DEFAULT_REFERENCE_WHITE_NITS
        }
    }
}

#[derive(Default)]
struct PendingInfo {
    tf_hdr: bool,
    max_lum: f32,
    target_max_lum: f32,
    reference_lum: f32,
}

/// Colour management state shared by the client and all of its windows (one thread).
#[derive(Default)]
pub(crate) struct ColorInfo {
    pub caps: Caps,
    /// Keyed by `wl_output` object id.
    pub outputs: HashMap<ObjectId, OutputColor>,
    output_objects: HashMap<ObjectId, wp_color_management_output_v1::WpColorManagementOutputV1>,
    pending: HashMap<ObjectId, PendingInfo>,
}

/// Which request an image description object answers.
#[derive(Clone, Debug)]
pub(crate) enum DescriptionTag {
    /// The current description of this `wl_output`; read it with `get_information`.
    Output(ObjectId),
    /// Created for the window whose `wl_surface` has this id.
    Surface(ObjectId, HdrOutputMode),
}

/// Starts reading the image description of `output`. Called once the manager reported `done`
/// and again when the output's description changes.
pub(crate) fn request_output_description(
    manager: &wp_color_manager_v1::WpColorManagerV1,
    info: &mut ColorInfo,
    output: &wayland_client::protocol::wl_output::WlOutput,
    qh: &QueueHandle<WaylandClientStatePtr>,
) {
    let id = output.id();
    let object = match info.output_objects.get(&id) {
        Some(object) => object.clone(),
        None => {
            let object = manager.get_output(output, qh, id.clone());
            info.output_objects.insert(id.clone(), object.clone());
            object
        }
    };
    object.get_image_description(qh, DescriptionTag::Output(id));
}

/// Picks the HDR mode a window can use, preferring FP16 scRGB. `renderer_modes` is what the
/// window's swapchain can present.
pub(crate) fn choose_mode(caps: &Caps, renderer_modes: &[HdrOutputMode]) -> Option<HdrOutputMode> {
    if !caps.done {
        return None;
    }
    if caps.windows_scrgb && renderer_modes.contains(&HdrOutputMode::ScRgb) {
        return Some(HdrOutputMode::ScRgb);
    }
    let pq_description = (caps.parametric && caps.pq && caps.bt2020) || caps.windows_bt2100;
    if pq_description && renderer_modes.contains(&HdrOutputMode::Pq) {
        return Some(HdrOutputMode::Pq);
    }
    None
}

/// Creates the image description for `mode`. Its `ready` or `failed` event is routed to the
/// window through [`DescriptionTag::Surface`].
pub(crate) fn create_description(
    manager: &wp_color_manager_v1::WpColorManagerV1,
    caps: &Caps,
    mode: HdrOutputMode,
    surface: ObjectId,
    qh: &QueueHandle<WaylandClientStatePtr>,
) -> Option<wp_image_description_v1::WpImageDescriptionV1> {
    let tag = DescriptionTag::Surface(surface, mode);
    match mode {
        HdrOutputMode::ScRgb => Some(manager.create_windows_scrgb(qh, tag)),
        HdrOutputMode::Pq => {
            if caps.parametric && caps.pq && caps.bt2020 {
                let creator = manager.create_parametric_creator(qh, ());
                creator.set_tf_named(wp_color_manager_v1::TransferFunction::St2084Pq);
                creator.set_primaries_named(wp_color_manager_v1::Primaries::Bt2020);
                Some(creator.create(qh, tag))
            } else if caps.windows_bt2100 && manager.version() >= 3 {
                Some(manager.create_windows_bt2100(qh, tag))
            } else {
                None
            }
        }
    }
}

impl Dispatch<wp_color_manager_v1::WpColorManagerV1, ()> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        manager: &wp_color_manager_v1::WpColorManagerV1,
        event: wp_color_manager_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        use wp_color_manager_v1::{Event, Feature, Primaries, TransferFunction};
        let client = this.get_client();
        let state = client.borrow_mut();
        let color = state.color_info();
        match event {
            Event::SupportedFeature {
                feature: WEnum::Value(feature),
            } => {
                let mut info = color.borrow_mut();
                match feature {
                    Feature::Parametric => info.caps.parametric = true,
                    Feature::WindowsScrgb => info.caps.windows_scrgb = true,
                    Feature::WindowsBt2100 => info.caps.windows_bt2100 = true,
                    _ => {}
                }
            }
            Event::SupportedTfNamed {
                tf: WEnum::Value(TransferFunction::St2084Pq),
            } => color.borrow_mut().caps.pq = true,
            Event::SupportedPrimariesNamed {
                primaries: WEnum::Value(Primaries::Bt2020),
            } => color.borrow_mut().caps.bt2020 = true,
            Event::Done => {
                color.borrow_mut().caps.done = true;
                let outputs: Vec<_> = state.wl_outputs().values().cloned().collect();
                for output in outputs {
                    request_output_description(manager, &mut color.borrow_mut(), &output, qh);
                }
                let windows = state.window_list();
                drop(state);
                for window in windows {
                    window.update_hdr();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wp_color_management_output_v1::WpColorManagementOutputV1, ObjectId>
    for WaylandClientStatePtr
{
    fn event(
        this: &mut Self,
        _: &wp_color_management_output_v1::WpColorManagementOutputV1,
        event: wp_color_management_output_v1::Event,
        output_id: &ObjectId,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wp_color_management_output_v1::Event::ImageDescriptionChanged = event {
            let client = this.get_client();
            let state = client.borrow_mut();
            let (Some(manager), Some(output)) = (
                state.color_manager().cloned(),
                state.wl_outputs().get(output_id).cloned(),
            ) else {
                return;
            };
            let color = state.color_info();
            request_output_description(&manager, &mut color.borrow_mut(), &output, qh);
        }
    }
}

impl Dispatch<wp_image_description_v1::WpImageDescriptionV1, DescriptionTag>
    for WaylandClientStatePtr
{
    fn event(
        this: &mut Self,
        description: &wp_image_description_v1::WpImageDescriptionV1,
        event: wp_image_description_v1::Event,
        tag: &DescriptionTag,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        use wp_image_description_v1::Event;
        let ready = matches!(event, Event::Ready { .. } | Event::Ready2 { .. });
        let failed = matches!(event, Event::Failed { .. });
        if !ready && !failed {
            return;
        }
        match tag {
            DescriptionTag::Output(output_id) => {
                if ready {
                    description.get_information(qh, output_id.clone());
                } else {
                    let client = this.get_client();
                    client.borrow().color_info().borrow_mut().pending.remove(output_id);
                }
                description.destroy();
            }
            DescriptionTag::Surface(surface_id, mode) => {
                let client = this.get_client();
                let mut state = client.borrow_mut();
                let Some(window) = get_window(&mut state, surface_id) else {
                    description.destroy();
                    return;
                };
                drop(state);
                window.handle_color_description(description, *mode, ready);
            }
        }
    }
}

impl Dispatch<wp_image_description_info_v1::WpImageDescriptionInfoV1, ObjectId>
    for WaylandClientStatePtr
{
    fn event(
        this: &mut Self,
        _: &wp_image_description_info_v1::WpImageDescriptionInfoV1,
        event: wp_image_description_info_v1::Event,
        output_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wp_color_manager_v1::TransferFunction;
        use wp_image_description_info_v1::Event;
        let client = this.get_client();
        let state = client.borrow_mut();
        let color = state.color_info();
        match event {
            Event::TfNamed { tf } => {
                let hdr = matches!(
                    tf,
                    WEnum::Value(
                        TransferFunction::St2084Pq
                            | TransferFunction::Hlg
                            | TransferFunction::ExtLinear
                            | TransferFunction::ExtSrgb
                    )
                );
                color
                    .borrow_mut()
                    .pending
                    .entry(output_id.clone())
                    .or_default()
                    .tf_hdr = hdr;
            }
            Event::Luminances {
                max_lum,
                reference_lum,
                ..
            } => {
                let mut info = color.borrow_mut();
                let pending = info.pending.entry(output_id.clone()).or_default();
                pending.max_lum = max_lum as f32;
                pending.reference_lum = reference_lum as f32;
            }
            Event::TargetLuminance { max_lum, .. } => {
                color
                    .borrow_mut()
                    .pending
                    .entry(output_id.clone())
                    .or_default()
                    .target_max_lum = max_lum as f32;
            }
            Event::Done => {
                let pending = color
                    .borrow_mut()
                    .pending
                    .remove(output_id)
                    .unwrap_or_default();
                // The display's real peak is its target volume when it reports one.
                let peak = if pending.target_max_lum > 0.0 {
                    pending.target_max_lum
                } else {
                    pending.max_lum
                };
                let reference = if pending.reference_lum > 0.0 {
                    pending.reference_lum
                } else {
                    DEFAULT_REFERENCE_WHITE_NITS
                };
                // HDR when the output uses an HDR transfer function, or reports a peak well above
                // SDR white on a panel bright enough to matter.
                let hdr = pending.tf_hdr || (peak >= 400.0 && peak > reference * 1.5);
                color.borrow_mut().outputs.insert(
                    output_id.clone(),
                    OutputColor {
                        hdr,
                        peak_nits: peak,
                        reference_nits: reference,
                    },
                );
                let windows = state.window_list();
                drop(state);
                for window in windows {
                    window.update_hdr();
                }
            }
            _ => {}
        }
    }
}

delegate_noop!(WaylandClientStatePtr: ignore wp_color_management_surface_v1::WpColorManagementSurfaceV1);
delegate_noop!(WaylandClientStatePtr: ignore wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1);
