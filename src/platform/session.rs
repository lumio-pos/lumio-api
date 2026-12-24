use sea_orm::{
    ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};

use crate::{
    db::platform::PlatformDatabase,
    identity::{CsrfToken, IdentityError, SessionToken},
};

/// The signed-in member of the Lumio staff. The person and the role are read afresh for every
/// request, so a change of either applies at the next one.
#[derive(FromQueryResult)]
pub(crate) struct PlatformSession {
    pub id: Uuid,
    pub name: String,
    pub email: String,
    pub role_id: Uuid,
    pub role_name: String,
    pub is_owner: bool,
    /// The names the role lists. `permission::held` says what it holds.
    pub permissions: Vec<String>,
    pub csrf_token: String,
    pub idle_expires_at: TimeDateTimeWithTimeZone,
    pub expires_at: TimeDateTimeWithTimeZone,
}

/// The live session of a token, or none. Expiry is judged by the database clock. Finding it moves
/// the idle limit to 30 minutes ahead, written at most once a minute.
pub(crate) async fn find(
    database: &PlatformDatabase,
    token: &SessionToken,
) -> Result<Option<PlatformSession>, DbErr> {
    let tx = database.begin().await?;
    // A statement of its own: it can wait for a transaction that ends the session, and the select
    // after it then sees that end.
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "update platform_session
         set idle_expires_at = least(now() + interval '30 minutes', expires_at)
         where token_hash = $1 and idle_expires_at > now() and expires_at > now()
             and idle_expires_at < least(now() + interval '29 minutes', expires_at)",
        [token.hash().into()],
    ))
    .await?;
    let session = find_in(&tx, token).await?;
    tx.commit().await?;
    Ok(session)
}

async fn find_in(
    tx: &impl ConnectionTrait,
    token: &SessionToken,
) -> Result<Option<PlatformSession>, DbErr> {
    PlatformSession::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select s.id, s.name::text as name, s.email, r.id as role_id, r.name::text as role_name,
             r.is_owner, r.permissions, c.csrf_token, c.idle_expires_at, c.expires_at
         from platform_session c
         join platform_staff s on s.id = c.staff_id
         join platform_role r on r.id = s.role_id
         where c.token_hash = $1 and c.idle_expires_at > now() and c.expires_at > now()",
        [token.hash().into()],
    ))
    .one(tx)
    .await
}

/// Ends the session of a token and says whether it was still there. Other sessions of the person
/// stay.
pub(crate) async fn delete(tx: &impl ConnectionTrait, token: &SessionToken) -> Result<bool, DbErr> {
    let deleted = tx
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "delete from platform_session where token_hash = $1",
            [token.hash().into()],
        ))
        .await?;
    Ok(deleted.rows_affected() > 0)
}

/// Starts a session of the person and removes those of theirs that have ended. The caller holds the
/// lock on the staff row, so a new set-up link ends this session or stops the sign-in. The session
/// is read back before the commit: a read that fails after it would have used the code up for
/// nothing.
pub(crate) async fn create(
    tx: &impl ConnectionTrait,
    staff_id: Uuid,
) -> Result<(SessionToken, PlatformSession), IdentityError> {
    let token = SessionToken::generate()?;
    let csrf_token = CsrfToken::generate()?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "delete from platform_session
         where staff_id = $1 and (idle_expires_at <= now() or expires_at <= now())",
        [staff_id.into()],
    ))
    .await?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "insert into platform_session (token_hash, staff_id, csrf_token, idle_expires_at, expires_at)
         values ($1, $2, $3, now() + interval '30 minutes', now() + interval '8 hours')",
        [
            token.hash().into(),
            staff_id.into(),
            csrf_token.as_str().into(),
        ],
    ))
    .await?;
    let session = find_in(tx, &token)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("the session was not written".to_owned()))?;
    Ok((token, session))
}
