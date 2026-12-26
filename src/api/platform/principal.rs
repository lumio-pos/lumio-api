use axum::{
    extract::{FromRef, FromRequestParts},
    http::request::Parts,
};
use sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement};

use crate::{
    api::{
        cookie,
        error::{ApiError, database_error},
        principal::X_CSRF_TOKEN,
    },
    db::platform::PlatformDatabase,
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
    pub(super) token: SessionToken,
}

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
        if holds(self.session.is_owner, &self.session.permissions, permission) {
            Ok(())
        } else {
            Err(ApiError::PermissionDenied)
        }
    }

    /// Refuses with 403 `E-110011` a staff member who is not an Owner. Staff and roles belong to the
    /// Owner role alone, so no permission names them. A handler calls it before any other check.
    pub(super) fn require_owner(&self) -> Result<(), ApiError> {
        if self.session.is_owner {
            Ok(())
        } else {
            Err(ApiError::PermissionDenied)
        }
    }

    /// Begins the transaction of a write that belongs to the Owner role, as `begin_write` does. A
    /// person who is no Owner any more gets 403 `E-110011`.
    pub(super) async fn begin_owner_write(
        &self,
        database: &PlatformDatabase,
    ) -> Result<DatabaseTransaction, ApiError> {
        let (tx, is_owner) = self.begin_write(database, &[]).await?;
        if is_owner {
            Ok(tx)
        } else {
            Err(ApiError::PermissionDenied)
        }
    }

    /// Begins the transaction of a write that needs the permissions, and tells whether the person is
    /// an Owner. It locks the row of the Owner role first, as every write to staff and roles does,
    /// so such writes run one after the other. The session was read before that lock and before the
    /// body came, so it is read again under the lock: one that has ended by then gets 401
    /// `E-110006`, and a person whose role lacks a permission by then 403 `E-110011`. Expiry is
    /// judged at that read, because `now()` is from before the wait for the lock. A sign-out after
    /// the read waits for the commit. A removal and a new set-up link end the sessions of the
    /// person, so they need no check of their own.
    pub(super) async fn begin_write(
        &self,
        database: &PlatformDatabase,
        permissions: &[PlatformPermission],
    ) -> Result<(DatabaseTransaction, bool), ApiError> {
        let tx = database.begin().await.map_err(database_error)?;
        tx.execute_unprepared("select from platform_role where is_owner for no key update")
            .await
            .map_err(database_error)?;
        let role = tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select r.is_owner, r.permissions
                 from platform_session c
                 join platform_staff s on s.id = c.staff_id
                 join platform_role r on r.id = s.role_id
                 where c.token_hash = $1 and c.idle_expires_at > statement_timestamp()
                     and c.expires_at > statement_timestamp()
                 for share of s for key share of c",
                [self.token.hash().into()],
            ))
            .await
            .map_err(database_error)?
            .ok_or(ApiError::NotSignedIn)?;
        let is_owner = role.try_get("", "is_owner").map_err(database_error)?;
        let listed: Vec<String> = role.try_get("", "permissions").map_err(database_error)?;
        if permissions
            .iter()
            .all(|&needed| holds(is_owner, &listed, needed))
        {
            Ok((tx, is_owner))
        } else {
            Err(ApiError::PermissionDenied)
        }
    }
}

fn holds(is_owner: bool, listed: &[String], needed: PlatformPermission) -> bool {
    permission::held(is_owner, listed).contains(&needed.name())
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
