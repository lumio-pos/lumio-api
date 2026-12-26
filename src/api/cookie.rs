use axum::{
    http::{HeaderMap, HeaderName, HeaderValue, header},
    response::AppendHeaders,
};

use super::error::ApiError;
use crate::identity::SessionToken;

/// A cookie that holds the token of a session or of a pending sign-in. Each kind has a name of its
/// own, so no token of one is read as the other.
pub(super) struct SessionCookie {
    // `__Host-` makes a browser accept the cookie only with `Secure`, `Path=/` and no `Domain`.
    name: &'static str,
    // The absolute limit of what the token stands for.
    max_age_seconds: u32,
}

/// The session of the web back office (`docs/contract/auth.md`, "Credentials").
pub(super) const BACK_OFFICE: SessionCookie = SessionCookie {
    name: "__Host-lumio_session",
    max_age_seconds: 12 * 60 * 60,
};

/// The session of the console of Lumio staff (`docs/contract/platform.md`, "Host and credentials").
pub(super) const CONSOLE: SessionCookie = SessionCookie {
    name: "__Host-lumio_console",
    max_age_seconds: 8 * 60 * 60,
};

/// The sign-in to the console that waits for its second step (`docs/contract/platform.md`, "The state
/// between the two steps").
pub(super) const CONSOLE_SIGN_IN: SessionCookie = SessionCookie {
    name: "__Host-lumio_console_sign_in",
    max_age_seconds: 10 * 60,
};

/// The headers that give the browser a session of the console and take the sign-in that led to it.
pub(super) fn start_console_session(
    token: &SessionToken,
) -> Result<AppendHeaders<[(HeaderName, HeaderValue); 2]>, ApiError> {
    Ok(AppendHeaders([
        (header::SET_COOKIE, CONSOLE.set(token)?),
        (header::SET_COOKIE, CONSOLE_SIGN_IN.clear()?),
    ]))
}

impl SessionCookie {
    /// The `Set-Cookie` value that stores the token in the browser.
    pub(super) fn set(&self, token: &SessionToken) -> Result<HeaderValue, ApiError> {
        self.header(token.as_str(), self.max_age_seconds)
    }

    /// The `Set-Cookie` value that removes the cookie, with the attributes it was set with.
    pub(super) fn clear(&self) -> Result<HeaderValue, ApiError> {
        self.header("", 0)
    }

    fn header(&self, value: &str, max_age: u32) -> Result<HeaderValue, ApiError> {
        let name = self.name;
        let cookie =
            format!("{name}={value}; Path=/; Max-Age={max_age}; Secure; HttpOnly; SameSite=Strict");
        HeaderValue::from_str(&cookie).map_err(|error| {
            tracing::error!(%error, "the session cookie is not a valid header value");
            ApiError::Internal
        })
    }

    /// The token in the cookie, or none when there is no such cookie or its value cannot be a
    /// token.
    pub(super) fn token(&self, headers: &HeaderMap) -> Option<SessionToken> {
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|cookies| cookies.split(';'))
            .filter_map(|cookie| cookie.trim().strip_prefix(self.name)?.strip_prefix('='))
            .find_map(SessionToken::parse)
    }
}
