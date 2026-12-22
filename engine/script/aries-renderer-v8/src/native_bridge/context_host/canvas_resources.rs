use std::{cell::RefCell, collections::HashMap, sync::Arc};

use aries_gpu_layer::{LayerPresent, LayerPresenter, LayerSlot};

use crate::context_bootstrap::{CanvasPixels, GpuFrameSource};

use crate::document_runtime::DomHandle;
use crate::native_bridge::context_host::visual_resource_generation::VisualResourceGeneration;

/// A GPU canvas shown through a GPU layer: the page paints a transparent
/// placeholder and the window draws the canvas picture from `slot`.
struct GpuLayerHandle {
    slot: Arc<LayerSlot>,
    present: LayerPresenter,
    /// 1x1 transparent image whose RGB bytes carry the slot id.
    placeholder: Arc<aries_image::RgbaImage>,
}

const MAX_RETAINED_CANVAS_PAINT_BYTES: usize = 256 * 1024 * 1024;

struct CanvasResource {
    storage: CanvasPixels,
    snapshot: RefCell<Option<Arc<aries_image::RgbaImage>>>,
    /// Pixel buffer recycled from the last unshared snapshot.
    spare: RefCell<Option<Vec<u8>>>,
}

pub(super) struct CanvasResourceStore {
    pixels_by_element: HashMap<DomHandle, CanvasResource>,
    /// GPU-backed canvases (WebGL, WebGPU). The host pulls a finished frame
    /// from the source each time it needs the canvas picture, so frames drawn
    /// between two paints cost one read-back.
    gpu_sources: HashMap<DomHandle, GpuFrameSource>,
    /// Zero-copy layers of GPU canvases (see `aries-gpu-layer`).
    gpu_layers: HashMap<DomHandle, GpuLayerHandle>,
    /// Video elements shown through a GPU layer (hardware-decoded pictures).
    video_layers: HashMap<DomHandle, std::rc::Rc<aries_webgl::video::VideoLayer>>,
    /// False while a paint needs real canvas pixels (screenshot, PDF, capture):
    /// GPU layers then paint their picture from read-back like before.
    layers_allowed: std::cell::Cell<bool>,
    retained_bytes: usize,
    visual_generation: VisualResourceGeneration,
}

impl CanvasResourceStore {
    pub(super) fn new(visual_generation: VisualResourceGeneration) -> Self {
        Self {
            pixels_by_element: HashMap::new(),
            gpu_sources: HashMap::new(),
            gpu_layers: HashMap::new(),
            video_layers: HashMap::new(),
            layers_allowed: std::cell::Cell::new(true),
            retained_bytes: 0,
            visual_generation,
        }
    }

    fn replace(&mut self, element: DomHandle, storage: CanvasPixels) -> bool {
        if let Some(resource) = self.pixels_by_element.get_mut(&element)
            && resource.storage.same_storage(&storage)
        {
            // Keep the old frame's buffer for the next copy when nothing
            // else still shares it.
            if let Some(old) = resource.snapshot.get_mut().take()
                && let Ok(image) = Arc::try_unwrap(old)
            {
                *resource.spare.get_mut() = Some(image.rgba);
            }
            self.visual_generation.bump();
            return true;
        }
        let previous_bytes = self
            .pixels_by_element
            .get(&element)
            .map_or(0, |resource| resource.storage.len());
        let Some(next_retained_bytes) = self
            .retained_bytes
            .checked_sub(previous_bytes)
            .and_then(|bytes| bytes.checked_add(storage.len()))
        else {
            return false;
        };
        if next_retained_bytes > MAX_RETAINED_CANVAS_PAINT_BYTES {
            return false;
        }
        self.pixels_by_element.insert(
            element,
            CanvasResource {
                storage,
                snapshot: RefCell::new(None),
                spare: RefCell::new(None),
            },
        );
        self.retained_bytes = next_retained_bytes;
        self.visual_generation.bump();
        true
    }

    fn remove(&mut self, element: DomHandle) -> bool {
        let Some(pixels) = self.pixels_by_element.remove(&element) else {
            return false;
        };
        self.retained_bytes = self.retained_bytes.saturating_sub(pixels.storage.len());
        self.visual_generation.bump();
        true
    }

    fn get(&self, element: DomHandle) -> Option<Arc<aries_image::RgbaImage>> {
        // A GPU canvas that drew since the last paint replaces its snapshot
        // with the newest frame.
        if let Some(source) = self.gpu_sources.get(&element)
            && let Some(frame) = source()
            && let Ok(image) = aries_image::RgbaImage::try_new(frame.width, frame.height, frame.rgba)
        {
            let image = Arc::new(image);
            if let Some(resource) = self.pixels_by_element.get(&element) {
                *resource.snapshot.borrow_mut() = Some(image.clone());
            }
            return Some(image);
        }
        let resource = self.pixels_by_element.get(&element)?;
        let mut snapshot = resource.snapshot.borrow_mut();
        if snapshot.is_none() {
            let storage = &resource.storage;
            let mut buffer = resource.spare.borrow_mut().take().unwrap_or_default();
            storage.copy_into(&mut buffer);
            let pixels =
                aries_image::RgbaImage::try_new(storage.width, storage.height, buffer).ok()?;
            *snapshot = Some(Arc::new(pixels));
        }
        snapshot.clone()
    }

    fn elements(&self) -> impl Iterator<Item = DomHandle> + '_ {
        self.pixels_by_element.keys().copied()
    }

    fn set_gpu_source(&mut self, element: DomHandle, source: GpuFrameSource) {
        self.gpu_sources.insert(element, source);
        self.visual_generation.bump();
    }

    /// The GPU canvas drew: make the host repaint it.
    fn mark_gpu_dirty(&self, element: DomHandle) {
        if self.gpu_sources.contains_key(&element) {
            self.visual_generation.bump();
        }
    }

    fn remove_gpu_source(&mut self, element: DomHandle) -> bool {
        self.video_layers.remove(&element);
        let layer = self.gpu_layers.remove(&element).is_some();
        self.gpu_sources.remove(&element).is_some() || layer
    }

    /// Register a zero-copy layer for a GPU canvas. Returns its slot.
    fn set_gpu_layer(
        &mut self,
        element: DomHandle,
        translucent: bool,
        present: LayerPresenter,
    ) -> Option<Arc<LayerSlot>> {
        if !aries_gpu_layer::enabled() {
            return None;
        }
        // When a layer falls back to pixels, the page must paint again.
        let generation = self.visual_generation.clone();
        let slot = LayerSlot::new(Arc::new(move || generation.bump()), translucent);
        let [r, g, b, a] = slot.placeholder_pixel();
        let placeholder =
            Arc::new(aries_image::RgbaImage::try_new(1, 1, vec![r, g, b, a]).ok()?);
        self.gpu_layers.insert(
            element,
            GpuLayerHandle { slot: slot.clone(), present, placeholder },
        );
        self.visual_generation.bump();
        Some(slot)
    }

    fn set_video_surface(
        &mut self,
        media: DomHandle,
        surface: Option<Arc<aries_gpu_layer::VideoSurface>>,
    ) {
        if let Some(layer) = self.video_layers.get(&media) {
            if surface.is_none()
                && let Some(handle) = self.gpu_layers.get(&media)
            {
                // A software picture arrived (stream switched): the video
                // paints through the normal image path from now on.
                handle.slot.request_pixels();
            }
            layer.set_surface(surface);
            return;
        }
        let Some(surface) = surface else {
            return;
        };
        if !aries_gpu_layer::interop_enabled() || aries_gpu_layer::shared_gpu().is_none() {
            return;
        }
        let Ok(layer) = aries_webgl::video::VideoLayer::new() else {
            return;
        };
        layer.set_surface(Some(surface));
        let presenter_layer = layer.clone();
        let present: LayerPresenter = std::rc::Rc::new(move |slot| presenter_layer.present(slot));
        if self.set_gpu_layer(media, false, present).is_some() {
            self.video_layers.insert(media, layer);
        }
    }

    /// `(width, height, placeholder)` when `element` is shown through a layer
    /// right now. Presents the newest drawing to the layer first. Falls back
    /// (returns `None`, remembers it) when the canvas cannot use layers.
    fn layer_placeholder(
        &self,
        element: DomHandle,
    ) -> Option<(u32, u32, Arc<aries_image::RgbaImage>)> {
        let layer = self.gpu_layers.get(&element)?;
        if layer.slot.pixels_requested() || !self.layers_allowed.get() {
            return None;
        }
        match (layer.present)(&layer.slot) {
            LayerPresent::Unavailable => {
                layer.slot.request_pixels();
                return None;
            }
            LayerPresent::New | LayerPresent::Unchanged | LayerPresent::Busy => {}
        }
        let (width, height) = layer.slot.size();
        // Nothing presented yet: let the normal path show the empty canvas.
        (width > 0 && height > 0).then(|| (width, height, layer.placeholder.clone()))
    }
}

impl Default for CanvasResourceStore {
    fn default() -> Self {
        Self::new(VisualResourceGeneration::default())
    }
}

impl super::PageScriptHost {
    pub(crate) fn replace_canvas_pixels(
        &mut self,
        element: DomHandle,
        storage: CanvasPixels,
    ) -> bool {
        if self.canvas_resources.replace(element, storage) {
            return true;
        }
        // Never let a previous frame survive a failed resize or an
        // over-budget surface admission.
        self.canvas_resources.remove(element);
        false
    }

    pub(crate) fn remove_canvas_pixels(&mut self, element: DomHandle) -> bool {
        self.canvas_resources.remove(element)
    }

    /// Register the frame source of a GPU-backed canvas (WebGL, WebGPU).
    pub(crate) fn set_canvas_gpu_source(&mut self, element: DomHandle, source: GpuFrameSource) {
        self.canvas_resources.set_gpu_source(element, source);
    }

    /// A GPU canvas drew; the next paint pulls its new frame.
    pub(crate) fn mark_canvas_gpu_dirty(&mut self, element: DomHandle) {
        self.canvas_resources.mark_gpu_dirty(element);
    }

    /// Turn GPU layers off while a paint needs CPU pixels (screenshot, PDF,
    /// CDP capture) and on again after it. Cheap; call around such paints.
    pub(crate) fn set_canvas_layers_allowed(&self, allowed: bool) {
        self.canvas_resources.layers_allowed.set(allowed);
    }

    /// The picture of a video element changed (chosen by the media clock).
    /// `surface` is the decoder's dmabuf picture, or `None` for a software
    /// picture (the video then paints through the normal image path). The
    /// first surface turns the element into a GPU layer.
    pub(crate) fn set_video_layer_surface(
        &mut self,
        media: DomHandle,
        surface: Option<Arc<aries_gpu_layer::VideoSurface>>,
    ) {
        self.canvas_resources.set_video_surface(media, surface);
    }

    /// Register the zero-copy layer of a GPU canvas. `present` publishes the
    /// newest drawing to the slot it is given (GPU copy, no read-back).
    pub(crate) fn set_canvas_gpu_layer(
        &mut self,
        element: DomHandle,
        translucent: bool,
        present: LayerPresenter,
    ) -> Option<Arc<LayerSlot>> {
        self.canvas_resources.set_gpu_layer(element, translucent, present)
    }

    /// Size and transparent placeholder to lay out instead of the canvas
    /// pixels, when the canvas is shown through a GPU layer. The layout code
    /// calls this before `canvas_pixels_for_layout`.
    pub(crate) fn canvas_gpu_layer_placeholder(
        &self,
        element: DomHandle,
    ) -> Option<(u32, u32, Arc<aries_image::RgbaImage>)> {
        self.canvas_resources.layer_placeholder(element)
    }

    pub(crate) fn remove_canvas_gpu_source(&mut self, element: DomHandle) -> bool {
        self.canvas_resources.remove_gpu_source(element)
    }

    pub(crate) fn canvas_pixels_for_layout(
        &self,
        element: DomHandle,
    ) -> Option<Arc<aries_image::RgbaImage>> {
        self.canvas_resources.get(element)
    }

    pub(in crate::native_bridge::context_host) fn retire_canvas_resources_for_document(
        &mut self,
        document: DomHandle,
    ) -> usize {
        // Resolve ownership at retirement time so an adopted canvas keeps its
        // bitmap with the new Document.
        let retired = self
            .canvas_resources
            .elements()
            .filter(|element| self.dom_host().owner_document_handle(*element) == Some(document))
            .collect::<Vec<_>>();
        for element in &retired {
            self.canvas_resources.remove(*element);
            self.canvas_resources.remove_gpu_source(*element);
        }
        retired.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_a_canvas_resource_preserves_old_snapshot_arcs_and_exact_accounting() {
        let mut store = CanvasResourceStore::default();
        let element = DomHandle::new(7);
        assert!(store.replace(
            element,
            CanvasPixels::from_owned(2, 1, vec![255, 0, 0, 255, 255, 0, 0, 255])
        ));
        assert_eq!(store.retained_bytes, 8);
        let old_snapshot = store.get(element).expect("first canvas frame");

        assert!(store.replace(
            element,
            CanvasPixels::from_owned(1, 1, vec![0, 0, 255, 255])
        ));
        assert_eq!(store.retained_bytes, 4);
        assert_eq!(old_snapshot.rgba, [255, 0, 0, 255, 255, 0, 0, 255]);
        assert_eq!(store.get(element).unwrap().rgba, [0, 0, 255, 255]);

        assert!(store.remove(element));
        assert_eq!(store.retained_bytes, 0);
        assert!(!store.remove(element));
    }
}
