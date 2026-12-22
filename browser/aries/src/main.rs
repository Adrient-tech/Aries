mod address;
mod routing;
mod ai_backend;
mod ai_panel;
mod internal_pages;
mod mcp_host;
mod page_commands;
mod ui;
mod crash_report;
mod address_target;
mod browser;
mod content_blocking;
mod devtools;
mod download_page;
mod downloads;
mod extensions;
mod favicon;
mod gpu_layers;
mod host;
mod host_emulation;
mod host_inspector;
mod remote_window;
mod save_media;
mod icons;
mod palette;
mod print;
mod sandbox;
mod settings;
mod start_page;
mod surface;
mod text_input;
mod viewport_edit_sequence;
mod wallpaper;

use std::{future, path::PathBuf, rc::Rc};

use gpui::{
    App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, prelude::*, px, size,
};

use crate::{browser::BrowserWindow, host::BrowserHost};

/// Compiled-script cache and V8 startup snapshots live in the browser cache
/// folder, which the browser and renderer sandboxes allow writing. A private
/// window keeps no compiled page scripts on disk, so visited URLs are not
/// recorded there (the snapshots hold no page data and stay on). Only the
/// browser process builds snapshots; renderer processes load them.
pub(crate) fn configure_v8_caches(private: bool, build_snapshots: bool) {
    aries_v8_init::code_cache::configure(aries_v8_init::code_cache::CodeCacheConfig {
        base_dir: Some(settings::cache_dir().join("v8-code-cache")),
        max_total_bytes: None,
    });
    aries_v8_init::startup_snapshot::configure_dir(settings::cache_dir().join("v8-snapshot"));
    aries_v8_init::startup_snapshot::set_build_allowed(build_snapshots);
    if private {
        aries_v8_init::code_cache::set_enabled(false);
    }
}

/// Options of a browser window, centered on the primary display.
fn window_options(cx: &App) -> WindowOptions {
    let bounds = Bounds::centered(None, size(px(1200.), px(800.)), cx);
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Aries".into()),
            appears_transparent: cfg!(target_os = "macos"),
            traffic_light_position: Some(point(px(12.), px(12.))),
        }),
        app_owns_titlebar_drag: cfg!(target_os = "macos"),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(480.), px(300.))),
        app_id: Some("org.adrient.aries".into()),
        ..Default::default()
    }
}

fn main() -> anyhow::Result<()> {
    // Helper processes (`aries --aries-helper=image-decode`) run a small task
    // in a restricted process instead of starting the browser.
    let first_argument = std::env::args().nth(1);
    if let Some(kind) = first_argument
        .as_deref()
        .and_then(|argument| argument.strip_prefix("--aries-helper="))
    {
        return sandbox::run_helper(kind);
    }
    crash_report::install();
    // Background refresh of the signed revocation list and the Certificate
    // Transparency log list (addresses come from settings.json).
    {
        let settings = settings::get();
        aries_fetch::revocation::start(aries_fetch::revocation::RevocationConfig {
            crlset_url: settings.crlset_url,
            ct_log_list_url: settings.ct_log_list_url,
            dir: settings::cache_dir().join("revocation"),
        });
    }
    // Decide in a child process whether zero-copy WebGL and video are safe on
    // this machine (off the UI thread; copy path until it passes).
    aries_gpu_layer::probe::start();
    // Development aid: ARIES_TRACE=info (or debug) prints the engine's own
    // timing events, for example with ARIES_CPU_PROFILE=1.
    if let Ok(level) = std::env::var("ARIES_TRACE") {
        use tracing_subscriber::{filter::{LevelFilter, Targets}, layer::SubscriberExt, util::SubscriberInitExt};
        let level = level.parse::<LevelFilter>().unwrap_or(LevelFilter::INFO);
        let _ = tracing_subscriber::registry()
            .with(Targets::new().with_default(LevelFilter::OFF).with_target("aries", level))
            .with(tracing_subscriber::fmt::layer().with_target(true).with_writer(std::io::stderr))
            .try_init();
    }
    let mut args = std::env::args().skip(1);
    let mut profile = None;
    let mut initial = None;
    let mut max_fps = None;
    let mut mcp_server = false;
    let mut mcp_port = None;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: aries [--profile-dir DIRECTORY] [--max-fps HZ] [--mcp-server [--mcp-port PORT]] [URL]\n\n--max-fps HZ   Set the maximum realtime frame rate (0 for unlimited).\n               Omit to follow the window display clock.\n--mcp-server   Let any MCP client drive the tabs of this window over local HTTP\n               (127.0.0.1 only, bearer token on standard error). Off by default.\n--mcp-port N   Port for --mcp-server (default: a free port)."
                );
                return Ok(());
            }
            "--profile-dir" => {
                profile =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        anyhow::anyhow!("missing --profile-dir value")
                    })?));
            }
            "--max-fps" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("missing --max-fps value"))?;
                max_fps = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| anyhow::anyhow!("--max-fps must be a nonnegative integer"))?,
                );
            }
            "--mcp-server" => mcp_server = true,
            "--mcp-port" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("missing --mcp-port value"))?;
                mcp_port = Some(
                    value
                        .parse::<u16>()
                        .map_err(|_| anyhow::anyhow!("--mcp-port must be a port number"))?,
                );
            }
            _ if initial.is_none() => initial = Some(argument),
            _ => anyhow::bail!("unexpected argument {argument}"),
        }
    }
    // Lock down files and syscalls now: the profile and cache folders are known,
    // and no thread has started yet (Landlock only covers threads started after it).
    // ARIES_SANDBOX=0 turns this off.
    sandbox::init(profile.as_deref());
    configure_v8_caches(page_commands::shell::is_private(), true);
    // Settings, Notes, Tasks, AI assist and onboarding pages (Svelte), served
    // to the engine from a loopback server with a per-launch key.
    internal_pages::install_global(wallpaper::resource_dir());
    // The AI agent (right-side panel) on its own background thread.
    ai_backend::install();
    // The MCP server for this window (off unless the setting or --mcp-server asks).
    mcp_host::start_if_enabled(mcp_server, mcp_port);
    let startup = settings::get();
    content_blocking::start(startup.block_ads);
    let initial = initial.or(match startup.startup {
        settings::Startup::Home => Some(startup.home_url),
        settings::Startup::NewTab => None,
    });
    wallpaper::start_auto_updates();
    // Permission prompts, the device broker, DevTools and the password vault's
    // sync and import hooks (each is a no-op until something asks).
    browser::install_prompt_notifier();
    browser::install_platform_prompts();
    browser::install_devtools();
    if let Ok(vault) = page_commands::passwords::store() {
        aries_passwords::sync::register(vault);
        page_commands::storage::register_password_sink(std::sync::Arc::new(
            aries_passwords::import::VaultSink(vault),
        ));
    }
    // Bookmarks, history and settings sync next to the password vault.
    page_commands::sync_sources::register();
    // Sync resumes by itself when this profile is in a sync chain.
    page_commands::account::start();
    // Address bar suggestions from bookmarks (@bookmarks) and history (@history).
    page_commands::shell::set_bookmark_source(|query, limit| {
        page_commands::storage::stores()
            .and_then(|stores| stores.bookmarks.search(query, limit).ok())
            .map(|found| {
                found
                    .into_iter()
                    .filter_map(|bookmark| Some((bookmark.url?, bookmark.title)))
                    .collect()
            })
            .unwrap_or_default()
    });
    page_commands::shell::set_history_source(|query, limit| {
        page_commands::storage::stores()
            .and_then(|stores| stores.history.search(query, limit, aries_stores::SearchOrder::Recent).ok())
            .map(|found| found.into_iter().map(|entry| (entry.url, entry.title)).collect())
            .unwrap_or_default()
    });
    // The window draws with an 8-bit sRGB swapchain, so pages see a standard
    // dynamic range display (no HDR output yet).
    aries_gpu_layer::hdr::set_display_hdr(false, false, 1.0);
    let (host, host_events) = BrowserHost::start(profile, max_fps)?;
    let host = Rc::new(host);
    // "Move tab to new window": the window asks for a window on an address and
    // the app opens it in this process, on the same host and profile.
    let (open_window, mut open_window_requests) = tokio::sync::mpsc::unbounded_channel::<String>();
    page_commands::library::set_window_opener(move |url| {
        let _ = open_window.send(url);
    });
    // The cookie manager and "Clear browsing data" work on the browser process's cookie hub.
    browser::site_panel::set_backend(std::sync::Arc::new(browser::site_panel::EngineBackend));
    gpui_platform::application().run(move |cx: &mut App| {
        // Device features and limits WebGPU pages expect, before the window opens.
        if let Some(requirements) = gpu_layers::device_requirements() {
            cx.set_gpu_requirements(requirements);
        }
        // The real monitor size for `screen.*`, before the first page script runs.
        if let Some(display) = cx.primary_display() {
            let size = display.bounds().size;
            let (width, height) = (f64::from(f32::from(size.width)), f64::from(f32::from(size.height)));
            if width > 0. && height > 0. {
                aries_browser_profile::set_host_display(aries_browser_profile::HostDisplay {
                    width,
                    height,
                    avail_width: width,
                    avail_height: height,
                    device_pixel_ratio: 1.0,
                });
            }
        }
        browser::bind_keys(cx);
        let quitting_host = Rc::clone(&host);
        cx.on_app_quit(move |_| {
            quitting_host.shutdown();
            // A downloaded update takes effect on the next launch.
            page_commands::system::apply_staged_update();
            future::ready(())
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let extra_windows_host = Rc::clone(&host);
        cx.spawn(async move |cx| {
            while let Some(url) = open_window_requests.recv().await {
                let host = Rc::clone(&extra_windows_host);
                cx.update(|cx| {
                    let (id, events) = host.new_window();
                    let opened = cx.open_window(window_options(cx), move |window, cx| {
                        cx.new(|cx| {
                            BrowserWindow::new_in_window(host, events, Some(url), id, window, cx)
                        })
                    });
                    if let Err(error) = opened {
                        eprintln!("Aries could not open another window: {error:#}");
                    }
                });
            }
        })
        .detach();
        if let Err(error) = cx.open_window(
            window_options(cx),
            move |window, cx| {
                cx.new(|cx| BrowserWindow::new(host, host_events, initial, window, cx))
            },
        )
        {
            eprintln!("Aries could not open its window: {error:#}");
            cx.quit();
            return;
        }
        // Installed extensions start their background pages once the window
        // can open tabs; the call waits for the window, so it runs off the UI thread.
        std::thread::spawn(browser::install_extensions);
        cx.activate(true);
    });
    Ok(())
}
