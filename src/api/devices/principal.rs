use axum::{
    extract::{FromRef, FromRequestParts},
    http::request::Parts,
};
use sea_orm::{EntityTrait, prelude::TimeDateTimeWithTimeZone};

use super::DRAIN_WINDOW;
use crate::{
    api::{
        bearer, cookie,
        error::{ApiError, database_error, identity_error},
    },
    db::{TenantTx, entity::device},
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
        let session = find_session(parts, state).await?;
        if session.revoked_at.is_some() {
            return Err(ApiError::DeviceRevoked);
        }
        Ok(Self { session })
    }
}

/// The device of the bearer token, revoked or not. A request with a cookie and a bearer token has
/// two claims to who it is, and is refused as it is for a user (`principal.rs`).
pub(in crate::api) async fn find_session<S>(
    parts: &Parts,
    state: &S,
) -> Result<DeviceSession, ApiError>
where
    Identity: FromRef<S>,
{
    let (None, Some(raw)) = (
        cookie::BACK_OFFICE.token(&parts.headers),
        bearer::value(&parts.headers),
    ) else {
        return Err(ApiError::NotSignedIn);
    };
    let token = DeviceAccessToken::parse(raw).ok_or(ApiError::NotSignedIn)?;
    Identity::from_ref(state)
        .find_device_session(&token)
        .await
        .map_err(identity_error)?
        .ok_or(ApiError::NotSignedIn)
}

/// The device of `session` as it is now. The credential was read before the transaction, so an
/// enrolment that committed in between is found here and gets 401 `E-110006`, and a revoke gets 403
/// `E-170005`. A device that is locked for being offline too long passes, because it is online now.
pub(in crate::api) async fn usable_device(
    tx: &TenantTx,
    session: &DeviceSession,
) -> Result<device::Model, ApiError> {
    let row = device::Entity::find_by_id((tx.tenant_id(), session.device_id))
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::NotSignedIn)?;
    if row.epoch != session.epoch {
        return Err(ApiError::NotSignedIn);
    }
    if row.revoked_at.is_some() {
        return Err(ApiError::DeviceRevoked);
    }
    Ok(row)
}

/// Whether a device may no longer push: it is revoked and has confirmed an empty queue, or the
/// window after the revoke is over. The same rule is in `identity_refresh_device_credential`, so a
/// device that cannot push cannot refresh either.
pub(in crate::api) fn push_closed(
    revoked_at: Option<TimeDateTimeWithTimeZone>,
    drained_at: Option<TimeDateTimeWithTimeZone>,
    now: TimeDateTimeWithTimeZone,
) -> bool {
    revoked_at.is_some_and(|revoked_at| drained_at.is_some() || revoked_at + DRAIN_WINDOW <= now)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use sea_orm::prelude::TimeDateTimeWithTimeZone;

    use super::{DRAIN_WINDOW, push_closed};

    #[test]
    fn a_revoked_device_pushes_until_it_drains_or_the_window_ends() {
        let now = TimeDateTimeWithTimeZone::now_utc();
        let revoked = |ago: Duration| Some(now - ago);
        assert!(!push_closed(None, None, now));
        assert!(!push_closed(revoked(Duration::from_secs(60)), None, now));
        assert!(!push_closed(
            revoked(DRAIN_WINDOW - Duration::from_secs(1)),
            None,
            now
        ));
        assert!(push_closed(revoked(DRAIN_WINDOW), None, now));
        assert!(push_closed(
            revoked(Duration::from_secs(60)),
            Some(now),
            now
        ));
    }
}
