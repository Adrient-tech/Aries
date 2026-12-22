//! Page thumbnails for the print preview: the same page breaks, margins and
//! scale as the PDF, drawn small.

use aries_layout::{PaintSnapshot, PrintBreaks};

use super::{PdfError, PdfOptions, PdfPages};

/// One thumbnail: straight-alpha RGBA, opaque (the paper is white).
#[derive(Clone, Debug, PartialEq)]
pub struct PreviewPage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// How many pages the document prints, and the first thumbnails.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PrintPreview {
    pub page_count: usize,
    pub pages: Vec<PreviewPage>,
}

fn scale_and_pages(
    snapshot: &PaintSnapshot,
    options: &PdfOptions,
    breaks: &PrintBreaks,
    points_per_pixel: f64,
) -> Result<(f64, PdfPages), PdfError> {
    options.validate()?;
    let width = f64::from(snapshot.surface.css_width);
    let height = f64::from(snapshot.surface.css_height);
    if !points_per_pixel.is_finite()
        || points_per_pixel <= 0.0
        || [width, height].iter().any(|value| !value.is_finite() || *value <= 0.0)
    {
        return Err(PdfError::InvalidParameters);
    }
    let (printable_width, printable_height) = options.printable_size();
    let scale = points_per_pixel.min(printable_width / width);
    let pages = PdfPages::paginated(height, printable_height / scale, breaks)?;
    Ok((scale, pages))
}

/// The number of pages the print produces, without drawing anything.
pub fn print_page_count(
    snapshot: &PaintSnapshot,
    options: &PdfOptions,
    breaks: &PrintBreaks,
    points_per_pixel: f64,
) -> Result<usize, PdfError> {
    Ok(scale_and_pages(snapshot, options, breaks, points_per_pixel)?
        .1
        .len())
}

/// Page count and thumbnails of the first `max_pages` pages, each
/// `thumb_width` pixels wide. When the document is too large to draw at once
/// the thumbnails are left out and only the count is returned.
pub fn print_preview(
    snapshot: &PaintSnapshot,
    options: &PdfOptions,
    breaks: &PrintBreaks,
    points_per_pixel: f64,
    thumb_width: u32,
    max_pages: usize,
) -> Result<PrintPreview, PdfError> {
    let (scale, pages) = scale_and_pages(snapshot, options, breaks, points_per_pixel)?;
    let page_count = pages.len();
    let Ok(image) = crate::raster_snapshot(snapshot) else {
        return Ok(PrintPreview {
            page_count,
            pages: Vec::new(),
        });
    };
    let thumb_width = thumb_width.clamp(16, 1024);
    let thumb_height = ((f64::from(thumb_width) * options.height / options.width).round() as u32).max(16);
    let device = f64::from(image.width) / f64::from(snapshot.surface.css_width).max(1.0);
    let mut out = Vec::new();
    for index in 0..page_count.min(max_pages) {
        let band = pages.band(index);
        let header = pages.repeated_header(index);
        let shift = header
            .as_ref()
            .map_or(0.0, |header| (header.end - header.start) * scale);
        let mut rgba = vec![255u8; (thumb_width * thumb_height * 4) as usize];
        let to_page_x = options.width / f64::from(thumb_width);
        let to_page_y = options.height / f64::from(thumb_height);
        // Each thumbnail pixel averages 3 x 3 samples of the document.
        const SAMPLES: u32 = 3;
        let content_height = (band.end - band.start) * scale;
        for ty in 0..thumb_height {
            for tx in 0..thumb_width {
                let mut sum = [0u32; 3];
                for sy in 0..SAMPLES {
                    for sx in 0..SAMPLES {
                        let px = (f64::from(tx) + (f64::from(sx) + 0.5) / f64::from(SAMPLES)) * to_page_x;
                        let py = (f64::from(ty) + (f64::from(sy) + 0.5) / f64::from(SAMPLES)) * to_page_y;
                        let mut white = [255u32; 3];
                        let inside_x = px >= options.margin_left && px < options.width - options.margin_right;
                        let source_y = if !inside_x {
                            None
                        } else if let Some(header) = header
                            .as_ref()
                            .filter(|_| py >= options.margin_top && py < options.margin_top + shift)
                        {
                            Some(header.start + (py - options.margin_top) / scale)
                        } else if py >= options.margin_top + shift
                            && py < options.margin_top + shift + content_height
                        {
                            Some(band.start + (py - options.margin_top - shift) / scale)
                        } else {
                            None
                        };
                        if let Some(source_y) = source_y {
                            let x = (((px - options.margin_left) / scale) * device) as i64;
                            let y = (source_y * device) as i64;
                            if x >= 0 && y >= 0 && x < i64::from(image.width) && y < i64::from(image.height) {
                                let from = ((y as usize) * image.width as usize + x as usize) * 4;
                                let alpha = u32::from(image.rgba[from + 3]);
                                for channel in 0..3 {
                                    let value = u32::from(image.rgba[from + channel]);
                                    white[channel] = (value * alpha + 255 * (255 - alpha)) / 255;
                                }
                            }
                        }
                        for channel in 0..3 {
                            sum[channel] += white[channel];
                        }
                    }
                }
                let to = ((ty * thumb_width + tx) * 4) as usize;
                for channel in 0..3 {
                    rgba[to + channel] = (sum[channel] / (SAMPLES * SAMPLES)) as u8;
                }
            }
        }
        out.push(PreviewPage {
            width: thumb_width,
            height: thumb_height,
            rgba,
        });
    }
    Ok(PrintPreview {
        page_count,
        pages: out,
    })
}
