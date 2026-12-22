//! Printing: the settings of the print dialog, running one print in the
//! engine, and handing a PDF to a system printer (CUPS).

use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

/// Paper sizes the dialog offers, in points (portrait).
pub const PAPERS: [(&str, f64, f64); 5] = [
    ("A4", 595.276, 841.89),
    ("Letter", 612.0, 792.0),
    ("Legal", 612.0, 1008.0),
    ("A3", 841.89, 1190.551),
    ("A5", 419.528, 595.276),
];

/// How much margin the page keeps around the content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Margins {
    Default,
    None,
    Minimum,
    Custom,
}

impl Margins {
    pub const ALL: [Margins; 4] = [Self::Default, Self::None, Self::Minimum, Self::Custom];

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::None => "None",
            Self::Minimum => "Minimum",
            Self::Custom => "Custom",
        }
    }
}

/// Everything the dialog chooses. All lengths are points (72 per inch).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrintSettings {
    /// Index into [`PAPERS`].
    pub paper: usize,
    pub landscape: bool,
    pub margins: Margins,
    /// Margin in millimetres for [`Margins::Custom`].
    pub custom_margin_mm: f64,
    /// Percent, 10..=200.
    pub scale_percent: u32,
    pub background: bool,
    pub header_footer: bool,
    /// Pages to print, one-based and inclusive; `None` prints all.
    pub range: Option<(usize, usize)>,
    pub copies: u32,
    /// Name of a CUPS printer, or `None` for Save as PDF.
    pub printer: Option<String>,
    pub two_sided: bool,
    /// Let `@page { size }` of the page choose the paper.
    pub prefer_css_page_size: bool,
}

impl Default for PrintSettings {
    fn default() -> Self {
        Self {
            paper: 0,
            landscape: false,
            margins: Margins::Default,
            custom_margin_mm: 10.0,
            scale_percent: 100,
            background: false,
            header_footer: true,
            range: None,
            copies: 1,
            printer: None,
            two_sided: false,
            prefer_css_page_size: true,
        }
    }
}

impl PrintSettings {
    pub fn paper_name(&self) -> &'static str {
        PAPERS[self.paper.min(PAPERS.len() - 1)].0
    }

    /// Paper size in points as printed (landscape swaps the sides).
    pub fn paper_points(&self) -> (f64, f64) {
        let (_, width, height) = PAPERS[self.paper.min(PAPERS.len() - 1)];
        if self.landscape { (height, width) } else { (width, height) }
    }

    /// Top, right, bottom, left margins in points. Headers and footers need
    /// room, so they keep at least the header margin on top and bottom.
    pub fn margin_points(&self) -> [f64; 4] {
        const MM: f64 = 72.0 / 25.4;
        let base = match self.margins {
            Margins::Default => 36.0,
            Margins::None => 0.0,
            Margins::Minimum => 5.0 * MM,
            Margins::Custom => self.custom_margin_mm.clamp(0.0, 50.0) * MM,
        };
        let vertical = if self.header_footer {
            base.max(aries_paint::pdf::HEADER_FOOTER_MIN_MARGIN + 12.0)
        } else {
            base
        };
        [vertical, base, vertical, base]
    }

    pub fn scale(&self) -> f64 {
        f64::from(self.scale_percent.clamp(10, 200)) / 100.0
    }

    pub fn pdf_options(&self) -> aries_paint::pdf::PdfOptions {
        let (width, height) = self.paper_points();
        let [top, right, bottom, left] = self.margin_points();
        aries_paint::pdf::PdfOptions {
            width,
            height,
            margin_top: top,
            margin_bottom: bottom,
            margin_left: left,
            margin_right: right,
            scale: self.scale(),
            page_ranges: self
                .range
                .map(|(from, to)| vec![from.saturating_sub(1)..=to.max(from).saturating_sub(1)])
                .unwrap_or_default(),
        }
    }
}

/// One page thumbnail: RGBA pixels.
#[derive(Clone, Debug)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The result of one print in the engine.
#[derive(Clone, Debug, Default)]
pub struct PrintOutput {
    /// The document; `None` for a preview-only print.
    pub pdf: Option<Vec<u8>>,
    pub pages: usize,
    pub thumbs: Vec<Thumbnail>,
}

/// What a print asks the engine for besides the settings.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct PrintMode {
    /// Make page thumbnails of this width (0: none).
    pub thumb_width: u32,
    pub max_thumbs: usize,
    /// Make no PDF.
    pub preview_only: bool,
}

/// A print request as sent to a renderer process.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PrintRequest {
    pub settings: PrintSettings,
    pub mode: PrintMode,
}

/// Packs a thumbnail for the renderer wire: width and height (little endian
/// `u32`), then the pixels.
pub fn pack_thumbnail(thumb: &Thumbnail) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(8 + thumb.rgba.len());
    bytes.extend_from_slice(&thumb.width.to_le_bytes());
    bytes.extend_from_slice(&thumb.height.to_le_bytes());
    bytes.extend_from_slice(&thumb.rgba);
    bytes
}

/// Reads a thumbnail packed by [`pack_thumbnail`]; `None` when it is malformed.
pub fn unpack_thumbnail(bytes: &[u8]) -> Option<Thumbnail> {
    let width = u32::from_le_bytes(bytes.get(0..4)?.try_into().ok()?);
    let height = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?);
    let rgba = bytes.get(8..)?.to_vec();
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    (width > 0 && height > 0 && rgba.len() == expected).then_some(Thumbnail { width, height, rgba })
}

/// Prints the page of `page` with `request` (in this process).
pub async fn run_print(page: &mut aries_core::page::Page, request: PrintRequest) -> Result<PrintOutput, String> {
    use aries_core::page::{RendererPrintToPdfReply, RendererPrintToPdfRequest};
    let sink = aries_paint::pdf::PreviewSink::default();
    let job = aries_paint::pdf::PrintJob {
        header_footer: request.settings.header_footer,
        outline: true,
        thumb_width: request.mode.thumb_width,
        max_thumbs: request.mode.max_thumbs,
        preview_only: request.mode.preview_only,
        sink: sink.clone(),
    };
    let pending = page
        .start_print_to_pdf(RendererPrintToPdfRequest {
            options: request.settings.pdf_options(),
            print_background: request.settings.background,
            prefer_css_page_size: request.settings.prefer_css_page_size,
            job: Some(job),
        })
        .map_err(|error| format!("{error:#}"))?;
    let completion = pending.wait().await.map_err(|error| format!("{error:#}"))?;
    let bytes = match page.finish_print_to_pdf(completion).map_err(|error| format!("{error:#}"))? {
        RendererPrintToPdfReply::Printed(bytes) => bytes,
        RendererPrintToPdfReply::Failed(message) => return Err(message),
        RendererPrintToPdfReply::LayoutDisabled => return Err("layout is turned off".to_owned()),
        RendererPrintToPdfReply::NoDocument => return Err("there is no page to print".to_owned()),
    };
    let preview = sink.take().unwrap_or_default();
    Ok(PrintOutput {
        pdf: (!request.mode.preview_only).then_some(bytes),
        pages: preview.page_count,
        thumbs: preview
            .pages
            .into_iter()
            .map(|page| Thumbnail { width: page.width, height: page.height, rgba: page.rgba })
            .collect(),
    })
}

// ---- system printers (CUPS) ---------------------------------------------------

/// The printers CUPS knows, and the default one's name. Empty when CUPS is
/// not installed or has no printer.
pub fn list_printers() -> (Vec<String>, Option<String>) {
    let names = Command::new("lpstat")
        .arg("-e")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let default = Command::new("lpstat")
        .arg("-d")
        .output()
        .ok()
        .and_then(|output| {
            String::from_utf8_lossy(&output.stdout)
                .rsplit(':')
                .next()
                .map(|name| name.trim().to_owned())
        })
        .filter(|name| !name.is_empty() && names.contains(name));
    (names, default)
}

/// Sends the PDF at `path` to the CUPS printer `printer`. Page ranges were
/// already applied when the PDF was made, so every page of the file prints.
pub fn send_to_printer(printer: &str, path: &Path, settings: &PrintSettings, title: &str) -> Result<(), String> {
    // A name that starts with "-" would read as an option.
    if printer.is_empty() || printer.starts_with('-') {
        return Err("choose a printer".to_owned());
    }
    let mut command = Command::new("lp");
    command
        .arg("-d")
        .arg(printer)
        .arg("-n")
        .arg(settings.copies.clamp(1, 999).to_string())
        .arg("-t")
        .arg(title.chars().take(80).collect::<String>())
        .arg("-o")
        .arg(format!("media={}", settings.paper_name()))
        .arg("-o")
        .arg(if settings.two_sided {
            if settings.landscape { "sides=two-sided-short-edge" } else { "sides=two-sided-long-edge" }
        } else {
            "sides=one-sided"
        })
        .arg("--")
        .arg(path);
    let output = command.output().map_err(|error| format!("could not run lp: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}
