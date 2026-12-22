//! The print dialog: a live preview of the printed pages beside the print
//! settings. Opened by Ctrl+P, the Print menu entry and `window.print()`.
//!
//! The page is laid out for print in the engine (`print.rs`, the page's own
//! process for tabs that run in one) every time a setting changes, which gives
//! the page count and a thumbnail of each page. Save as PDF writes the file to
//! the Downloads folder. A system printer gets the PDF through CUPS (`lp`).

use std::sync::Arc;

use gpui::{Context, FontWeight, RenderImage, div, prelude::*, px};
use image::{Frame, RgbaImage};

use super::{BrowserWindow, TabId};
use crate::{
    host::TabCommand,
    palette::{Palette, radius, text},
    print::{self, Margins, PAPERS, PrintMode, PrintOutput, PrintRequest, PrintSettings},
    ui::chip,
};

/// Width of the page thumbnails the engine makes.
const THUMB_WIDTH: u32 = 300;
/// How many pages get a thumbnail.
const MAX_THUMBS: usize = 24;

/// The settings kept for the next print, and the dialog while it is open.
#[derive(Default)]
pub struct PrintState {
    pub settings: PrintSettings,
    pub dialog: Option<PrintDialog>,
}

pub struct PrintDialog {
    tab: TabId,
    title: String,
    printers: Vec<String>,
    /// Pages the document prints, as the engine counted them.
    pages: usize,
    thumbs: Vec<Arc<RenderImage>>,
    /// Zero-based page shown large.
    selected: usize,
    loading: bool,
    error: Option<String>,
    /// Bumped by every preview request; older answers are dropped.
    generation: u64,
    working: bool,
    notice: Option<String>,
}

/// The preview thumbnail as the window draws it (it wants BGRA pixels).
fn render_image(thumb: &print::Thumbnail) -> Option<Arc<RenderImage>> {
    let mut image = RgbaImage::from_raw(thumb.width, thumb.height, thumb.rgba.clone())?;
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([Frame::new(image)])))
}

impl BrowserWindow {
    /// Opens the print dialog for the tab in front.
    pub(super) fn open_print_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.current() else { return };
        if tab.connection.is_none() {
            return;
        }
        self.open_print_dialog_for(tab.id, cx);
    }

    /// Opens the print dialog for tab `id` (a page that called `window.print()`
    /// may be a background tab).
    pub(super) fn open_print_dialog_for(&mut self, id: TabId, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else { return };
        if self.print.dialog.is_some() || tab.connection.is_none() {
            return;
        }
        self.print.dialog = Some(PrintDialog {
            tab: id,
            title: tab.title(),
            printers: Vec::new(),
            pages: 0,
            thumbs: Vec::new(),
            selected: 0,
            loading: true,
            error: None,
            generation: 0,
            working: false,
            notice: None,
        });
        self.refresh_print_preview(cx);
        // CUPS answers in a moment; the list fills in when it does.
        cx.spawn(async move |view, cx| {
            let (printers, _) = cx.background_executor().spawn(async { print::list_printers() }).await;
            let _ = cx.update(|cx| {
                view.update(cx, |browser, cx| {
                    if let Some(dialog) = browser.print.dialog.as_mut() {
                        dialog.printers = printers;
                        cx.notify();
                    }
                })
            });
        })
        .detach();
        cx.notify();
    }

    fn close_print_dialog(&mut self, cx: &mut Context<Self>) {
        self.print.dialog = None;
        cx.notify();
    }

    /// Lays the page out again with the current settings: new page count and thumbnails.
    pub(super) fn refresh_print_preview(&mut self, cx: &mut Context<Self>) {
        let settings = self.print.settings.clone();
        let Some(dialog) = self.print.dialog.as_mut() else { return };
        dialog.generation += 1;
        dialog.loading = true;
        dialog.error = None;
        let generation = dialog.generation;
        let tab = dialog.tab;
        let Some(commands) = self
            .tabs
            .iter()
            .find(|candidate| candidate.id == tab)
            .and_then(|candidate| candidate.connection.as_ref())
            .map(|connection| connection.commands.clone())
        else {
            return;
        };
        let (reply, answer) = tokio::sync::oneshot::channel();
        let request = PrintRequest {
            settings,
            mode: PrintMode { thumb_width: THUMB_WIDTH, max_thumbs: MAX_THUMBS, preview_only: true },
        };
        if commands.send(TabCommand::Print { request, reply }).is_err() {
            return;
        }
        cx.spawn(async move |view, cx| {
            let result = answer.await.unwrap_or_else(|_| Err("the page closed".to_owned()));
            let _ = cx.update(|cx| {
                view.update(cx, |browser, cx| {
                    let Some(dialog) = browser.print.dialog.as_mut() else { return };
                    if dialog.generation != generation {
                        return;
                    }
                    dialog.loading = false;
                    match result {
                        Ok(output) => {
                            dialog.pages = output.pages;
                            dialog.thumbs = output.thumbs.iter().filter_map(render_image).collect();
                            dialog.selected = dialog.selected.min(output.pages.saturating_sub(1));
                        }
                        Err(message) => {
                            dialog.error = Some(message);
                            dialog.thumbs.clear();
                        }
                    }
                    cx.notify();
                })
            });
        })
        .detach();
        cx.notify();
    }

    /// Saves the PDF or sends it to the chosen printer.
    fn print_now(&mut self, cx: &mut Context<Self>) {
        let settings = self.print.settings.clone();
        let Some(dialog) = self.print.dialog.as_mut() else { return };
        if dialog.working {
            return;
        }
        let tab = dialog.tab;
        let title = dialog.title.clone();
        let Some(commands) = self
            .tabs
            .iter()
            .find(|candidate| candidate.id == tab)
            .and_then(|candidate| candidate.connection.as_ref())
            .map(|connection| connection.commands.clone())
        else {
            return;
        };
        let (reply, answer) = tokio::sync::oneshot::channel();
        let request = PrintRequest {
            settings: settings.clone(),
            mode: PrintMode { thumb_width: 0, max_thumbs: 0, preview_only: false },
        };
        if commands.send(TabCommand::Print { request, reply }).is_err() {
            dialog.notice = Some("The page is not available to print.".to_owned());
            return;
        }
        dialog.working = true;
        dialog.notice = Some(if settings.printer.is_some() { "Sending to the printer…" } else { "Saving the PDF…" }.to_owned());
        cx.spawn(async move |view, cx| {
            let result: Result<String, String> = match answer.await {
                Ok(Ok(PrintOutput { pdf: Some(bytes), .. })) => {
                    let stem = super::commands::file_stem(&title);
                    let settings = settings.clone();
                    cx.background_executor()
                        .spawn(async move {
                            match settings.printer.as_deref() {
                                None => {
                                    let path = super::commands::free_path(&stem, "pdf");
                                    std::fs::write(&path, bytes)
                                        .map(|()| format!("Saved to {}", path.display()))
                                        .map_err(|error| format!("Could not save the PDF: {error}"))
                                }
                                Some(printer) => {
                                    let path = std::env::temp_dir()
                                        .join(format!("aries-print-{}-{stem}.pdf", std::process::id()));
                                    let written = std::fs::write(&path, bytes)
                                        .map_err(|error| format!("Could not prepare the print job: {error}"));
                                    let sent = written
                                        .and_then(|()| print::send_to_printer(printer, &path, &settings, &stem));
                                    let _ = std::fs::remove_file(&path);
                                    sent.map(|()| format!("Sent to {printer}"))
                                }
                            }
                        })
                        .await
                }
                Ok(Ok(_)) => Err("The page produced no document.".to_owned()),
                Ok(Err(message)) => Err(format!("Printing failed: {message}")),
                Err(_) => Err("The page closed.".to_owned()),
            };
            let _ = cx.update(|cx| {
                view.update(cx, |browser, cx| match result {
                    Ok(message) => {
                        crate::crash_report::log(message);
                        browser.close_print_dialog(cx);
                    }
                    Err(message) => {
                        if let Some(dialog) = browser.print.dialog.as_mut() {
                            dialog.working = false;
                            dialog.notice = Some(message);
                        }
                        cx.notify();
                    }
                })
            });
        })
        .detach();
        cx.notify();
    }

    /// The dialog, drawn over the window.
    pub(super) fn print_dialog_view(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let dialog = self.print.dialog.as_ref()?;
        let settings = &self.print.settings;
        let to_printer = settings.printer.is_some();

        // ---- left: the preview ----
        let page_label = if dialog.loading && dialog.pages == 0 {
            "Preparing the preview…".to_owned()
        } else if dialog.pages == 0 {
            "No pages".to_owned()
        } else {
            format!("Page {} of {}", dialog.selected + 1, dialog.pages)
        };
        let (paper_w, paper_h) = settings.paper_points();
        let preview_width = 300.0_f32;
        let preview_height = preview_width * (paper_h / paper_w) as f32;
        let page_box = match dialog.thumbs.get(dialog.selected) {
            Some(image) => gpui::img(image.clone()).w(px(preview_width)).h(px(preview_height)).into_any_element(),
            None => div()
                .w(px(preview_width))
                .h(px(preview_height))
                .flex()
                .items_center()
                .justify_center()
                .text_color(colors.faint)
                .child(match &dialog.error {
                    Some(error) => error.clone(),
                    None => "…".to_owned(),
                })
                .into_any_element(),
        };
        let mut strip = div().flex().gap(px(6.)).max_w(px(preview_width)).overflow_hidden();
        for (index, image) in dialog.thumbs.iter().enumerate() {
            let shown = index == dialog.selected;
            strip = strip.child(
                div()
                    .id(("print-thumb", index))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if shown { colors.accent } else { colors.border })
                    .opacity(if shown { 1. } else { 0.8 })
                    .child(gpui::img(image.clone()).w(px(38.)).h(px(38. * (paper_h / paper_w) as f32)))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(dialog) = view.print.dialog.as_mut() {
                            dialog.selected = index;
                        }
                        cx.notify();
                    })),
            );
        }
        let pager = div()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(chip("print-prev", "‹", false, colors).on_click(cx.listener(|view, _, _, cx| {
                if let Some(dialog) = view.print.dialog.as_mut() {
                    dialog.selected = dialog.selected.saturating_sub(1);
                }
                cx.notify();
            })))
            .child(div().min_w(px(110.)).text_center().text_size(px(text::LABEL)).text_color(colors.label).child(page_label))
            .child(chip("print-next", "›", false, colors).on_click(cx.listener(|view, _, _, cx| {
                if let Some(dialog) = view.print.dialog.as_mut() {
                    dialog.selected = (dialog.selected + 1).min(dialog.pages.saturating_sub(1));
                }
                cx.notify();
            })));
        let left = div()
            .w(px(340.))
            .flex_shrink_0()
            .p(px(16.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .bg(colors.page)
            .child(
                div()
                    .border_1()
                    .border_color(colors.border_strong)
                    .bg(gpui::white())
                    .shadow_md()
                    .child(page_box),
            )
            .child(pager)
            .child(strip);

        // ---- right: the settings ----
        let mut destination = div().flex().flex_wrap().gap(px(6.)).child(
            chip("print-dest-pdf", "Save as PDF", !to_printer, colors).on_click(cx.listener(|view, _, _, cx| {
                view.print.settings.printer = None;
                cx.notify();
            })),
        );
        for (index, name) in dialog.printers.iter().take(6).enumerate() {
            let name = name.clone();
            let chosen = settings.printer.as_deref() == Some(name.as_str());
            destination = destination.child(chip(("print-dest", index), name.clone(), chosen, colors).on_click(
                cx.listener(move |view, _, _, cx| {
                    view.print.settings.printer = Some(name.clone());
                    cx.notify();
                }),
            ));
        }
        if dialog.printers.is_empty() {
            destination = destination.child(
                div().text_size(px(text::CAPTION)).text_color(colors.faint).child("No system printers found (CUPS)"),
            );
        }

        let pages_row = {
            let custom = settings.range.is_some();
            let total = dialog.pages.max(1);
            let (from, to) = settings.range.unwrap_or((1, total));
            let mut row = div().flex().items_center().flex_wrap().gap(px(6.)).child(
                chip("print-pages-all", "All", !custom, colors).on_click(cx.listener(|view, _, _, cx| {
                    view.print.settings.range = None;
                    view.refresh_print_preview(cx);
                })),
            ).child(chip("print-pages-custom", "Range", custom, colors).on_click(cx.listener(move |view, _, _, cx| {
                let total = view.print.dialog.as_ref().map_or(1, |dialog| dialog.pages.max(1));
                view.print.settings.range = Some((1, total));
                view.refresh_print_preview(cx);
            })));
            if custom {
                row = row
                    .child(stepper("print-from", format!("From {from}"), colors, cx, move |view| {
                        let (from, to) = view.print.settings.range.unwrap_or((1, total));
                        view.print.settings.range = Some((from.saturating_sub(1).max(1), to));
                    }, move |view| {
                        let (from, to) = view.print.settings.range.unwrap_or((1, total));
                        view.print.settings.range = Some(((from + 1).min(to), to));
                    }))
                    .child(stepper("print-to", format!("To {to}"), colors, cx, move |view| {
                        let (from, to) = view.print.settings.range.unwrap_or((1, total));
                        view.print.settings.range = Some((from, to.saturating_sub(1).max(from)));
                    }, move |view| {
                        let (from, to) = view.print.settings.range.unwrap_or((1, total));
                        view.print.settings.range = Some((from, (to + 1).min(total)));
                    }));
            }
            row
        };

        let copies_row = stepper(
            "print-copies",
            format!("{} {}", settings.copies, if settings.copies == 1 { "copy" } else { "copies" }),
            colors,
            cx,
            |view| view.print.settings.copies = view.print.settings.copies.saturating_sub(1).max(1),
            |view| view.print.settings.copies = (view.print.settings.copies + 1).min(99),
        );

        let layout_row = div()
            .flex()
            .gap(px(6.))
            .child(chip("print-portrait", "Portrait", !settings.landscape, colors).on_click(cx.listener(|view, _, _, cx| {
                view.print.settings.landscape = false;
                view.refresh_print_preview(cx);
            })))
            .child(chip("print-landscape", "Landscape", settings.landscape, colors).on_click(cx.listener(|view, _, _, cx| {
                view.print.settings.landscape = true;
                view.refresh_print_preview(cx);
            })));

        let mut paper_row = div().flex().flex_wrap().gap(px(6.));
        for (index, (name, _, _)) in PAPERS.iter().enumerate() {
            paper_row = paper_row.child(chip(("print-paper", index), *name, settings.paper == index, colors).on_click(
                cx.listener(move |view, _, _, cx| {
                    view.print.settings.paper = index;
                    // An explicit paper choice beats the page's own `@page size`.
                    view.print.settings.prefer_css_page_size = false;
                    view.refresh_print_preview(cx);
                }),
            ));
        }
        paper_row = paper_row.child(
            chip("print-paper-css", "Page's own", settings.prefer_css_page_size, colors).on_click(cx.listener(|view, _, _, cx| {
                view.print.settings.prefer_css_page_size = !view.print.settings.prefer_css_page_size;
                view.refresh_print_preview(cx);
            })),
        );

        let mut margins_row = div().flex().flex_wrap().items_center().gap(px(6.));
        for (index, option) in Margins::ALL.iter().enumerate() {
            let option = *option;
            margins_row = margins_row.child(chip(("print-margin", index), option.label(), settings.margins == option, colors).on_click(
                cx.listener(move |view, _, _, cx| {
                    view.print.settings.margins = option;
                    view.refresh_print_preview(cx);
                }),
            ));
        }
        if settings.margins == Margins::Custom {
            margins_row = margins_row.child(stepper(
                "print-margin-mm",
                format!("{} mm", settings.custom_margin_mm.round() as i64),
                colors,
                cx,
                |view| view.print.settings.custom_margin_mm = (view.print.settings.custom_margin_mm - 2.).max(0.),
                |view| view.print.settings.custom_margin_mm = (view.print.settings.custom_margin_mm + 2.).min(50.),
            ));
        }

        let scale_row = stepper(
            "print-scale",
            format!("{}%", settings.scale_percent),
            colors,
            cx,
            |view| view.print.settings.scale_percent = view.print.settings.scale_percent.saturating_sub(10).max(10),
            |view| view.print.settings.scale_percent = (view.print.settings.scale_percent + 10).min(200),
        );

        let toggles = div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .child(chip("print-header", "Headers and footers", settings.header_footer, colors).on_click(cx.listener(|view, _, _, cx| {
                view.print.settings.header_footer = !view.print.settings.header_footer;
                view.refresh_print_preview(cx);
            })))
            .child(chip("print-background", "Background graphics", settings.background, colors).on_click(cx.listener(|view, _, _, cx| {
                view.print.settings.background = !view.print.settings.background;
                view.refresh_print_preview(cx);
            })))
            .when(to_printer, |row| {
                row.child(chip("print-duplex", "Two-sided", settings.two_sided, colors).on_click(cx.listener(|view, _, _, cx| {
                    view.print.settings.two_sided = !view.print.settings.two_sided;
                    cx.notify();
                })))
            });

        let working = dialog.working;
        let action_label = if to_printer { "Print" } else { "Save" };
        let footer = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(text::CAPTION))
                    .text_color(colors.faint)
                    .child(dialog.notice.clone().unwrap_or_default()),
            )
            .child(chip("print-cancel", "Cancel", false, colors).on_click(cx.listener(|view, _, _, cx| view.close_print_dialog(cx))))
            .child(
                chip("print-go", action_label, true, colors)
                    .opacity(if working || dialog.pages == 0 { 0.5 } else { 1. })
                    .on_click(cx.listener(|view, _, _, cx| {
                        if view.print.dialog.as_ref().is_some_and(|dialog| dialog.pages > 0) {
                            view.print_now(cx);
                        }
                    })),
            );

        let right = div()
            .flex_1()
            .min_w_0()
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(div().text_size(px(text::BODY + 3.)).font_weight(FontWeight::SEMIBOLD).child("Print"))
            .child(section("Destination", destination, colors))
            .child(section("Pages", pages_row, colors))
            .when(to_printer, |column| column.child(section("Copies", copies_row, colors)))
            .child(section("Layout", layout_row, colors))
            .child(section("Paper size", paper_row, colors))
            .child(section("Margins", margins_row, colors))
            .child(section("Scale", scale_row, colors))
            .child(section("Options", toggles, colors))
            .child(footer);

        let panel = div()
            .id("print-dialog")
            .w(px(800.))
            .max_h(px(640.))
            .flex()
            .bg(colors.float)
            .text_color(colors.text)
            .text_size(px(text::BODY))
            .border_1()
            .border_color(colors.border_strong)
            .rounded(px(radius::PANEL))
            .shadow_lg()
            .overflow_hidden()
            .occlude()
            .child(left)
            .child(right);
        Some(
            div()
                .id("print-scrim")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(colors.scrim)
                .occlude()
                .child(panel)
                .into_any_element(),
        )
    }
}

/// A captioned group of controls.
fn section(label: &'static str, body: impl IntoElement, colors: Palette) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .text_size(px(text::CAPTION))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.faint)
                .child(label),
        )
        .child(body)
}

/// A value with a minus and a plus button. Each change runs `less` or `more`
/// and lays the preview out again.
fn stepper(
    id: &'static str,
    label: String,
    colors: Palette,
    cx: &mut Context<BrowserWindow>,
    less: impl Fn(&mut BrowserWindow) + 'static,
    more: impl Fn(&mut BrowserWindow) + 'static,
) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .child(chip((id, 0usize), "−", false, colors).on_click(cx.listener(move |view, _, _, cx| {
            less(view);
            view.refresh_print_preview(cx);
        })))
        .child(div().min_w(px(70.)).text_center().text_size(px(text::BODY)).child(label))
        .child(chip((id, 1usize), "+", false, colors).on_click(cx.listener(move |view, _, _, cx| {
            more(view);
            view.refresh_print_preview(cx);
        })))
}
