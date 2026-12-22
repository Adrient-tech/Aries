//! Shared EGL display and GLES 3 context creation (no window, no X/Wayland
//! surface). libEGL is loaded at run time so a machine without it still runs
//! the browser; WebGL then reports "unsupported" instead of crashing.

use std::{cell::RefCell, ffi::c_void, rc::Rc};

use khronos_egl as egl;

type EglInstance = egl::DynamicInstance<egl::EGL1_4>;

/// The process-wide EGL display. Created once on first use, never terminated
/// (a later WebGL context in the same page reuses it).
pub(crate) struct EglShared {
    pub(crate) instance: EglInstance,
    pub(crate) display: egl::Display,
    pub(crate) config: egl::Config,
    /// False on drivers that cannot bind a context without a surface.
    pub(crate) surfaceless: bool,
    /// The display's EGL extension string.
    pub(crate) extensions: String,
}

thread_local! {
    static SHARED: RefCell<Option<Result<Rc<EglShared>, String>>> = const { RefCell::new(None) };
    /// Id of the context currently bound on this thread, to skip redundant
    /// `eglMakeCurrent` calls (they are not free on some drivers).
    static CURRENT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(crate) fn shared() -> Result<Rc<EglShared>, String> {
    SHARED.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.get_or_insert_with(open_display).clone()
    })
}

fn open_display() -> Result<Rc<EglShared>, String> {
    // SAFETY: loading the system EGL library; its C API matches the khronos-egl
    // declarations.
    let instance = unsafe { EglInstance::load_required() }
        .map_err(|error| format!("libEGL is not available: {error:?}"))?;
    // SAFETY: EGL_DEFAULT_DISPLAY is always a valid argument.
    let display = unsafe { instance.get_display(egl::DEFAULT_DISPLAY) }
        .ok_or_else(|| "EGL has no default display".to_owned())?;
    instance
        .initialize(display)
        .map_err(|error| format!("eglInitialize failed: {error:?}"))?;
    let extensions = instance
        .query_string(Some(display), egl::EXTENSIONS)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let surfaceless = extensions.contains("EGL_KHR_surfaceless_context");

    // Prefer a config that supports ES 3; fall back to any ES 2 config (Mesa
    // exposes ES 3 contexts from ES 2 configs).
    let config = [egl::OPENGL_ES3_BIT, egl::OPENGL_ES2_BIT]
        .into_iter()
        .find_map(|renderable| {
            let attributes = [
                egl::SURFACE_TYPE,
                egl::PBUFFER_BIT,
                egl::RENDERABLE_TYPE,
                renderable,
                egl::RED_SIZE,
                8,
                egl::GREEN_SIZE,
                8,
                egl::BLUE_SIZE,
                8,
                egl::ALPHA_SIZE,
                8,
                egl::NONE,
            ];
            instance
                .choose_first_config(display, &attributes)
                .ok()
                .flatten()
        })
        .ok_or_else(|| "no usable EGL config for OpenGL ES".to_owned())?;
    Ok(Rc::new(EglShared {
        instance,
        display,
        config,
        surfaceless,
        extensions,
    }))
}

/// One EGL context, optionally with a 1x1 pbuffer for drivers that need a
/// surface to bind. The page never draws to the pbuffer; the WebGL drawing
/// buffer is a framebuffer object.
pub(crate) struct EglContext {
    shared: Rc<EglShared>,
    context: egl::Context,
    surface: Option<egl::Surface>,
    id: u64,
}

impl EglContext {
    pub(crate) fn new(id: u64) -> Result<Self, String> {
        let shared = shared()?;
        shared
            .instance
            .bind_api(egl::OPENGL_ES_API)
            .map_err(|error| format!("eglBindAPI failed: {error:?}"))?;
        let attributes = [egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE];
        let context = shared
            .instance
            .create_context(shared.display, shared.config, None, &attributes)
            .map_err(|error| format!("OpenGL ES 3 context creation failed: {error:?}"))?;
        let surface = if shared.surfaceless {
            None
        } else {
            let attributes = [egl::WIDTH, 1, egl::HEIGHT, 1, egl::NONE];
            match shared
                .instance
                .create_pbuffer_surface(shared.display, shared.config, &attributes)
            {
                Ok(surface) => Some(surface),
                Err(error) => {
                    let _ = shared.instance.destroy_context(shared.display, context);
                    return Err(format!("EGL pbuffer creation failed: {error:?}"));
                }
            }
        };
        Ok(Self {
            shared,
            context,
            surface,
            id,
        })
    }

    pub(crate) fn make_current(&self) -> bool {
        // GL calls without a current context abort inside the driver. Another
        // library on this thread (the window's renderer, a video decoder) may
        // have bound a different context or API since our last call, so ask
        // EGL instead of trusting a cached id.
        let _ = self.shared.instance.bind_api(egl::OPENGL_ES_API);
        if CURRENT.with(|current| current.get()) == self.id
            && self.shared.instance.get_current_context() == Some(self.context)
        {
            return true;
        }
        let result = self.shared.instance.make_current(
            self.shared.display,
            self.surface,
            self.surface,
            Some(self.context),
        );
        if result.is_ok() {
            CURRENT.with(|current| current.set(self.id));
            true
        } else {
            CURRENT.with(|current| current.set(0));
            false
        }
    }

    /// The dmabuf import and fence entry points, when the display has them.
    pub(crate) fn dmabuf_api(&self) -> Option<DmabufApi> {
        DmabufApi::load(&self.shared)
    }

    /// `(major, minor)` of the DRM render node of this display's EGL device
    /// (`EGL_EXT_device_query` + `EGL_EXT_device_drm_render_node`), or `None`
    /// when the driver does not say.
    pub(crate) fn drm_render_node(&self) -> Option<(u32, u32)> {
        use std::os::unix::fs::MetadataExt;
        const EGL_DEVICE_EXT: i32 = 0x322C;
        const EGL_DRM_RENDER_NODE_FILE_EXT: i32 = 0x3377;
        type QueryDisplayAttrib = unsafe extern "system" fn(*mut c_void, i32, *mut isize) -> u32;
        type QueryDeviceString = unsafe extern "system" fn(*mut c_void, i32) -> *const std::ffi::c_char;
        let find = |name: &str| self.shared.instance.get_proc_address(name).map(|function| function as *const c_void);
        let query_attrib = find("eglQueryDisplayAttribEXT")?;
        let query_string = find("eglQueryDeviceStringEXT")?;
        // SAFETY: the driver returned these addresses for the named functions,
        // whose C signatures match the types.
        let (query_attrib, query_string): (QueryDisplayAttrib, QueryDeviceString) =
            unsafe { (std::mem::transmute(query_attrib), std::mem::transmute(query_string)) };
        let mut device: isize = 0;
        // SAFETY: the display is valid; `device` is a live local.
        let ok = unsafe { query_attrib(self.shared.display.as_ptr(), EGL_DEVICE_EXT, &mut device) };
        if ok == 0 || device == 0 {
            return None;
        }
        // SAFETY: `device` is an EGLDeviceEXT the driver just returned.
        let path = unsafe { query_string(device as *mut c_void, EGL_DRM_RENDER_NODE_FILE_EXT) };
        if path.is_null() {
            return None;
        }
        // SAFETY: EGL returns a NUL-terminated static string.
        let path = unsafe { std::ffi::CStr::from_ptr(path) }.to_str().ok()?;
        let rdev = std::fs::metadata(path).ok()?.rdev();
        // Linux dev_t layout (glibc `major`/`minor`).
        let major = (((rdev >> 8) & 0xfff) | ((rdev >> 32) & !0xfff)) as u32;
        let minor = ((rdev & 0xff) | ((rdev >> 12) & !0xff)) as u32;
        Some((major, minor))
    }

    /// Address of a GL entry point, or null.
    pub(crate) fn proc_address(&self, name: &str) -> *const c_void {
        self.shared
            .instance
            .get_proc_address(name)
            .map_or(std::ptr::null(), |function| function as *const c_void)
    }
}

impl Drop for EglContext {
    fn drop(&mut self) {
        if self.shared.instance.get_current_context() == Some(self.context) {
            let _ = self
                .shared
                .instance
                .make_current(self.shared.display, None, None, None);
        }
        CURRENT.with(|current| {
            if current.get() == self.id {
                current.set(0);
            }
        });
        let _ = self
            .shared
            .instance
            .destroy_context(self.shared.display, self.context);
        if let Some(surface) = self.surface {
            let _ = self
                .shared
                .instance
                .destroy_surface(self.shared.display, surface);
        }
    }
}

// --- dmabuf import and native fences -----------------------------------------

type EglImageKhr = *mut c_void;

const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
const EGL_LINUX_DRM_FOURCC_EXT: i32 = 0x3271;
const EGL_DMA_BUF_PLANE0_FD_EXT: i32 = 0x3272;
const EGL_DMA_BUF_PLANE0_OFFSET_EXT: i32 = 0x3273;
const EGL_DMA_BUF_PLANE0_PITCH_EXT: i32 = 0x3274;
const EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT: i32 = 0x3443;
const EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT: i32 = 0x3444;
const EGL_IMAGE_PRESERVED_KHR: i32 = 0x30D2;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_NONE: i32 = 0x3038;
const EGL_SYNC_NATIVE_FENCE_ANDROID: u32 = 0x3144;
const EGL_SYNC_NATIVE_FENCE_FD_ANDROID: i32 = 0x3145;
const EGL_NO_NATIVE_FENCE_FD_ANDROID: i32 = -1;

type QueryModifiersFn =
    unsafe extern "system" fn(*mut c_void, i32, i32, *mut u64, *mut u32, *mut i32) -> u32;

struct FenceApi {
    create_sync: unsafe extern "system" fn(*mut c_void, u32, *const i32) -> *mut c_void,
    dup_fence_fd: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    destroy_sync: unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32,
}

/// `EGL_EXT_image_dma_buf_import` (and, when present,
/// `EGL_ANDROID_native_fence_sync`) entry points for one display.
pub(crate) struct DmabufApi {
    display: *mut c_void,
    create_image: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const i32) -> EglImageKhr,
    destroy_image: unsafe extern "system" fn(*mut c_void, EglImageKhr) -> u32,
    /// `glEGLImageTargetTexture2DOES`.
    image_target_texture: unsafe extern "system" fn(u32, EglImageKhr),
    modifiers: bool,
    /// `eglQueryDmaBufModifiersEXT`, when the display has the modifiers
    /// extension.
    query_modifiers: Option<QueryModifiersFn>,
    fence: Option<FenceApi>,
}

impl DmabufApi {
    fn load(shared: &EglShared) -> Option<Self> {
        let has = |name: &str| shared.extensions.split(' ').any(|extension| extension == name);
        if !has("EGL_EXT_image_dma_buf_import") || !has("EGL_KHR_image_base") {
            return None;
        }
        let find = |name: &str| shared.instance.get_proc_address(name).map(|function| function as *const c_void);
        let create_image = find("eglCreateImageKHR")?;
        let destroy_image = find("eglDestroyImageKHR")?;
        let image_target_texture = find("glEGLImageTargetTexture2DOES")?;
        let fence = if has("EGL_ANDROID_native_fence_sync") && has("EGL_KHR_fence_sync") {
            match (find("eglCreateSyncKHR"), find("eglDupNativeFenceFDANDROID"), find("eglDestroySyncKHR")) {
                (Some(create), Some(dup), Some(destroy)) => Some(FenceApi {
                    // SAFETY: the driver returned these addresses for the
                    // named functions, whose C signatures match the types.
                    create_sync: unsafe { std::mem::transmute(create) },
                    dup_fence_fd: unsafe { std::mem::transmute(dup) },
                    destroy_sync: unsafe { std::mem::transmute(destroy) },
                }),
                _ => None,
            }
        } else {
            None
        };
        let query_modifiers: Option<QueryModifiersFn> = if has("EGL_EXT_image_dma_buf_import_modifiers") {
            find("eglQueryDmaBufModifiersEXT")
                // SAFETY: the driver returned this address for the named
                // function, whose C signature matches the type.
                .map(|function| unsafe { std::mem::transmute(function) })
        } else {
            None
        };
        // SAFETY: as above.
        unsafe {
            Some(Self {
                query_modifiers,
                display: shared.display.as_ptr(),
                create_image: std::mem::transmute(create_image),
                destroy_image: std::mem::transmute(destroy_image),
                image_target_texture: std::mem::transmute(image_target_texture),
                modifiers: has("EGL_EXT_image_dma_buf_import_modifiers"),
                fence,
            })
        }
    }

    /// True when the display can import `fourcc` with `modifier` as a plain
    /// `GL_TEXTURE_2D` (not external-only). Without the query extension the
    /// answer cannot be known, so it is optimistic and the import itself is
    /// the test.
    pub(crate) fn supports_modifier(&self, fourcc: u32, modifier: u64) -> bool {
        let Some(query) = self.query_modifiers else {
            return true;
        };
        let mut count = 0i32;
        // SAFETY: a zero-length query writes only `count`.
        let ok = unsafe {
            query(self.display, fourcc as i32, 0, std::ptr::null_mut(), std::ptr::null_mut(), &mut count)
        };
        if ok == 0 || count <= 0 {
            return false;
        }
        let count = count.min(256);
        let mut modifiers = vec![0u64; count as usize];
        let mut external_only = vec![0u32; count as usize];
        let mut written = 0i32;
        // SAFETY: both arrays hold `count` entries.
        let ok = unsafe {
            query(
                self.display,
                fourcc as i32,
                count,
                modifiers.as_mut_ptr(),
                external_only.as_mut_ptr(),
                &mut written,
            )
        };
        if ok == 0 {
            return false;
        }
        let written = (written.max(0) as usize).min(modifiers.len());
        (0..written).any(|index| modifiers[index] == modifier && external_only[index] == 0)
    }

    /// True when `fence_fd` can return a sync_file; otherwise the caller waits
    /// with `glFinish`.
    pub(crate) fn has_native_fence(&self) -> bool {
        self.fence.is_some()
    }

    /// Wrap one dmabuf plane as an EGL image. The driver duplicates the
    /// descriptor, so `fd` stays owned by the caller.
    pub(crate) fn import(
        &self,
        fd: std::os::fd::RawFd,
        width: u32,
        height: u32,
        stride: u32,
        offset: u32,
        fourcc: u32,
        modifier: u64,
    ) -> Result<EglImageKhr, String> {
        let mut attributes = vec![
            EGL_WIDTH,
            width as i32,
            EGL_HEIGHT,
            height as i32,
            EGL_LINUX_DRM_FOURCC_EXT,
            fourcc as i32,
            EGL_DMA_BUF_PLANE0_FD_EXT,
            fd,
            EGL_DMA_BUF_PLANE0_OFFSET_EXT,
            offset as i32,
            EGL_DMA_BUF_PLANE0_PITCH_EXT,
            stride as i32,
        ];
        if self.modifiers {
            attributes.extend_from_slice(&[
                EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT,
                (modifier & 0xFFFF_FFFF) as i32,
                EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT,
                (modifier >> 32) as i32,
            ]);
        } else if modifier != 0 {
            return Err("the display cannot import a dmabuf with a modifier".to_owned());
        }
        attributes.extend_from_slice(&[EGL_IMAGE_PRESERVED_KHR, 1, EGL_NONE]);
        // SAFETY: `attributes` is a NONE-terminated list; the display is valid.
        let image = unsafe {
            (self.create_image)(
                self.display,
                std::ptr::null_mut(),
                EGL_LINUX_DMA_BUF_EXT,
                std::ptr::null_mut(),
                attributes.as_ptr(),
            )
        };
        if image.is_null() {
            Err("eglCreateImageKHR rejected the dmabuf".to_owned())
        } else {
            Ok(image)
        }
    }

    pub(crate) fn destroy(&self, image: EglImageKhr) {
        // SAFETY: `image` came from `import` on this display.
        unsafe { (self.destroy_image)(self.display, image) };
    }

    /// Make the bound GL texture (target `GL_TEXTURE_2D`) a view of `image`.
    pub(crate) fn bind_to_texture(&self, image: EglImageKhr) {
        // SAFETY: a context is current and a texture is bound (caller contract).
        unsafe { (self.image_target_texture)(0x0DE1, image) };
    }

    /// A sync_file that signals when everything submitted so far finished, or
    /// `None` when the display has no native fences. `flush` must call
    /// `glFlush`: the fence only becomes real after the commands are flushed.
    pub(crate) fn fence_fd(&self, flush: impl FnOnce()) -> Option<std::os::fd::OwnedFd> {
        use std::os::fd::FromRawFd;
        let fence = self.fence.as_ref()?;
        let attributes = [EGL_SYNC_NATIVE_FENCE_FD_ANDROID, EGL_NO_NATIVE_FENCE_FD_ANDROID, EGL_NONE];
        // SAFETY: the display is valid and a context is current.
        let sync = unsafe { (fence.create_sync)(self.display, EGL_SYNC_NATIVE_FENCE_ANDROID, attributes.as_ptr()) };
        if sync.is_null() {
            return None;
        }
        flush();
        // SAFETY: `sync` was just created on this display.
        let fd = unsafe { (fence.dup_fence_fd)(self.display, sync) };
        unsafe { (fence.destroy_sync)(self.display, sync) };
        // SAFETY: the driver returned a new descriptor that we now own.
        (fd >= 0).then(|| unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
    }
}
