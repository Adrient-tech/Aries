use aries_encoding::DocumentStreamingDecoder;
use aries_encoding_detector::detect_legacy_html_encoding;
use aries_web_mime::{
    is_binary_document_mime_type, is_json_mime, is_text_document_mime, is_xml_document_mime,
};
use url::Url;

pub(crate) fn new_document_response_decoder(
    headers: &[(String, Vec<u8>)],
    content_type: Option<&str>,
    final_url: &Url,
    inherited_encoding: Option<&str>,
) -> DocumentStreamingDecoder {
    if let Some(mime) = content_type.filter(|mime| is_text_document_mime(mime)) {
        DocumentStreamingDecoder::new_text_document(
            headers,
            final_url.as_str(),
            detect_legacy_html_encoding,
            is_json_mime(mime),
            inherited_encoding,
        )
    } else if content_type.is_some_and(is_xml_document_mime) {
        DocumentStreamingDecoder::new_xml_document(headers)
    } else if inherited_encoding.is_some() {
        DocumentStreamingDecoder::new_with_fallback(headers, inherited_encoding)
    } else {
        DocumentStreamingDecoder::new_with_legacy_encoding_detector(
            headers,
            final_url.as_str(),
            detect_legacy_html_encoding,
        )
    }
}

/// Whether a top-level navigation with this type shows the engine's image
/// document. SVG stays out: it is a markup document and is parsed as one.
fn is_image_document_mime(mime: &str) -> bool {
    let mime = mime.split(';').next().unwrap_or(mime).trim();
    mime.len() > 6
        && mime[..6].eq_ignore_ascii_case("image/")
        && !mime.eq_ignore_ascii_case("image/svg+xml")
}

fn escape_markup_attribute(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// The name a person sees for an image navigation: the last path segment, or
/// the host when the URL has no usable segment.
fn image_document_title(url: &Url) -> String {
    url.path_segments()
        .and_then(|mut segments| segments.next_back().map(str::to_owned))
        .filter(|segment| !segment.is_empty())
        .unwrap_or_else(|| url.host_str().unwrap_or("Image").to_owned())
}

fn image_document_markup(url: &Url) -> String {
    let href = escape_markup_attribute(url.as_str());
    let title = escape_markup_attribute(&image_document_title(url));
    format!(
        "<!DOCTYPE html><html><head><meta charset='utf-8'>\
         <meta name='color-scheme' content='light dark'>\
         <meta name='viewport' content='width=device-width, initial-scale=1'>\
         <title>{title}</title>\
         <style>\
         html,body{{margin:0;height:100%;overflow:hidden;background:#f8f9fa;}}\
         body{{display:flex;align-items:center;justify-content:center;}}\
         img{{max-width:100%;max-height:100%;object-fit:contain;-webkit-user-select:none;user-select:none;}}\
         @media (prefers-color-scheme: dark){{html,body{{background:#202124;}}}}\
         </style></head>\
         <body><img src=\"{href}\" alt=\"{title}\" title=\"{title}\"></body></html>"
    )
}

pub(crate) fn decode_document_response(
    bytes: &[u8],
    headers: &[(String, Vec<u8>)],
    content_type: Option<&str>,
    final_url: &Url,
    inherited_encoding: Option<&str>,
) -> (String, &'static str) {
    if content_type.is_some_and(is_image_document_mime) {
        // A top-level image navigation gets the engine's own image document,
        // the way other browsers show the picture instead of a blank page. The
        // response bytes stay in the response; the document lays the image out
        // from its URL, which the image loader serves from the same cache entry.
        return (image_document_markup(final_url), "UTF-8");
    }
    if content_type
        .is_some_and(|mime| is_binary_document_mime_type(mime) && !is_xml_document_mime(mime))
    {
        // Binary navigation bodies stay in the response. A child document must
        // never feed these bytes to the markup parser.
        return (String::new(), "UTF-8");
    }
    let mut decoder =
        new_document_response_decoder(headers, content_type, final_url, inherited_encoding);
    let mut text = decoder.push(bytes).concat();
    if let Some(tail) = decoder.finish() {
        text.push_str(&tail);
    }
    if decoder.had_errors() && content_type.is_some_and(is_xml_document_mime) {
        // Decoding an XML response is fatal on invalid byte sequences. Supply
        // a diagnostic document before any XML parser or author script runs.
        text = "<parsererror xmlns='http://www.w3.org/1999/xhtml'>\
                Invalid byte sequence in the XML document.</parsererror>"
            .to_owned();
    }
    (text, decoder.document_encoding_name())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_navigation_responses_have_no_markup_source() {
        let url = Url::parse("https://example.test/document").unwrap();
        for mime in ["audio/wav", "video/webm", "application/pdf"] {
            let (decoded, _) = decode_document_response(b"raw bytes", &[], Some(mime), &url, None);
            assert!(decoded.is_empty(), "{mime}");
        }
    }

    #[test]
    fn image_navigations_render_the_image_document() {
        let url = Url::parse("https://example.test/photos/harbour%20view.png").unwrap();
        for mime in ["image/png", "image/jpeg", "IMAGE/WEBP", "image/avif; charset=binary"] {
            let (decoded, encoding) =
                decode_document_response(b"\x89PNG raw bytes", &[], Some(mime), &url, None);
            assert_eq!(encoding, "UTF-8", "{mime}");
            assert!(decoded.contains("<img src=\"https://example.test/photos/harbour%20view.png\""));
            assert!(decoded.contains("<title>harbour%20view.png</title>"), "{mime}");
            assert!(!decoded.contains("raw bytes"), "{mime}");
        }
    }

    #[test]
    fn image_document_escapes_the_url_and_keeps_svg_as_a_markup_document() {
        let url = Url::parse("https://example.test/a\"><script>x</script>.png").unwrap();
        let (decoded, _) = decode_document_response(b"bytes", &[], Some("image/png"), &url, None);
        // Url::parse percent-encodes markup characters in the path before the
        // attribute escape runs, so neither form may appear raw in the document.
        assert!(!decoded.contains("<script>"));
        assert!(decoded.contains("%22%3E%3Cscript%3E"), "{decoded}");

        let svg = Url::parse("https://example.test/drawing.svg").unwrap();
        let (decoded, _) =
            decode_document_response(b"<svg xmlns='http://www.w3.org/2000/svg'/>", &[], Some("image/svg+xml"), &svg, None);
        assert!(decoded.contains("<svg"), "SVG documents stay markup");
    }

    #[test]
    fn xml_responses_ignore_html_meta_encoding_declarations() {
        for mime in [
            "application/xml",
            "text/xml",
            "application/atom+xml",
            "text/example+xml",
            "application/xhtml+xml",
        ] {
            let headers = [("Content-Type".to_owned(), mime.as_bytes().to_vec())];
            for declaration in ["", "<?xml version='1.0' encoding='UTF-8'?>"] {
                let source = format!(
                    "{declaration}<html xmlns='http://www.w3.org/1999/xhtml'>\
                     <head><meta charset='windows-1252'/></head><body>café</body></html>"
                );
                let (decoded, encoding) = decode_document_response(
                    source.as_bytes(),
                    &headers,
                    Some(mime),
                    &Url::parse("https://example.test/document").unwrap(),
                    Some("GBK"),
                );
                assert_eq!(decoded, source, "{mime}: {declaration}");
                assert_eq!(encoding, "UTF-8", "{mime}: {declaration}");
            }
        }
    }

    #[test]
    fn json_and_xml_responses_keep_utf8_defaults_with_a_legacy_parent() {
        for (mime, source) in [
            ("application/json", "{\"text\":\"吴姓\"}"),
            ("Text/JSON", "{\"text\":\"吴姓\"}"),
            ("application/problem+json", "{\"text\":\"吴姓\"}"),
            ("application/atom+xml", "<feed>吴姓</feed>"),
            ("application/rss+xml", "<feed>吴姓</feed>"),
            ("text/example+xml", "<feed>吴姓</feed>"),
        ] {
            let headers = [("Content-Type".to_owned(), mime.as_bytes().to_vec())];
            let (decoded, encoding) = decode_document_response(
                source.as_bytes(),
                &headers,
                Some(mime),
                &Url::parse("https://example.test/document").unwrap(),
                Some("GBK"),
            );
            assert_eq!(decoded, source, "{mime}");
            assert_eq!(encoding, "UTF-8", "{mime}");
        }
    }

    #[test]
    fn xml_decode_errors_replace_the_source_with_a_diagnostic_document() {
        let url = Url::parse("https://example.test/document").unwrap();
        let mime = Some("application/xml");
        let (decoded, charset) =
            decode_document_response(b"<root>\xff</root>", &[], mime, &url, None);
        assert_eq!(charset, "UTF-8");
        assert!(decoded.starts_with("<parsererror "));

        let source = "<root>\u{fffd}</root>";
        let (decoded, _) = decode_document_response(source.as_bytes(), &[], mime, &url, None);
        assert_eq!(decoded, source);
    }
}
