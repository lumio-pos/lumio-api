// A sign-in between its two steps (`docs/contract/platform.md`, "The state between the two steps").
// The browser holds only the token.

use sea_orm::{
    ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};

use crate::identity::{IdentityError, SessionToken};

/// Whose second step is missing.
#[derive(FromQueryResult)]
pub(super) struct PendingSignIn {
    pub staff_id: Uuid,
    /// As the log names it.
    pub first_step: String,
}

/// Starts one for the person whose first step was right, and says when it ends. The caller holds
/// the lock on the staff row, so a new set-up link ends it or stops the first step.
pub(super) async fn create(
    tx: &impl ConnectionTrait,
    staff_id: Uuid,
    first_step: &str,
) -> Result<(SessionToken, TimeDateTimeWithTimeZone), IdentityError> {
    let token = SessionToken::generate()?;
    let expires_at = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "insert into platform_pending_sign_in (token_hash, staff_id, first_step, expires_at)
             values ($1, $2, $3, now() + interval '10 minutes')
             returning expires_at",
            [token.hash().into(), staff_id.into(), first_step.into()],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("the pending sign-in was not written".to_owned()))?
        .try_get_by_index(0)?;
    Ok((token, expires_at))
}

/// The live one of a token, or none.
pub(super) async fn find(
    tx: &impl ConnectionTrait,
    token: &SessionToken,
) -> Result<Option<PendingSignIn>, DbErr> {
    PendingSignIn::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select staff_id, first_step from platform_pending_sign_in
         where token_hash = $1 and expires_at > now()",
        [token.hash().into()],
    ))
    .one(tx)
    .await
}

pub(super) async fn delete(tx: &impl ConnectionTrait, token: &SessionToken) -> Result<(), DbErr> {
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "delete from platform_pending_sign_in where token_hash = $1",
        [token.hash().into()],
    ))
    .await?;
    Ok(())
}
