use axum::{
    extract::{FromRef, FromRequestParts},
    http::request::Parts,
};

use crate::{
    api::{
        cookie,
        error::{ApiError, database_error},
        principal::X_CSRF_TOKEN,
    },
    identity::{CsrfToken, SessionToken},
    platform::{
        Console,
        audit::Actor,
        permission::{self, PlatformPermission},
        session::{self, PlatformSession},
    },
};

/// The signed-in member of the Lumio staff. Only the cookie of the console says who it is, so a
/// session cookie, an access token or a device credential of a tenant gets 401 `E-110006`. An unsafe
/// request without the CSRF token of the session gets 403 `E-110007`.
pub(super) struct PlatformPrincipal {
    pub(super) session: PlatformSession,
    #[allow(dead_code, reason = "`deletePlatformSession` reads it")]
    pub(super) token: SessionToken,
}

#[allow(dead_code, reason = "the routes after `getPlatformSession` call them")]
impl PlatformPrincipal {
    /// Who the log names for what the request does.
    pub(super) fn actor(&self) -> Actor<'_> {
        Actor {
            name: &self.session.name,
            staff_id: Some(self.session.id),
        }
    }

    /// Refuses with 403 `E-110011` a staff member whose role lacks the permission. A handler calls
    /// it before any other check.
    pub(super) fn require(&self, permission: PlatformPermission) -> Result<(), ApiError> {
        if permission::held(self.session.is_owner, &self.session.permissions)
            .contains(&permission.name())
        {
            Ok(())
        } else {
            Err(ApiError::PermissionDenied)
        }
    }
}

impl<S> FromRequestParts<S> for PlatformPrincipal
where
    S: Send + Sync,
    Option<Console>: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let console = Console::from_request_parts(parts, state).await?;
        let token = cookie::CONSOLE
            .token(&parts.headers)
            .ok_or(ApiError::NotSignedIn)?;
        let session = session::find(&console.database, &token)
            .await
            .map_err(database_error)?
            .ok_or(ApiError::NotSignedIn)?;
        let csrf_token = CsrfToken::from_stored(session.csrf_token.clone());
        let csrf_ok = parts.method.is_safe()
            || parts
                .headers
                .get(&X_CSRF_TOKEN)
                .is_some_and(|value| csrf_token.matches(value.as_bytes()));
        if csrf_ok {
            Ok(Self { session, token })
        } else {
            Err(ApiError::CrossSiteRequest)
        }
    }
}
