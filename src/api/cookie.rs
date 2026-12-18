use axum::http::{HeaderMap, HeaderValue, header};

use super::error::ApiError;
use crate::identity::SessionToken;

// `__Host-` makes a browser accept the cookie only with `Secure`, `Path=/` and no `Domain`.
// The attributes are `auth.md`, "Credentials". Max-Age is the 12 hours of the absolute limit.
const NAME: &str = "__Host-lumio_session";
const MAX_AGE_SECONDS: u32 = 12 * 60 * 60;

/// The `Set-Cookie` value that stores the token in the browser.
pub(super) fn set(token: &SessionToken) -> Result<HeaderValue, ApiError> {
    let cookie = format!(
        "{NAME}={}; Path=/; Max-Age={MAX_AGE_SECONDS}; Secure; HttpOnly; SameSite=Strict",
        token.as_str()
    );
    HeaderValue::from_str(&cookie).map_err(|error| {
        tracing::error!(%error, "the session cookie is not a valid header value");
        ApiError::Internal
    })
}

/// The `Set-Cookie` value that removes the cookie, with the attributes it was set with.
pub(super) fn clear() -> HeaderValue {
    HeaderValue::from_static(
        "__Host-lumio_session=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict",
    )
}

/// The token in the session cookie, or none when there is no such cookie or its value cannot be a
/// token.
pub(super) fn token(headers: &HeaderMap) -> Option<SessionToken> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .filter_map(|cookie| cookie.trim().strip_prefix(NAME)?.strip_prefix('='))
        .find_map(SessionToken::parse)
}
