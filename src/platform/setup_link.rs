use rand::{
    TryRng,
    rngs::{SysError, SysRng},
};
use sea_orm::{
    ConnectionTrait, DbBackend, DbErr, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use thiserror::Error;

use crate::{config::WebOrigin, identity::SetupToken};

pub(crate) const SETUP_LINK_HOURS: u32 = 24;

const TOTP_SEED_BYTES: usize = 32;

pub(crate) struct NewSetupLink {
    pub token: SetupToken,
    pub expires_at: TimeDateTimeWithTimeZone,
}

#[derive(Debug, Error)]
pub(crate) enum SetupLinkError {
    #[error("the operating system gave no random bytes: {0}")]
    Random(#[from] SysError),
    #[error(transparent)]
    Database(#[from] DbErr),
}

/// Ends every access of the person and gives them one new link. The caller holds the lock on the
/// staff row, so a sign-in that is under way cannot leave a session behind.
pub(crate) async fn replace(
    tx: &impl ConnectionTrait,
    staff_id: Uuid,
) -> Result<NewSetupLink, SetupLinkError> {
    for sql in [
        "update platform_staff
         set password_hash = null, totp_seed = null, totp_last_step = null, failed_sign_ins = 0,
             locked_until = null
         where id = $1",
        "delete from platform_session where staff_id = $1",
        "delete from platform_recovery_code where staff_id = $1",
    ] {
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [staff_id.into()],
        ))
        .await?;
    }

    let token = SetupToken::generate()?;
    let mut totp_seed = vec![0; TOTP_SEED_BYTES];
    SysRng.try_fill_bytes(&mut totp_seed)?;
    let expires_at = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "insert into platform_setup_link (staff_id, token_hash, totp_seed, expires_at)
             values ($1, $2, $3, now() + make_interval(hours => $4::integer))
             on conflict (staff_id) do update
                 set token_hash = excluded.token_hash, totp_seed = excluded.totp_seed,
                     expires_at = excluded.expires_at
             returning expires_at",
            [
                staff_id.into(),
                token.hash().into(),
                totp_seed.into(),
                SETUP_LINK_HOURS.into(),
            ],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("the set-up link was not written".to_owned()))?
        .try_get_by_index(0)?;
    Ok(NewSetupLink { token, expires_at })
}

/// `<origin>/setup#token=<token>`, built here and nowhere else. The token is in the fragment, which
/// a browser sends to no server.
pub(crate) fn url(console_origin: &WebOrigin, token: &SetupToken) -> String {
    format!("{}/setup#token={}", console_origin.as_str(), token.as_str())
}
