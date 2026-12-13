//! Shared hardening primitives: constant-time comparison, ID validation,
//! client IP resolution for rate limiting, and HTTP security headers.

use axum::{
    extract::{ConnectInfo, Request},
    http::{HeaderName, HeaderValue, header},
    middleware::Next,
    response::Response,
};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::LazyLock;

/// Upper bound for any request body: the largest encrypted paste plus
/// headroom for the surrounding JSON fields.
pub const MAX_REQUEST_BODY_BYTES: usize = crate::db::MAX_PASTE_CHARACTERS + 64 * 1024;

/// Compare two byte slices without short-circuiting on the first mismatch.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Paste and workspace IDs are 6-16 ASCII alphanumerics.
pub fn is_valid_id(id: &str) -> bool {
    (6..=16).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Header carrying the real client IP when running behind a reverse proxy
/// (`CLIENT_IP_HEADER`, e.g. `X-Real-IP` or `CF-Connecting-IP`). Unset means
/// the TCP peer address is used, so clients cannot spoof their rate-limit key.
/// Read lazily so `.env` is loaded first; main forces it at startup via
/// [`client_ip_header`] so an invalid name fails fast.
static CLIENT_IP_HEADER: LazyLock<Option<HeaderName>> = LazyLock::new(|| {
    std::env::var("CLIENT_IP_HEADER")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .map(|v| {
            HeaderName::from_bytes(v.as_bytes())
                .unwrap_or_else(|_| panic!("Invalid CLIENT_IP_HEADER: {v}"))
        })
});

/// The configured trusted client-IP header, if any. Panics on an invalid name.
pub fn client_ip_header() -> Option<&'static HeaderName> {
    CLIENT_IP_HEADER.as_ref()
}

/// Resolve the rate-limit key for a request.
///
/// IPv6 clients are bucketed by /64 since a single host typically controls
/// a whole /64 and could otherwise rotate addresses to bypass limits.
pub fn client_ip(req: &Request) -> IpAddr {
    let from_header = client_ip_header()
        .and_then(|name| req.headers().get(name))
        .and_then(|v| v.to_str().ok())
        // For X-Forwarded-For style lists, the last hop is the one appended
        // by the trusted proxy; earlier entries are client-controlled.
        .and_then(|v| v.rsplit(',').next())
        .and_then(|v| v.trim().parse::<IpAddr>().ok());

    let ip = from_header.unwrap_or_else(|| {
        req.extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0.ip())
            .unwrap_or(IpAddr::from([0, 0, 0, 0]))
    });

    rate_limit_key(ip)
}

fn rate_limit_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let s = v6.segments();
                IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
        },
        v4 => v4,
    }
}

/// CSP for the SPA. `img-src https:` is deliberate: markdown pastes may
/// embed remote images. Styles need 'unsafe-inline' for the runtime Prism
/// theme loader and toast styles; scripts stay locked to same-origin.
const SPA_CSP: &str = "default-src 'self'; \
    script-src 'self'; \
    style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; \
    img-src 'self' data: https:; \
    font-src 'self' data: https://fonts.gstatic.com; \
    connect-src 'self' https:; \
    object-src 'none'; \
    base-uri 'none'; \
    form-action 'self'; \
    frame-ancestors 'none'";

const API_CSP: &str = "default-src 'none'; frame-ancestors 'none'";

/// Attach security headers to every response. API responses are also marked
/// `no-store` so ciphertext and freshly issued edit keys never hit a cache.
pub async fn security_headers(req: Request, next: Next) -> Response {
    let is_api = req.uri().path().starts_with("/v1/");
    let mut res = next.run(req).await;
    let h = res.headers_mut();

    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=(), usb=()"),
    );
    h.insert(
        HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    );

    if is_api {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(API_CSP));
    } else {
        h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SPA_CSP));
    }

    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_eq_matches_only_identical_input() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreT"));
        assert!(!constant_time_eq(b"secret", b"secret2"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn id_validation_rejects_non_ascii_and_bad_lengths() {
        assert!(is_valid_id("abc123"));
        assert!(is_valid_id("A1b2C3d4E5f6G7h8"));
        assert!(!is_valid_id("abc12"));
        assert!(!is_valid_id("A1b2C3d4E5f6G7h8x"));
        assert!(!is_valid_id("abc-123"));
        assert!(!is_valid_id("../admin"));
        // Unicode alphanumerics pass `char::is_alphanumeric` but are not valid IDs.
        assert!(!is_valid_id("ábcdef"));
        assert!(!is_valid_id("１２３４５６"));
    }

    #[test]
    fn ipv6_clients_share_a_bucket_per_64() {
        let a: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:ffff::9".parse().unwrap();
        let c: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(rate_limit_key(a), rate_limit_key(b));
        assert_ne!(rate_limit_key(a), rate_limit_key(c));

        let mapped: IpAddr = "::ffff:203.0.113.7".parse().unwrap();
        assert_eq!(rate_limit_key(mapped), "203.0.113.7".parse::<IpAddr>().unwrap());
    }
}
