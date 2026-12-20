use axum::{
    extract::{FromRef, FromRequestParts},
    http::request::Parts,
};

use crate::{
    api::{
        bearer, cookie,
        error::{ApiError, identity_error},
    },
    identity::{DeviceAccessToken, DeviceSession, Identity},
};

/// The cashier device that sends its access token as a bearer token. A token that is unknown,
/// expired or of an epoch the device has left gets 401 `E-110006`, so the till refreshes it. A
/// device that is revoked gets 403 `E-170005`. The device row is read on every request, so a
/// revoke takes effect with the next one, not when the token ends.
pub(in crate::api) struct DevicePrincipal {
    pub(in crate::api) session: DeviceSession,
}

impl<S> FromRequestParts<S> for DevicePrincipal
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        // A request with a cookie and a bearer token has two claims to who it is, and is refused
        // as it is for a user (`principal.rs`).
        let (None, Some(raw)) = (cookie::token(&parts.headers), bearer::value(&parts.headers))
        else {
            return Err(ApiError::NotSignedIn);
        };
        let token = DeviceAccessToken::parse(raw).ok_or(ApiError::NotSignedIn)?;
        let session = Identity::from_ref(state)
            .find_device_session(&token)
            .await
            .map_err(identity_error)?
            .ok_or(ApiError::NotSignedIn)?;
        if session.revoked_at.is_some() {
            return Err(ApiError::DeviceRevoked);
        }
        Ok(Self { session })
    }
}
