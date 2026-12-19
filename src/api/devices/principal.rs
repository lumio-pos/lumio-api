use axum::{
    extract::{FromRef, FromRequestParts},
    http::request::Parts,
};
use sea_orm::prelude::{TimeDateTimeWithTimeZone, Uuid};

use super::state::DeviceState;
use crate::{
    api::{
        bearer, cookie,
        error::{ApiError, identity_error},
    },
    identity::{DeviceAccessToken, Identity},
};

/// The cashier device of a request, found by its access token. A route that takes it answers 401
/// `E-110006` to a request without a live device token, to one that carries a cookie as well, and
/// to a web, owner-app or refresh token, which are no device token. The tenant, the outlet and the
/// device come from the credential, never from the request. Nothing about the device is cached,
/// so a revoke or a new enrolment applies at the next request. A route that serves a revoked
/// device must say so itself, and any other calls `ensure_not_revoked`.
pub struct DevicePrincipal {
    pub tenant_id: Uuid,
    pub outlet_id: Uuid,
    pub device_id: Uuid,
    /// The epoch of the enrolment the token was issued in.
    pub epoch: Uuid,
    pub state: DeviceState,
    /// The token was issued to a revoked device and is good for a push only.
    pub push_only: bool,
}

impl DevicePrincipal {
    /// Refuses a revoked device with 403 `E-170005`.
    pub fn ensure_not_revoked(&self) -> Result<(), ApiError> {
        if self.state == DeviceState::Revoked {
            Err(ApiError::DeviceRevoked)
        } else {
            Ok(())
        }
    }
}

impl<S> FromRequestParts<S> for DevicePrincipal
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        // A request with a cookie too has two claims to who it is, as in `Principal`.
        if cookie::token(&parts.headers).is_some() {
            return Err(ApiError::NotSignedIn);
        }
        let token = bearer::value(&parts.headers)
            .and_then(DeviceAccessToken::parse)
            .ok_or(ApiError::NotSignedIn)?;
        let session = Identity::from_ref(state)
            .device_session(&token)
            .await
            .map_err(identity_error)?
            .ok_or(ApiError::NotSignedIn)?;
        Ok(Self {
            tenant_id: session.tenant_id,
            outlet_id: session.outlet_id,
            device_id: session.device_id,
            epoch: session.epoch,
            state: DeviceState::of(
                session.revoked_at,
                session.last_contact_at,
                TimeDateTimeWithTimeZone::now_utc(),
            ),
            push_only: session.push_only,
        })
    }
}
