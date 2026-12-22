//! Byte format of the cookie types the network helper exchanges with page
//! processes (see the process-model design note). Every decoder checks tags
//! and lengths; nothing here trusts the peer.

use aries_ipc::{DecodeError, Decoder, Encoder, Wire};
use time::OffsetDateTime;
use url::Url;

use super::super::stored_cookie::{
    StoredCookie, StoredCookiePartitionKey, StoredCookieSameSite, StoredCookieSourceScheme,
};
use super::*;
use crate::{CookiePriority, StoredCookieIdentity, StoredCookieMutation};

fn put_url(out: &mut Encoder, url: &Option<Url>) {
    match url {
        None => {
            out.u8(0);
        }
        Some(url) => {
            out.u8(1).str(url.as_str());
        }
    }
}

fn get_url(input: &mut Decoder<'_>) -> Result<Option<Url>, DecodeError> {
    match input.u8()? {
        0 => Ok(None),
        1 => Url::parse(&input.string()?)
            .map(Some)
            .map_err(|_| DecodeError::BadTag(1)),
        other => Err(DecodeError::BadTag(other)),
    }
}

fn same_site_context_code(value: NetworkSameSiteContext) -> u8 {
    match value {
        NetworkSameSiteContext::SameSiteStrict => 0,
        NetworkSameSiteContext::SameSiteLax => 1,
        NetworkSameSiteContext::SameSiteLaxMethodUnsafe => 2,
        NetworkSameSiteContext::CrossSite => 3,
    }
}

fn same_site_context(code: u8) -> Result<NetworkSameSiteContext, DecodeError> {
    Ok(match code {
        0 => NetworkSameSiteContext::SameSiteStrict,
        1 => NetworkSameSiteContext::SameSiteLax,
        2 => NetworkSameSiteContext::SameSiteLaxMethodUnsafe,
        3 => NetworkSameSiteContext::CrossSite,
        other => return Err(DecodeError::BadTag(other)),
    })
}

fn method_code(value: NetworkSameSiteHttpMethod) -> u8 {
    use NetworkSameSiteHttpMethod as M;
    match value {
        M::Unset => 0,
        M::Unknown => 1,
        M::Get => 2,
        M::Head => 3,
        M::Post => 4,
        M::Put => 5,
        M::Delete => 6,
        M::Connect => 7,
        M::Options => 8,
        M::Trace => 9,
        M::Patch => 10,
    }
}

fn method(code: u8) -> Result<NetworkSameSiteHttpMethod, DecodeError> {
    use NetworkSameSiteHttpMethod as M;
    Ok(match code {
        0 => M::Unset,
        1 => M::Unknown,
        2 => M::Get,
        3 => M::Head,
        4 => M::Post,
        5 => M::Put,
        6 => M::Delete,
        7 => M::Connect,
        8 => M::Options,
        9 => M::Trace,
        10 => M::Patch,
        other => return Err(DecodeError::BadTag(other)),
    })
}

fn put_track(out: &mut Encoder, track: &SiteHistoryTrack) {
    out.bool(track.downgraded_by_redirect);
    out.u8(match track.downgrade {
        None => 0,
        Some(NetworkSameSiteContextDowngradeType::StrictToLax) => 1,
        Some(NetworkSameSiteContextDowngradeType::StrictToCross) => 2,
        Some(NetworkSameSiteContextDowngradeType::LaxToCross) => 3,
    });
    out.u8(match track.redirect_type {
        NetworkSameSiteRedirectType::Unset => 0,
        NetworkSameSiteRedirectType::NoRedirect => 1,
        NetworkSameSiteRedirectType::CrossSiteRedirect => 2,
        NetworkSameSiteRedirectType::PartialSameSiteRedirect => 3,
        NetworkSameSiteRedirectType::AllSameSiteRedirect => 4,
    });
}

fn get_track(input: &mut Decoder<'_>) -> Result<SiteHistoryTrack, DecodeError> {
    let downgraded_by_redirect = input.bool()?;
    let downgrade = match input.u8()? {
        0 => None,
        1 => Some(NetworkSameSiteContextDowngradeType::StrictToLax),
        2 => Some(NetworkSameSiteContextDowngradeType::StrictToCross),
        3 => Some(NetworkSameSiteContextDowngradeType::LaxToCross),
        other => return Err(DecodeError::BadTag(other)),
    };
    let redirect_type = match input.u8()? {
        0 => NetworkSameSiteRedirectType::Unset,
        1 => NetworkSameSiteRedirectType::NoRedirect,
        2 => NetworkSameSiteRedirectType::CrossSiteRedirect,
        3 => NetworkSameSiteRedirectType::PartialSameSiteRedirect,
        4 => NetworkSameSiteRedirectType::AllSameSiteRedirect,
        other => return Err(DecodeError::BadTag(other)),
    };
    Ok(SiteHistoryTrack { downgraded_by_redirect, downgrade, redirect_type })
}

impl Wire for StoredCookiePartitionKey {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Site { top_level_site, has_cross_site_ancestor } => {
                out.u8(0).str(top_level_site).bool(*has_cross_site_ancestor);
            }
            Self::Opaque { nonce, has_cross_site_ancestor } => {
                out.u8(1).u64(*nonce).bool(*has_cross_site_ancestor);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::Site { top_level_site: input.string()?, has_cross_site_ancestor: input.bool()? },
            1 => Self::Opaque { nonce: input.u64()?, has_cross_site_ancestor: input.bool()? },
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

impl Wire for NetworkCookieRequestContext {
    fn encode(&self, out: &mut Encoder) {
        out.u8(same_site_context_code(self.site.context))
            .u8(same_site_context_code(self.site.schemeful_context))
            .u8(method_code(self.method))
            .bool(self.history.site_is_limit);
        put_track(out, &self.history.context);
        put_track(out, &self.history.schemeful_context);
        out.u8(match self.request_type {
            NetworkCookieRequestType::Subresource => 0,
            NetworkCookieRequestType::TopLevelNavigation => 1,
        });
        put_url(out, &self.initiator_url);
        let browser = &self.browser_context;
        put_url(out, &browser.site_for_cookies_url);
        put_url(out, &browser.top_frame_origin_url);
        out.bool(matches!(browser.storage_access_status, NetworkStorageAccessStatus::Granted));
        browser.cookie_partition_key.encode(out);
    }

    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        let site = NetworkSiteContext {
            context: same_site_context(input.u8()?)?,
            schemeful_context: same_site_context(input.u8()?)?,
        };
        let method = method(input.u8()?)?;
        let site_is_limit = input.bool()?;
        let context = get_track(input)?;
        let schemeful_context = get_track(input)?;
        let request_type = match input.u8()? {
            0 => NetworkCookieRequestType::Subresource,
            1 => NetworkCookieRequestType::TopLevelNavigation,
            other => return Err(DecodeError::BadTag(other)),
        };
        let initiator_url = get_url(input)?;
        let browser_context = NetworkBrowserSiteContext {
            site_for_cookies_url: get_url(input)?,
            top_frame_origin_url: get_url(input)?,
            storage_access_status: if input.bool()? {
                NetworkStorageAccessStatus::Granted
            } else {
                NetworkStorageAccessStatus::None
            },
            cookie_partition_key: input.get()?,
        };
        Ok(Self {
            site,
            method,
            history: CookieSiteHistory { site_is_limit, context, schemeful_context },
            request_type,
            initiator_url,
            browser_context,
        })
    }
}

fn put_time(out: &mut Encoder, time: &Option<OffsetDateTime>) {
    match time {
        None => {
            out.u8(0);
        }
        Some(time) => {
            out.u8(1).i64(time.unix_timestamp()).u32(time.nanosecond());
        }
    }
}

fn get_time(input: &mut Decoder<'_>) -> Result<Option<OffsetDateTime>, DecodeError> {
    match input.u8()? {
        0 => Ok(None),
        1 => {
            let seconds = input.i64()?;
            let nanos = input.u32()?;
            let time = OffsetDateTime::from_unix_timestamp(seconds).map_err(|_| DecodeError::BadTag(1))?;
            time.replace_nanosecond(nanos).map(Some).map_err(|_| DecodeError::BadTag(1))
        }
        other => Err(DecodeError::BadTag(other)),
    }
}

impl Wire for StoredCookie {
    fn encode(&self, out: &mut Encoder) {
        out.str(&self.name)
            .str(&self.value)
            .str(&self.domain)
            .bool(self.host_only)
            .str(&self.path)
            .bool(self.secure)
            .bool(self.http_only);
        put_time(out, &self.expires);
        out.u8(match self.same_site {
            StoredCookieSameSite::Unspecified => 0,
            StoredCookieSameSite::None => 1,
            StoredCookieSameSite::Lax => 2,
            StoredCookieSameSite::Strict => 3,
        });
        out.u8(match self.priority {
            None => 0,
            Some(CookiePriority::Low) => 1,
            Some(CookiePriority::Medium) => 2,
            Some(CookiePriority::High) => 3,
        });
        self.partition_key.encode(out);
        out.u8(match self.source_scheme {
            StoredCookieSourceScheme::Unset => 0,
            StoredCookieSourceScheme::NonSecure => 1,
            StoredCookieSourceScheme::Secure => 2,
        });
        out.i32(self.source_port).u64(self.creation_index);
        put_time(out, &self.creation_time);
        out.u64(self.last_access_index);
    }

    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            name: input.string()?,
            value: input.string()?,
            domain: input.string()?,
            host_only: input.bool()?,
            path: input.string()?,
            secure: input.bool()?,
            http_only: input.bool()?,
            expires: get_time(input)?,
            same_site: match input.u8()? {
                0 => StoredCookieSameSite::Unspecified,
                1 => StoredCookieSameSite::None,
                2 => StoredCookieSameSite::Lax,
                3 => StoredCookieSameSite::Strict,
                other => return Err(DecodeError::BadTag(other)),
            },
            priority: match input.u8()? {
                0 => None,
                1 => Some(CookiePriority::Low),
                2 => Some(CookiePriority::Medium),
                3 => Some(CookiePriority::High),
                other => return Err(DecodeError::BadTag(other)),
            },
            partition_key: input.get()?,
            source_scheme: match input.u8()? {
                0 => StoredCookieSourceScheme::Unset,
                1 => StoredCookieSourceScheme::NonSecure,
                2 => StoredCookieSourceScheme::Secure,
                other => return Err(DecodeError::BadTag(other)),
            },
            source_port: input.i32()?,
            creation_index: input.u64()?,
            creation_time: get_time(input)?,
            last_access_index: input.u64()?,
        })
    }
}

impl Wire for StoredCookieMutation {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Upsert { cookie } => {
                out.u8(0);
                cookie.encode(out);
            }
            Self::Delete(identity) => {
                out.u8(1).str(&identity.domain).str(&identity.path).str(&identity.name);
                identity.partition_key.encode(out);
            }
            Self::Clear => {
                out.u8(2);
            }
        }
    }

    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::Upsert { cookie: input.get()? },
            1 => Self::Delete(StoredCookieIdentity {
                domain: input.string()?,
                path: input.string()?,
                name: input.string()?,
                partition_key: input.get()?,
            }),
            2 => Self::Clear,
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_context_round_trips() {
        let request = Url::parse("https://a.test/x").unwrap();
        let initiator = Url::parse("https://b.test/").unwrap();
        let context = NetworkCookieRequestContext::subresource("POST").with_initiator_url(&request, &initiator);
        let decoded = NetworkCookieRequestContext::from_bytes(&context.to_bytes()).unwrap();
        assert_eq!(decoded, context);
    }
}
