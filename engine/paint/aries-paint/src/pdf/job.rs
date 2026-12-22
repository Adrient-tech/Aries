//! What the print dialog asks of one print: extra output beyond the PDF bytes.

use std::sync::{Arc, Mutex};

use super::PrintPreview;

/// Where the engine leaves the preview of a print. The requester keeps a
/// clone and reads it after the print's reply arrives.
#[derive(Clone, Default)]
pub struct PreviewSink(Arc<Mutex<Option<PrintPreview>>>);

impl PreviewSink {
    pub fn put(&self, preview: PrintPreview) {
        *self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(preview);
    }

    pub fn take(&self) -> Option<PrintPreview> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

impl std::fmt::Debug for PreviewSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreviewSink")
    }
}

impl PartialEq for PreviewSink {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// A print started from the browser's print dialog (not from automation).
/// The page gets `beforeprint` and `afterprint`, and the output can carry a
/// header and footer, an outline and a preview.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PrintJob {
    pub header_footer: bool,
    pub outline: bool,
    /// Width in pixels of each page thumbnail; 0 makes no preview.
    pub thumb_width: u32,
    pub max_thumbs: usize,
    /// Only the preview is wanted: no PDF bytes are made.
    pub preview_only: bool,
    pub sink: PreviewSink,
}
