//! Native FontFace loading shared by CSS resources and JS wrappers.
//!
//! This layer owns source fallback, decoded bytes and registration. It does not
//! own V8 handles, promises, network tasks or document lifetimes: callers retain
//! the existing resource owner's request identity and publish changes to JS.

use std::{cell::RefCell, rc::Rc, sync::Arc, time::Instant};

use aries_css_parse::CssFontSource;
use aries_layout::{
    DocumentLayoutServices, FontFaceData, WebFontFace, WebFontRegistration,
    WebFontRegistrationError, WebFontRegistrationOutcome, WebFontRegistrationScope,
};

pub(crate) mod demand;
pub(crate) mod usage;

pub(crate) type FontFaceLoad = Rc<RefCell<FontFaceResource>>;
pub(crate) type FontSourceLoad = Rc<RefCell<FontSourceResource>>;

pub(crate) fn script_font_descriptor(
    family: &str,
    weight: &str,
    stretch: &str,
    style: &str,
    unicode_range: &str,
    display: &str,
    metrics: [&str; 4],
) -> WebFontFace {
    WebFontFace::new(aries_css_parse::unquote_css_string(family))
        .with_css_descriptors(weight, stretch, style)
        .with_unicode_ranges(
            crate::css_resource_urls::parse_font_unicode_ranges(unicode_range).unwrap_or_default(),
        )
        .with_display(aries_layout::WebFontDisplay::parse(display).unwrap_or_default())
        // size-adjust, ascent-override, descent-override, line-gap-override
        .with_metric_descriptors(metrics[0], metrics[1], metrics[2], metrics[3])
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FontFaceStatus {
    Unloaded,
    Loading,
    Loaded,
    Error,
}

impl FontFaceStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Unloaded => "unloaded",
            Self::Loading => "loading",
            Self::Loaded => "loaded",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FontFaceError {
    pub(crate) name: &'static str,
    pub(crate) message: &'static str,
}

#[derive(Debug)]
enum LoadState {
    Unloaded,
    Loading,
    Loaded(FontFaceData),
    Error(FontFaceError),
}

#[derive(Debug)]
pub(crate) struct FontSourceResource {
    source_key: Option<String>,
    sources: std::vec::IntoIter<CssFontSource>,
    state: LoadState,
}

impl FontSourceResource {
    pub(crate) fn new(sources: Vec<CssFontSource>, source_key: Option<String>) -> FontSourceLoad {
        Rc::new(RefCell::new(Self {
            sources: sources.into_iter(),
            source_key,
            state: LoadState::Unloaded,
        }))
    }
}

/// One independent FontFace declaration. The source operation and immutable
/// font data may be shared; descriptors, activation and registration identity
/// belong to this face. Document membership is supplied at registration time.
#[derive(Debug)]
pub(crate) struct FontFaceResource {
    slot: String,
    descriptor: Arc<WebFontFace>,
    source: FontSourceLoad,
    activated: bool,
    started: bool,
    /// When this face started its request, and when the bytes arrived.
    /// `font-display` uses the difference to decide whether a late font may
    /// still replace the fallback (`fallback`, `optional`).
    begin_at: Option<Instant>,
    ready_at: Option<Instant>,
}

impl FontFaceResource {
    pub(crate) fn new(
        slot: String,
        descriptor: WebFontFace,
        sources: Vec<CssFontSource>,
    ) -> FontFaceLoad {
        Self::with_source(
            slot,
            Arc::new(descriptor),
            FontSourceResource::new(sources, None),
        )
    }

    pub(crate) fn with_source(
        slot: String,
        descriptor: Arc<WebFontFace>,
        source: FontSourceLoad,
    ) -> FontFaceLoad {
        Rc::new(RefCell::new(Self {
            slot,
            descriptor,
            source,
            activated: false,
            started: false,
            begin_at: None,
            ready_at: None,
        }))
    }

    pub(crate) fn slot(&self) -> &str {
        &self.slot
    }

    pub(crate) fn set_descriptor(&mut self, descriptor: WebFontFace) {
        if self.descriptor().as_ref() != &descriptor {
            self.descriptor = Arc::new(descriptor);
        }
    }

    pub(crate) fn descriptor(&self) -> &Arc<WebFontFace> {
        &self.descriptor
    }

    pub(crate) fn shares_source(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.source, &other.source)
    }

    pub(crate) fn status(&self) -> FontFaceStatus {
        if !self.activated {
            return FontFaceStatus::Unloaded;
        }
        match self.source.borrow().state {
            LoadState::Unloaded => FontFaceStatus::Unloaded,
            LoadState::Loading => FontFaceStatus::Loading,
            LoadState::Loaded(_) => FontFaceStatus::Loaded,
            LoadState::Error(_) => FontFaceStatus::Error,
        }
    }

    pub(crate) fn error(&self) -> Option<FontFaceError> {
        if !self.activated {
            return None;
        }
        match self.source.borrow().state {
            LoadState::Error(error) => Some(error),
            _ => None,
        }
    }

    pub(crate) fn was_started(&self) -> bool {
        self.started
    }

    pub(crate) fn font_data(&self) -> Option<FontFaceData> {
        if !self.activated {
            return None;
        }
        match &self.source.borrow().state {
            LoadState::Loaded(data) => Some(data.clone()),
            _ => None,
        }
    }

    pub(crate) fn fail(&mut self, name: &'static str, message: &'static str) {
        self.activated = true;
        self.source.borrow_mut().state = LoadState::Error(FontFaceError { name, message });
    }

    pub(crate) fn initialize_binary(&mut self, bytes: &[u8]) {
        match FontFaceData::from_bytes(bytes) {
            Ok(data) => {
                self.activated = true;
                self.source.borrow_mut().state = LoadState::Loaded(data);
            }
            Err(_) => self.fail("SyntaxError", "Invalid font data in ArrayBuffer."),
        }
    }

    /// Only one consumer may initiate loading, even when CSS and JS both ask.
    pub(crate) fn begin(&mut self) -> bool {
        if self.status() != FontFaceStatus::Unloaded {
            return false;
        }
        self.activated = true;
        self.started = true;
        self.begin_at = Some(Instant::now());
        let mut source = self.source.borrow_mut();
        if matches!(source.state, LoadState::Unloaded) {
            source.state = LoadState::Loading;
            true
        } else {
            false
        }
    }

    /// Advance after starting or after a failed URL. Local lookup and source
    /// exhaustion are terminal here; only actual URL requests leave this layer.
    pub(crate) fn next_url(&mut self, services: &mut DocumentLayoutServices) -> Option<String> {
        if self.status() != FontFaceStatus::Loading {
            return None;
        }
        let mut resource = self.source.borrow_mut();
        let FontSourceResource { sources, state, .. } = &mut *resource;
        for source in sources.by_ref() {
            match source {
                CssFontSource::Local(name) => {
                    if let Some(data) = services.local_font_source(&name) {
                        *state = LoadState::Loaded(data);
                        return None;
                    }
                }
                CssFontSource::Url(url) => return Some(url),
            }
        }
        *state = LoadState::Error(FontFaceError {
            name: "NetworkError",
            message: "A network error occurred while loading the font.",
        });
        None
    }

    /// A bad response leaves the resource loading so its source list can fall
    /// back. Stale/canceled document requests must be rejected by the owner
    /// before this method is called.
    pub(crate) fn accept_response(
        &mut self,
        bytes: Option<&[u8]>,
    ) -> Result<(), WebFontRegistrationError> {
        if let Some(bytes) = bytes {
            self.source.borrow_mut().state = LoadState::Loaded(FontFaceData::from_bytes(bytes)?);
            self.ready_at = Some(Instant::now());
        }
        Ok(())
    }

    /// While this face is loading inside its `font-display` block period:
    /// its family and the instant the period ends. Text that wants the family
    /// stays invisible until then (or until the font registers).
    pub(crate) fn block_period(&self) -> Option<(String, Instant)> {
        if self.status() != FontFaceStatus::Loading {
            return None;
        }
        let period = self.descriptor.display().block_period();
        if period.is_zero() {
            return None;
        }
        let until = self.begin_at? + period;
        (Instant::now() < until).then(|| (self.descriptor.family_name().to_owned(), until))
    }

    /// Request start to bytes ready. Cached, local and script-provided data
    /// have no measured request, so they count as immediate.
    fn load_time(&self) -> std::time::Duration {
        match (self.begin_at, self.ready_at) {
            (Some(begin), Some(ready)) => ready.saturating_duration_since(begin),
            _ => std::time::Duration::ZERO,
        }
    }

    pub(crate) fn register(
        &self,
        services: &mut DocumentLayoutServices,
        scope: WebFontRegistrationScope,
    ) -> Result<Option<WebFontRegistrationOutcome>, WebFontRegistrationError> {
        if !self.activated {
            return Ok(None);
        }
        let source = self.source.borrow();
        let LoadState::Loaded(data) = &source.state else {
            return Ok(None);
        };
        // `font-display: fallback | optional`: a font that missed its swap
        // period is not used by this document. The request still succeeded,
        // so report an unchanged registration, not a failure.
        if !self.descriptor.display().is_usable_after(self.load_time()) {
            tracing::debug!(
                family = self.descriptor.family_name(),
                "late web font kept out of this document by font-display"
            );
            return Ok(Some(WebFontRegistrationOutcome::Unchanged));
        }
        let registration = WebFontRegistration::from_font_data(
            self.slot.clone(),
            self.descriptor.as_ref().clone(),
            data.clone(),
        )
        .with_scope(scope)
        .with_source_key(source.source_key.clone());
        services.register_web_font(registration).map(Some)
    }
}
