use axum::http::{HeaderMap, header};

/// The token after `Bearer` in the `Authorization` header, or none when the header is missing or
/// names another scheme. The scheme is case-insensitive (RFC 7235).
pub(super) fn value(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}
