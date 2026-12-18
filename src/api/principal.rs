use axum::{
    extract::{FromRef, FromRequestParts},
    http::{HeaderName, request::Parts},
};

use super::{auth::identity_error, cookie, error::ApiError};
use crate::identity::{Identity, Session, SessionToken};

const X_CSRF_TOKEN: HeaderName = HeaderName::from_static("x-csrf-token");

/// The signed-in back-office user of a request. Taking it as a handler argument is what makes a
/// route need a session: it reads the cookie, loads the live session, and on an unsafe method
/// checks the CSRF header. Without a live session the route answers 401 `E-110006`, and with a
/// wrong CSRF token 403 `E-110007`. The origin layer has already refused a cross-site request.
pub(super) struct Principal {
    pub(super) session: Session,
    pub(super) token: SessionToken,
}

impl<S> FromRequestParts<S> for Principal
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let token = cookie::token(&parts.headers).ok_or(ApiError::NotSignedIn)?;
        let session = Identity::from_ref(state)
            .session(&token)
            .await
            .map_err(identity_error)?
            .ok_or(ApiError::NotSignedIn)?;
        if !parts.method.is_safe() {
            let presented = parts
                .headers
                .get(&X_CSRF_TOKEN)
                .map(|value| value.as_bytes());
            if !presented.is_some_and(|presented| session.csrf_token.matches(presented)) {
                return Err(ApiError::CrossSiteRequest);
            }
        }
        Ok(Self { session, token })
    }
}
