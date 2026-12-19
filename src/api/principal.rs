use axum::{
    extract::{FromRef, FromRequestParts},
    http::{HeaderName, request::Parts},
};

use super::{
    bearer, cookie,
    error::{ApiError, identity_error},
};
use crate::identity::{AppAccessToken, Identity, Session, SessionToken};

const X_CSRF_TOKEN: HeaderName = HeaderName::from_static("x-csrf-token");

/// The one credential a request carries.
pub(super) enum Credential {
    Cookie(SessionToken),
    Bearer(AppAccessToken),
}

/// The signed-in user of a request, by the session cookie or by an app access token. The handler
/// argument is what makes a route need a session, and its type is where a route says which kinds
/// it takes: `Principal` takes both, `WebPrincipal` only the cookie. Without a live session the
/// route answers 401 `E-110006`, and with a wrong CSRF token on a cookie 403 `E-110007`. A bearer
/// token needs no CSRF token. The origin layer has already refused a cross-site request.
pub(super) struct Principal {
    pub(super) session: Session,
    pub(super) credential: Credential,
}

/// The signed-in user of a request that carries the session cookie. A bearer token gets 401
/// `E-110006`, as the routes that only the web back office may call require.
pub(super) struct WebPrincipal {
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

impl<S> FromRequestParts<S> for WebPrincipal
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
