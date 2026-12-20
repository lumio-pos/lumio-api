use axum::{
    extract::{FromRef, FromRequestParts},
    http::{HeaderName, request::Parts},
};

use super::{
    bearer, cookie,
    error::{ApiError, identity_error},
};
use crate::{
    identity::{AppAccessToken, Identity, Session, SessionToken},
    permission::Permission,
};

const X_CSRF_TOKEN: HeaderName = HeaderName::from_static("x-csrf-token");

/// The one credential a request carries.
pub(super) enum Credential {
    Cookie(SessionToken),
    Bearer(AppAccessToken),
}

/// The signed-in user by the session cookie or by an owner-app access token. The owner app is
/// read-only at launch (`CLAUDE.md`, "Fixed"), so only reads it makes and `deleteSession` take
/// this, never another write. Without a live session the route answers 401 `E-110006`, and with a
/// wrong CSRF token on a cookie 403 `E-110007`. A bearer token needs no CSRF token. The origin
/// layer has already refused a cross-site request.
pub(super) struct AnyPrincipal {
    pub(super) session: Session,
    pub(super) credential: Credential,
}

/// The signed-in back-office user of a request that carries the session cookie. A bearer token
/// gets 401 `E-110006`. Every route takes this one unless the owner app calls it.
pub(super) struct Principal {
    pub(super) session: Session,
    pub(super) token: SessionToken,
}

impl AnyPrincipal {
    /// Refuses with 403 `E-110011` a caller whose role lacks the permission. A handler calls it
    /// before any other check, so a caller without the permission learns nothing about a record.
    pub(super) fn require(&self, permission: Permission) -> Result<(), ApiError> {
        require(&self.session, permission)
    }
}

impl Principal {
    /// As `AnyPrincipal::require`.
    pub(super) fn require(&self, permission: Permission) -> Result<(), ApiError> {
        require(&self.session, permission)
    }

    /// Refuses with 403 `E-180002` a caller who does not work in all outlets. A write that reaches
    /// every outlet of the tenant needs it.
    pub(super) fn require_all_outlets(&self) -> Result<(), ApiError> {
        if self.session.has_all_outlets {
            Ok(())
        } else {
            Err(ApiError::OutletOutOfScope)
        }
    }
}

// The Owner role holds every permission in its session, even one added after its list was stored.
pub(super) fn require(session: &Session, permission: Permission) -> Result<(), ApiError> {
    if session
        .permissions
        .iter()
        .any(|held| held == permission.name())
    {
        Ok(())
    } else {
        Err(ApiError::PermissionDenied)
    }
}

impl<S> FromRequestParts<S> for AnyPrincipal
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let credential = credential(parts)?;
        let session = match &credential {
            Credential::Cookie(token) => cookie_session(parts, state, token).await?,
            Credential::Bearer(token) => Identity::from_ref(state)
                .app_session(token)
                .await
                .map_err(identity_error)?
                .ok_or(ApiError::NotSignedIn)?,
        };
        Ok(Self {
            session,
            credential,
        })
    }
}

impl<S> FromRequestParts<S> for Principal
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let Credential::Cookie(token) = credential(parts)? else {
            return Err(ApiError::NotSignedIn);
        };
        let session = cookie_session(parts, state, &token).await?;
        Ok(Self { session, token })
    }
}

// A request with both a cookie and a bearer token has two claims to who it is, and picking one
// would let a stray header or cookie decide, so it is refused like a request with neither.
fn credential(parts: &Parts) -> Result<Credential, ApiError> {
    match (cookie::token(&parts.headers), bearer::value(&parts.headers)) {
        (Some(token), None) => Ok(Credential::Cookie(token)),
        (None, Some(raw)) => AppAccessToken::parse(raw)
            .map(Credential::Bearer)
            .ok_or(ApiError::NotSignedIn),
        _ => Err(ApiError::NotSignedIn),
    }
}

// Only a cookie is sent by the browser by itself, so only a cookie session needs the CSRF token.
async fn cookie_session<S>(
    parts: &Parts,
    state: &S,
    token: &SessionToken,
) -> Result<Session, ApiError>
where
    Identity: FromRef<S>,
{
    let session = Identity::from_ref(state)
        .session(token)
        .await
        .map_err(identity_error)?
        .ok_or(ApiError::NotSignedIn)?;
    let csrf_ok = parts.method.is_safe()
        || parts.headers.get(&X_CSRF_TOKEN).is_some_and(|value| {
            session
                .csrf_token
                .as_ref()
                .is_some_and(|csrf| csrf.matches(value.as_bytes()))
        });
    if csrf_ok {
        Ok(session)
    } else {
        Err(ApiError::CrossSiteRequest)
    }
}
