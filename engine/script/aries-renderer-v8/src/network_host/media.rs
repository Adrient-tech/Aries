use super::cross_origin_request_modes as media_cross_origin_request_modes;
use super::subresource::{PreparedSubresourceFetch, SubresourceFetchOptions};
use super::*;
use crate::native_bridge::{
    MediaLoadSequenceId, OwnerDispatchScope, PageScriptHost, PendingMediaLoadOwner,
};
use crate::types::SubresourceRequestInitiatorType;
use anyhow::{Context, Result, bail, ensure};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MediaElementResourceFetchStart {
    Local { successful: bool },
    PolicySkipped,
    Pending,
}

pub(crate) fn start_media_element_resource_fetch(
    scope: &mut v8::PinScope<'_, '_>,
    host: &mut PageScriptHost,
    media_handle: crate::document_runtime::DomHandle,
    sequence: MediaLoadSequenceId,
    request_url: url::Url,
) -> Result<MediaElementResourceFetchStart> {
    let pending = host
        .pending_media_load_sequence(media_handle)
        .filter(|pending| pending.id() == sequence)
        .context("resource load sequence is no longer pending")?;
    ensure!(
        host.pending_media_load_sequence_is_current(media_handle, sequence),
        "resource request owner is stale"
    );
    let owner = match pending.owner() {
        PendingMediaLoadOwner::Main { owner, .. }
            if host.main_document_task_owner_is_current(owner) =>
        {
            OwnerDispatchScope::Top
        }
        PendingMediaLoadOwner::Child { child_handle, .. } => {
            OwnerDispatchScope::Child(child_handle)
        }
        _ => bail!("resource request owner is stale"),
    };
    let Some(resource_loader) = host.document_resource_loader_for_dispatch_scope(owner) else {
        return Ok(MediaElementResourceFetchStart::PolicySkipped);
    };
    let environment = host
        .subresource_request_environment(&resource_loader, owner)
        .context("Document request environment is unavailable")?;
    let element = host
        .dom_host()
        .node(media_handle)
        .and_then(crate::dom::native::Node::as_element)
        .context("media element is unavailable")?;
    let options = if element.is_html_element("audio") {
        SubresourceFetchOptions::AUDIO
    } else if element.is_html_element("video") {
        SubresourceFetchOptions::VIDEO
    } else {
        bail!("media lifecycle target is not an audio or video element");
    };
    let (request_mode, credentials_mode) = media_cross_origin_request_modes(element);

    #[cfg(all(
        feature = "media-ext",
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    ))]
    if host.try_attach_media_source(scope, media_handle, sequence, &request_url)? {
        return Ok(MediaElementResourceFetchStart::Pending);
    }

    if let Some(response) = local_url_response(&request_url) {
        let response: crate::protocol_types::NavigationResponse = response.into();
        // A completed local response cannot provide media when it has no
        // bytes, even if the URL resolved successfully with a 2xx status.
        let successful = media_response_status_is_successful(response.status)
            && !response.body_bytes().is_empty();
        #[allow(unused_mut)]
        let mut result = Ok(response);
        host.record_get_subresource_network_result_with_initiator(
            environment.frame_id,
            environment.document_url,
            request_url,
            options.resource_type,
            SubresourceRequestInitiatorType::Other,
            &result,
        );
        #[cfg(all(
            feature = "media-ext",
            any(target_os = "linux", target_os = "macos"),
            target_pointer_width = "64"
        ))]
        if successful
            && host.manages_video(media_handle)
            && let Ok(response) = &mut result
        {
            if is_decodable_media_response(response) {
                ensure!(
                    host.start_buffered_video(
                        scope,
                        media_handle,
                        sequence,
                        None,
                        response.body_bytes().len(),
                        || bytes::Bytes::from(response.take_body_bytes()),
                    ),
                    "video resource owner changed before decoding"
                );
                return Ok(MediaElementResourceFetchStart::Pending);
            }
            host.reset_video_playback(scope, media_handle);
        }
        return Ok(MediaElementResourceFetchStart::Local { successful });
    }

    if !resource_loader
        .request_client()
        .optional_resource_fetch_enabled(options.resource_type)
    {
        return Ok(MediaElementResourceFetchStart::PolicySkipped);
    }
    #[cfg(all(
        feature = "media-ext",
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    ))]
    let range_log = super::media_range::MediaRangeLog::new(
        environment.frame_id.clone(),
        environment.document_url.clone(),
        options.resource_type,
    );
    let prepared = PreparedSubresourceFetch::prepare(
        scope,
        host,
        owner,
        &resource_loader,
        environment,
        request_url,
        options.with_request_modes(request_mode, credentials_mode),
    );
    // Video and audio from http(s) ask for their first megabyte only; a
    // `206` answer then plays while the rest arrives on demand (byte ranges,
    // `media_range.rs`), so a long file never has to download before it plays
    // and seeking fetches only what is needed.
    #[cfg(all(
        feature = "media-ext",
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    ))]
    let mut prepared = prepared;
    #[cfg(all(
        feature = "media-ext",
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    ))]
    if host.manages_video(media_handle)
        && matches!(prepared.dispatch.request.url.scheme(), "http" | "https")
        && !prepared
            .dispatch
            .request
            .request_headers
            .to_byte_strings()
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("range"))
    {
        let context = super::media_range::MediaRangeContext::new(
            resource_loader.request_client().clone(),
            resource_loader.task_runner(),
            prepared.dispatch.request.clone(),
            range_log,
        );
        host.set_media_range_context(media_handle, sequence, context);
        let (name, value) = super::media_range::first_range_header();
        prepared
            .dispatch
            .request
            .request_headers
            .overlay(aries_fetch::RequestHeaders::from_utf8(vec![(name, value)]));
    }
    let internal_id = host
        .record_media_subresource_fetch(
            v8::Global::new(scope, scope.get_current_context()),
            media_handle,
            sequence,
            owner,
            prepared.registration.clone(),
            &prepared.dispatch,
            credentials_mode,
            request_mode,
            prepared.network_partition_key.clone(),
            prepared.network_context.policy_context,
            prepared.pending_info.clone(),
        )
        .context("resource owner changed before request binding")?;
    prepared.dispatch(host, internal_id);
    Ok(MediaElementResourceFetchStart::Pending)
}

pub(crate) fn media_response_status_is_successful(status: u16) -> bool {
    (200..300).contains(&status)
}

#[cfg(all(
    feature = "media-ext",
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
))]
/// True when a media response holds a file Aries can decode: MP4, WebM,
/// Ogg, MP3, FLAC or WAV, found by its first bytes or its content type.
pub(crate) fn is_decodable_media_response(
    response: &crate::protocol_types::NavigationResponse,
) -> bool {
    let body = response.body_bytes();
    let magic = matches!(body.get(4..8), Some(b"ftyp" | b"moov"))
        || body.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
        || body.starts_with(b"OggS")
        || body.starts_with(b"fLaC")
        || body.starts_with(b"ID3")
        || (body.len() > 1 && body[0] == 0xFF && body[1] & 0xE0 == 0xE0)
        || (body.starts_with(b"RIFF") && body.get(8..12) == Some(b"WAVE"));
    magic
        || aries_web_mime::response_header_value(&response.headers, "content-type").is_some_and(
            |mime| {
                let essence = mime.split(';').next().unwrap_or_default().trim();
                [
                    "video/mp4",
                    "application/mp4",
                    "audio/mp4",
                    "video/webm",
                    "audio/webm",
                    "video/ogg",
                    "audio/ogg",
                    "audio/mpeg",
                    "audio/mp3",
                    "audio/flac",
                    "audio/wav",
                    "audio/x-wav",
                    "audio/wave",
                ]
                .iter()
                .any(|known| essence.eq_ignore_ascii_case(known))
            },
        )
}
