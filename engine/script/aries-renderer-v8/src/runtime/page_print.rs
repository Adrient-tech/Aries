//! Native PDF requests, replies and isolated print-layout lifecycle.

use super::PageVm;
use crate::style_engine::AriesStyleStyleEnvironment;
use aries_layout::{LayoutFlushReason, LayoutPassRequest, LayoutViewport, PaintCaptureRequest};
use aries_page_types::LayoutPolicy;
use style::{
    properties::ComputedValues,
    values::computed::{Length, Margin, PageSize, PageSizeOrientation},
};

pub use aries_paint::pdf::PdfOptions as RendererPdfOptions;

const POINTS_PER_CSS_PIXEL: f64 = 72.0 / 96.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RendererPrintToPdfRequest {
    pub options: RendererPdfOptions,
    pub print_background: bool,
    pub prefer_css_page_size: bool,
    /// Set by the browser's print dialog; `None` for automation and the CLI.
    pub job: Option<aries_paint::pdf::PrintJob>,
}

const BEFORE_PRINT_SCRIPT: &str = "(function(){try{window.dispatchEvent(new Event('beforeprint'));}catch(e){}return true;})()";
const AFTER_PRINT_SCRIPT: &str = "(function(){try{if(window.__ariesPrintRestore){window.__ariesPrintRestore();}}catch(e){}try{window.dispatchEvent(new Event('afterprint'));}catch(e){}return true;})()";
/// Reads the facts a printed document shows: title, address, date and headings.
const PRINT_FACTS_SCRIPT: &str = "(function(){var h=[];document.querySelectorAll('h1,h2,h3,h4,h5,h6').forEach(function(e){var t=(e.textContent||'').replace(/\\s+/g,' ').trim();if(t){h.push([+e.tagName.charAt(1),t]);}});return JSON.stringify({title:document.title||'',url:String(location.href),date:new Date().toLocaleDateString(),headings:h});})()";
/// Keeps backgrounds only on elements with `print-color-adjust: exact` when
/// background graphics are off. Answers 0 when no element asks for `exact`
/// (nothing is changed then). `__ariesPrintRestore` undoes the change.
const PRINT_COLOR_ADJUST_SCRIPT: &str = "(function(){var all=document.querySelectorAll('*'),i,cs,any=false;function exact(e){cs=getComputedStyle(e);return cs.getPropertyValue('print-color-adjust')==='exact'||cs.getPropertyValue('-webkit-print-color-adjust')==='exact';}for(i=0;i<all.length;i++){if(exact(all[i])){any=true;break;}}if(!any){return 0;}var saved=[];for(i=0;i<all.length;i++){var e=all[i];if(exact(e)){continue;}var s=e.style;saved.push([e,s.getPropertyValue('background-image'),s.getPropertyPriority('background-image'),s.getPropertyValue('background-color'),s.getPropertyPriority('background-color')]);s.setProperty('background-image','none','important');s.setProperty('background-color','transparent','important');}window.__ariesPrintRestore=function(){for(var j=saved.length-1;j>=0;j--){var r=saved[j],st=r[0].style;if(r[1]){st.setProperty('background-image',r[1],r[2]);}else{st.removeProperty('background-image');}if(r[3]){st.setProperty('background-color',r[3],r[4]);}else{st.removeProperty('background-color');}}delete window.__ariesPrintRestore;};return saved.length+1;})()";

#[derive(Default)]
struct PrintFacts {
    title: String,
    url: String,
    date: String,
    headings: Vec<(u8, String)>,
}

fn script_text(value: &serde_json::Value) -> Option<String> {
    value
        .as_str()
        .or_else(|| value.get("value").and_then(serde_json::Value::as_str))
        .map(str::to_owned)
}

fn parse_print_facts(value: &serde_json::Value) -> PrintFacts {
    let Some(parsed) = script_text(value).and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
    else {
        return PrintFacts::default();
    };
    let text = |key: &str| parsed.get(key).and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
    let headings = parsed
        .get("headings")
        .and_then(serde_json::Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|entry| {
                    let level = entry.get(0)?.as_u64()?.clamp(1, 6) as u8;
                    Some((level, entry.get(1)?.as_str()?.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default();
    PrintFacts {
        title: text("title"),
        url: text("url"),
        date: text("date"),
        headings,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RendererPrintToPdfReply {
    Printed(Vec<u8>),
    Failed(String),
    LayoutDisabled,
    NoDocument,
}

impl PageVm {
    pub(super) fn print_style_environment_override(&self) -> Option<AriesStyleStyleEnvironment> {
        let media = &self.document_settings.emulated_media;
        if media.media.is_some() {
            return None;
        }
        let mut print = media.clone();
        print.media = Some("print".to_owned());
        Some(AriesStyleStyleEnvironment::from_emulated_media(&print))
    }

    /// Projects print media and encodes PDF without allocating a full-document
    /// bitmap or publishing interactive screen geometry. Both output clients
    /// use this lifecycle, including restoration before any encoding error.
    pub(super) fn print_to_pdf(
        &mut self,
        request: RendererPrintToPdfRequest,
    ) -> anyhow::Result<RendererPrintToPdfReply> {
        // A print from the dialog tells the page (`beforeprint`, `afterprint`)
        // and keeps backgrounds only where `print-color-adjust: exact` asks
        // when background graphics are off.
        let Some(job) = request.job.clone() else {
            return self.print_to_pdf_laid_out(request, None, false);
        };
        let _ = self.evaluate_expression(BEFORE_PRINT_SCRIPT);
        let facts = self
            .evaluate_expression(PRINT_FACTS_SCRIPT)
            .map(|value| parse_print_facts(&value))
            .unwrap_or_default();
        let exact_only = !request.print_background
            && self
                .evaluate_expression(PRINT_COLOR_ADJUST_SCRIPT)
                .ok()
                .and_then(|value| value.as_u64().or_else(|| value.get("value").and_then(serde_json::Value::as_u64)))
                .is_some_and(|count| count > 0);
        let result = self.print_to_pdf_laid_out(request, Some((job, facts)), exact_only);
        let _ = self.evaluate_expression(AFTER_PRINT_SCRIPT);
        result
    }

    fn print_to_pdf_laid_out(
        &mut self,
        request: RendererPrintToPdfRequest,
        job: Option<(aries_paint::pdf::PrintJob, PrintFacts)>,
        exact_only: bool,
    ) -> anyhow::Result<RendererPrintToPdfReply> {
        use RendererPrintToPdfReply as Reply;
        self.flush_page_action_window(aries_action_window::ActionBarrier::Explicit)?;
        if self.layout_configuration.policy == LayoutPolicy::Mock {
            return Ok(Reply::LayoutDisabled);
        }
        if let Err(error) = request.options.validate() {
            return Ok(Reply::Failed(error.to_string()));
        }
        let environment_override = self.print_style_environment_override();
        let requested = request.options;
        let media_viewport = print_layout_viewport(&requested);
        let default_margins = [
            requested.margin_top,
            requested.margin_right,
            requested.margin_bottom,
            requested.margin_left,
        ]
        .map(|margin| (margin / POINTS_PER_CSS_PIXEL) as f32);
        let mut paper = self
            .vm()
            .print_page_style(media_viewport, environment_override, default_margins)
            .and_then(|style| css_page_options(&requested, &style))
            .unwrap_or_else(|| requested.clone());
        let viewport = print_layout_viewport(&paper);
        let environment_override = if viewport == media_viewport {
            environment_override
        } else {
            Some(
                environment_override
                    .unwrap_or_else(|| {
                        AriesStyleStyleEnvironment::from_emulated_media(
                            &self.document_settings.emulated_media,
                        )
                    })
                    .with_print_media_size(media_viewport.css_width, media_viewport.css_height),
            )
        };
        let mut points_per_pixel = POINTS_PER_CSS_PIXEL * paper.scale;
        if !request.prefer_css_page_size {
            points_per_pixel *= fit_css_page_to_paper(&mut paper, &requested);
        }
        let result = self.vm_mut().with_fresh_layout_pass_in_environment(
            LayoutPassRequest::with_capture(
                viewport,
                LayoutFlushReason::Print,
                PaintCaptureRequest {
                    include_backgrounds: request.print_background || exact_only,
                    ..PaintCaptureRequest::print_document()
                },
            ),
            crate::native_bridge::LayoutPublicationRequest::Transient,
            environment_override,
            |pass| {
                Ok((
                    pass.take_paint_snapshot()?,
                    pass.print_breaks.take().unwrap_or_default(),
                ))
            },
        );
        Ok(match result? {
            Some((snapshot, breaks)) => {
                if let Some((job, _)) = job.as_ref().filter(|(job, _)| job.thumb_width > 0) {
                    match aries_paint::pdf::print_preview(
                        &snapshot,
                        &paper,
                        &breaks,
                        points_per_pixel,
                        job.thumb_width,
                        job.max_thumbs.max(1),
                    ) {
                        Ok(preview) => job.sink.put(preview),
                        Err(error) => return Ok(Reply::Failed(error.to_string())),
                    }
                }
                let encoded = match job {
                    Some((job, _)) if job.preview_only => Ok(Vec::new()),
                    Some((job, facts)) => aries_paint::pdf::pdf_print_snapshot_decorated(
                        &snapshot,
                        &paper,
                        &breaks,
                        points_per_pixel,
                        &aries_paint::pdf::PdfDecor {
                            header_footer: job.header_footer,
                            title: facts.title,
                            url: facts.url,
                            date: facts.date,
                            headings: if job.outline { facts.headings } else { Vec::new() },
                        },
                    ),
                    None => aries_paint::pdf::pdf_print_snapshot(
                        &snapshot,
                        &paper,
                        &breaks,
                        points_per_pixel,
                    ),
                };
                match encoded {
                    Ok(bytes) => Reply::Printed(bytes),
                    Err(error) => Reply::Failed(error.to_string()),
                }
            }
            None => Reply::NoDocument,
        })
    }
}

fn print_layout_viewport(options: &RendererPdfOptions) -> LayoutViewport {
    let (width, height) = options.printable_size();
    let scale = POINTS_PER_CSS_PIXEL * options.scale;
    LayoutViewport::new(
        (width / scale).floor().max(1.0) as u32,
        (height / scale).floor().max(1.0) as u32,
        1.0,
    )
}

fn css_page_options(
    requested: &RendererPdfOptions,
    style: &ComputedValues,
) -> Option<RendererPdfOptions> {
    let mut page = requested.clone();
    match style.get_page().clone_size() {
        PageSize::Auto => {}
        PageSize::Orientation(orientation) => {
            if (page.width > page.height) != (orientation == PageSizeOrientation::Landscape) {
                std::mem::swap(&mut page.width, &mut page.height);
            }
        }
        PageSize::Size(size) => {
            page.width = f64::from(size.width.0.px()) * POINTS_PER_CSS_PIXEL;
            page.height = f64::from(size.height.0.px()) * POINTS_PER_CSS_PIXEL;
        }
    }
    let resolve_margin = |margin: Margin, basis: f64| match margin {
        Margin::LengthPercentage(length) => {
            let basis = Length::new((basis / POINTS_PER_CSS_PIXEL) as f32);
            f64::from(length.resolve(basis).px()) * POINTS_PER_CSS_PIXEL
        }
        _ => 0.0,
    };
    let margins = style.get_margin();
    page.margin_top = resolve_margin(margins.clone_margin_top(), page.height);
    page.margin_right = resolve_margin(margins.clone_margin_right(), page.width);
    page.margin_bottom = resolve_margin(margins.clone_margin_bottom(), page.height);
    page.margin_left = resolve_margin(margins.clone_margin_left(), page.width);
    page.validate().ok()?;
    Some(page)
}

fn fit_css_page_to_paper(page: &mut RendererPdfOptions, paper: &RendererPdfOptions) -> f64 {
    let (mut width, mut height) = (paper.width, paper.height);
    if page.width != page.height && (width > height) != (page.width > page.height) {
        std::mem::swap(&mut width, &mut height);
    }
    let fit = (width / page.width).min(height / page.height).min(1.0);
    let center_x = (width - page.width * fit) * 0.5;
    let center_y = (height - page.height * fit) * 0.5;
    page.margin_top = center_y + page.margin_top * fit;
    page.margin_right = center_x + page.margin_right * fit;
    page.margin_bottom = center_y + page.margin_bottom * fit;
    page.margin_left = center_x + page.margin_left * fit;
    page.width = width;
    page.height = height;
    fit
}
