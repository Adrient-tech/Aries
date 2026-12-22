use std::{io::Cursor, sync::Arc};

use gpui::RenderImage;
use image::{Frame, ImageReader, RgbaImage};
use aries_core::{RendererViewportNavigation, runtime::Browser};
use aries_fetch::{
    BrowserRequestMetadata, FetchCancelHandle, Request, RequestCredentialsMode, RequestMode,
    RequestResourceType, ensure_http_status_success,
};
use url::Url;

const ICON_PIXELS: u32 = 32;
const MAX_ICON_BYTES: usize = 2 * 1024 * 1024;

pub async fn load(
    browser: &Browser,
    navigation: &RendererViewportNavigation,
) -> Option<Arc<RenderImage>> {
    for url in navigation.favicon_urls.iter() {
        let Ok((bytes, url)) = fetch_icon(browser, &navigation.url, url.clone()).await else {
            continue;
        };
        if let Ok(Some(icon)) = tokio::task::spawn_blocking(move || decode(&bytes, url)).await {
            return Some(icon);
        }
    }
    None
}

async fn fetch_icon(browser: &Browser, document: &Url, url: Url) -> anyhow::Result<(Vec<u8>, Url)> {
    anyhow::ensure!(matches!(url.scheme(), "http" | "https" | "data"));
    let request = Request::new_browser("GET", url, None, Vec::new(), document.into())
        .with_initiator_url(document)
        .without_inferred_referrer()
        .with_request_mode(RequestMode::NoCors)
        .with_credentials_mode(RequestCredentialsMode::Include)
        .with_browser_request_metadata(BrowserRequestMetadata::Image)
        .with_resource_type(RequestResourceType::Image)
        .with_page_network_policy();
    let mut response = browser
        .resource_request_client()
        .fetch_raw_stream_with_cancel(request, FetchCancelHandle::new())
        .await?;
    ensure_http_status_success(response.final_url.as_str(), response.status, false)?;
    let final_url = response.final_url.clone();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.next_chunk().await {
        anyhow::ensure!(
            chunk.len() <= MAX_ICON_BYTES - bytes.len(),
            "favicon is too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    response.finish().await?;
    Ok((bytes, final_url))
}

fn decode(bytes: &[u8], url: Url) -> Option<Arc<RenderImage>> {
    let known = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .format()
        .is_some();
    let mut image = if known {
        // Raster icons decode in the sandboxed helper when ARIES_DECODE_PROCESS=1
        // (in process otherwise), with the same size limits as before.
        let decoded = crate::sandbox::decode_image(
            bytes,
            ICON_PIXELS,
            aries_image::MAX_DECODED_RGBA_BYTES as u64,
        )?;
        RgbaImage::from_raw(decoded.width, decoded.height, decoded.rgba)?
    } else {
        rasterize_svg(bytes, url)?
    };
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([Frame::new(image)])))
}

fn rasterize_svg(bytes: &[u8], url: Url) -> Option<RgbaImage> {
    let raster = crate::sandbox::rasterize_svg(bytes, &url, ICON_PIXELS)?;
    RgbaImage::from_raw(raster.width, raster.height, raster.rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_svg_favicon_renders_on_the_blocking_worker_stack() {
        tokio::runtime::Builder::new_current_thread()
            .thread_stack_size(2 * 1024 * 1024)
            .build()
            .unwrap()
            .block_on(async {
                tokio::task::spawn_blocking(|| {
                    // Opacity keeps the groups nested in the converted scene.
                    let source = format!(
                        "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>{}<rect width='10' height='10' fill='red'/>{}</svg>",
                        "<g opacity='0.999'>".repeat(1023),
                        "</g>".repeat(1023),
                    );
                    let url = Url::parse("https://example.test/favicon.svg").unwrap();
                    let image = rasterize_svg(source.as_bytes(), url).expect("deep SVG favicon");
                    assert_eq!(image.dimensions(), (ICON_PIXELS, ICON_PIXELS));
                    let pixel = image.get_pixel(ICON_PIXELS / 2, ICON_PIXELS / 2);
                    assert!(pixel[0] > 0 && pixel[3] > 0, "{pixel:?}");
                })
                .await
                .unwrap();
            });
    }
}
