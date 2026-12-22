//! Per-context WebGL state and the registry that maps a script context object
//! to it. The state holds only Rust data (no V8 handles), so it is safe to keep
//! in a thread-local that can outlive the isolate at thread exit.

use std::{cell::RefCell, collections::HashMap, collections::HashSet, rc::Rc};

use aries_webgl::GlContext;

/// Private slot on the context (and extension) objects holding the state id.
pub(super) const CTX_SLOT: &str = "__ariesWebGlId";
/// Private slot on a canvas that owns a WebGL context.
pub(super) const CANVAS_GL_SLOT: &str = "__ariesCanvasGlId";
/// Private slots on WebGL object handles.
pub(super) const NAME_SLOT: &str = "__ariesGlName";
pub(super) const KIND_SLOT: &str = "__ariesGlKind";
pub(super) const OWNER_SLOT: &str = "__ariesGlOwner";
pub(super) const PROGRAM_SLOT: &str = "__ariesGlProgram";
/// Private slot on the context holding the "kind:name" -> handle object table
/// (so `getParameter` can return the same object the page created).
pub(super) const OBJECTS_SLOT: &str = "__ariesGlObjects";

/// Contexts alive at once. Browsers cap this too; the oldest context is lost
/// when a page creates more.
const MAX_CONTEXTS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    Buffer = 0,
    Framebuffer,
    Renderbuffer,
    Texture,
    Program,
    Shader,
    VertexArray,
    Query,
    Sampler,
    TransformFeedback,
    Sync,
    UniformLocation,
}

impl Kind {
    /// WebIDL interface the handle object is an instance of.
    pub(super) fn interface(self) -> &'static str {
        match self {
            Kind::Buffer => "WebGLBuffer",
            Kind::Framebuffer => "WebGLFramebuffer",
            Kind::Renderbuffer => "WebGLRenderbuffer",
            Kind::Texture => "WebGLTexture",
            Kind::Program => "WebGLProgram",
            Kind::Shader => "WebGLShader",
            Kind::VertexArray => "WebGLVertexArrayObject",
            Kind::Query => "WebGLQuery",
            Kind::Sampler => "WebGLSampler",
            Kind::TransformFeedback => "WebGLTransformFeedback",
            Kind::Sync => "WebGLSync",
            Kind::UniformLocation => "WebGLUniformLocation",
        }
    }
}

pub(super) struct WebGlState {
    pub(super) ctx: GlContext,
    pub(super) id: u32,
    pub(super) lost: bool,
    /// First error raised by the binding since the last `getError`.
    pub(super) error: u32,
    pub(super) shader_sources: HashMap<u32, String>,
    /// Sync object id (the JS handle's name) -> GLsync pointer value.
    pub(super) syncs: HashMap<u32, usize>,
    pub(super) next_sync: u32,
    /// Framebuffer names the page bound (0 = the canvas drawing buffer).
    pub(super) draw_fb: u32,
    pub(super) read_fb: u32,
    pub(super) unpack_flip_y: bool,
    pub(super) unpack_premultiply: bool,
    pub(super) unpack_alignment: i32,
    pub(super) unpack_row_length: i32,
    pub(super) unpack_image_height: i32,
    pub(super) unpack_skip_pixels: i32,
    pub(super) unpack_skip_rows: i32,
    pub(super) unpack_skip_images: i32,
    pub(super) drawing_buffer_color_space: String,
    pub(super) unpack_color_space: String,
    pub(super) gl_extensions: HashSet<String>,
    /// The canvas backing store is older than the newest frame the host took;
    /// `toDataURL` after compositing re-reads that frame from the GPU.
    pub(super) backing_stale: bool,
    /// The host was told the canvas changed and has not pulled a frame yet.
    pub(super) notified: bool,
    pub(super) webgl2: bool,
}

impl WebGlState {
    pub(super) fn new(ctx: GlContext, id: u32, webgl2: bool) -> Self {
        let gl_extensions = collect_extensions(&ctx);
        Self {
            ctx,
            id,
            lost: false,
            error: 0,
            shader_sources: HashMap::new(),
            syncs: HashMap::new(),
            next_sync: 1,
            draw_fb: 0,
            read_fb: 0,
            unpack_flip_y: false,
            unpack_premultiply: false,
            unpack_alignment: 4,
            unpack_row_length: 0,
            unpack_image_height: 0,
            unpack_skip_pixels: 0,
            unpack_skip_rows: 0,
            unpack_skip_images: 0,
            drawing_buffer_color_space: "srgb".to_owned(),
            unpack_color_space: "srgb".to_owned(),
            gl_extensions,
            backing_stale: false,
            notified: false,
            webgl2,
        }
    }

    pub(super) fn has_gl_extension(&self, name: &str) -> bool {
        self.gl_extensions.contains(name)
    }

    pub(super) fn set_error(&mut self, code: u32) {
        if self.error == 0 {
            self.error = code;
        }
    }

    /// Pull a new frame out of the GL drawing buffer, remembering it.
    /// Returns `(width, height, rgba)` only when the page drew since the
    /// last pull.
    pub(super) fn take_new_frame(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        if self.lost || !self.ctx.has_unread_frame() {
            return None;
        }
        self.ctx.make_current();
        let frame = self.ctx.read_frame()?;
        let size = self.ctx.size();
        self.notified = false;
        // The canvas backing store is refreshed later from the GPU
        // (`GlContext::read_last_frame`), not from a copy kept here.
        self.backing_stale = true;
        Some((size.width, size.height, frame))
    }
}

fn collect_extensions(ctx: &GlContext) -> HashSet<String> {
    use aries_webgl::gl;
    let mut count = 0;
    // SAFETY: the context is current (it was just created) and `count` is a
    // live local.
    unsafe { (ctx.gl.GetIntegerv)(gl::NUM_EXTENSIONS, &mut count) };
    let mut names = HashSet::new();
    for index in 0..count.max(0) as u32 {
        // SAFETY: index < GL_NUM_EXTENSIONS; GL returns a static C string.
        let pointer = unsafe { (ctx.gl.GetStringi)(gl::EXTENSIONS, index) };
        if pointer.is_null() {
            continue;
        }
        // SAFETY: GL strings are NUL-terminated.
        let name = unsafe { std::ffi::CStr::from_ptr(pointer.cast()) };
        names.insert(name.to_string_lossy().into_owned());
    }
    names
}

pub(super) type Shared = Rc<RefCell<WebGlState>>;

thread_local! {
    static REGISTRY: RefCell<Vec<(u32, Shared)>> = const { RefCell::new(Vec::new()) };
    static NEXT_ID: std::cell::Cell<u32> = const { std::cell::Cell::new(1) };
}

/// Register a new state, evicting (losing) the oldest when over the cap.
pub(super) fn register(build: impl FnOnce(u32) -> WebGlState) -> (u32, Shared) {
    let id = NEXT_ID.with(|next| {
        let id = next.get();
        next.set(id.wrapping_add(1).max(1));
        id
    });
    let shared = Rc::new(RefCell::new(build(id)));
    REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        while registry.len() >= MAX_CONTEXTS {
            let (_, oldest) = registry.remove(0);
            if let Ok(mut state) = oldest.try_borrow_mut() {
                state.lost = true;
            }
        }
        registry.push((id, shared.clone()));
    });
    (id, shared)
}

pub(super) fn lookup(id: u32) -> Option<Shared> {
    REGISTRY.with(|registry| {
        registry
            .borrow()
            .iter()
            .find(|(candidate, _)| *candidate == id)
            .map(|(_, shared)| shared.clone())
    })
}
