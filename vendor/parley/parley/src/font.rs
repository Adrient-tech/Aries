// Copyright 2021 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use fontique::Collection;

use fontique::SourceCache;

/// A font database/cache (wrapper around a Fontique [`Collection`] and [`SourceCache`]).
///
/// This type is designed to be a global resource with only one per-application (or per-thread).
#[derive(Default, Clone)]
pub struct FontContext {
    pub collection: Collection,
    pub source_cache: SourceCache,
    /// Font size multiplier per font blob id (CSS `size-adjust` of a web font
    /// face). A run shaped with such a font uses the scaled size for glyphs,
    /// advances and metrics; fallback fonts in the same text keep the style's
    /// size. Set with [`FontContext::set_font_size_scale`].
    pub font_size_scales: alloc::collections::BTreeMap<u64, f32>,
}

impl FontContext {
    /// Create a new `FontContext`, discovering system fonts if available.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets (or with `1.0`, clears) the size multiplier of the font blob `blob_id`.
    pub fn set_font_size_scale(&mut self, blob_id: u64, scale: f32) {
        if scale.is_finite() && scale > 0.0 && (scale - 1.0).abs() > 1e-4 {
            self.font_size_scales.insert(blob_id, scale);
        } else {
            self.font_size_scales.remove(&blob_id);
        }
    }
}
