use std::net::IpAddr;

use rand::{
    TryRng,
    rngs::{SysError, SysRng},
};
use sea_orm::{
    ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde_json::json;
use thiserror::Error;

use super::{
    audit::{self, Actor},
    session,
};
use crate::{
    config::WebOrigin,
    identity::{IdentityError, SessionToken, SetupToken},
};

pub(crate) const SETUP_LINK_HOURS: u32 = 24;
const TOTP_SEED_BYTES: usize = 32;

pub(crate) struct NewSetupLink {
    pub token: SetupToken,
    pub expires_at: TimeDateTimeWithTimeZone,
}

#[derive(Debug, Error)]
pub enum SetupLinkError {
    #[error("the operating system gave no random bytes: {0}")]
    Random(#[from] SysError),
    #[error(transparent)]
    Database(#[from] DbErr),
}

/// Ends every access of the person and gives them one new link. A trigger on the link ends the email
/// codes and the pending sign-ins. The caller holds the lock on the Owner role, so two changes at a
/// time cannot leave the console without an Owner, and then the lock on the staff row, so a sign-in
/// that is under way cannot leave a session behind.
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

/// What the page of a link shows. The secret of the second factor comes from the seed.
#[derive(FromQueryResult)]
pub(crate) struct StartedSetup {
    pub staff_id: Uuid,
    pub name: String,
    pub email: String,
    pub totp_seed: Vec<u8>,
    pub expires_at: TimeDateTimeWithTimeZone,
}

/// Gives a live link a new seed, so a secret that an earlier opening showed is worth nothing. None
/// when the link is unknown, used, replaced or has ended.
pub(crate) async fn start(
    tx: &impl ConnectionTrait,
    token: &SetupToken,
) -> Result<Option<StartedSetup>, SetupLinkError> {
    let mut totp_seed = vec![0; TOTP_SEED_BYTES];
    SysRng.try_fill_bytes(&mut totp_seed)?;
    let started = StartedSetup::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "with link as (
             update platform_setup_link set totp_seed = $2
             where token_hash = $1 and expires_at > now()
             returning staff_id, totp_seed, expires_at
         )
         select link.staff_id, s.name::text as name, s.email, link.totp_seed, link.expires_at
         from link join platform_staff s on s.id = link.staff_id",
        [token.hash().into(), totp_seed.into()],
    ))
    .one(tx)
    .await?;
    Ok(started)
}

/// A link that can still finish a set-up.
#[derive(FromQueryResult)]
pub(crate) struct LiveLink {
    pub staff_id: Uuid,
    pub totp_seed: Vec<u8>,
}

/// The live link of a token. None in the cases of `start`.
pub(crate) async fn find_live(
    tx: &impl ConnectionTrait,
    token: &SetupToken,
) -> Result<Option<LiveLink>, DbErr> {
    LiveLink::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select staff_id, totp_seed from platform_setup_link
         where token_hash = $1 and expires_at > now()",
        [token.hash().into()],
    ))
    .one(tx)
    .await
}

/// The access that a set-up gives, next to the seed of its link.
pub(crate) struct NewAccess {
    /// None for a person who signs in without one.
    pub password_hash: Option<String>,
    /// The step of the code that finished the set-up. That code counts as used.
    pub totp_step: i64,
    pub recovery_hashes: Vec<Vec<u8>>,
}

/// Uses the link up, stores the access, records it and starts a session. The seed is the one that
/// the code was checked against and not the one a later opening wrote. None when the link was used,
/// replaced or ended since `link` was read. The lock on the staff row comes first, as in `replace`,
/// so of a set-up and a new link at the same moment one waits for the other.
pub(crate) async fn finish(
    tx: &impl ConnectionTrait,
    token: &SetupToken,
    link: LiveLink,
    access: NewAccess,
    client_address: IpAddr,
) -> Result<Option<SessionToken>, IdentityError> {
    let Some(person) = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select name::text from platform_staff where id = $1 for no key update",
            [link.staff_id.into()],
        ))
        .await?
    else {
        return Ok(None);
    };
    let used_up = tx
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "delete from platform_setup_link
             where staff_id = $1 and token_hash = $2 and expires_at > now()",
            [link.staff_id.into(), token.hash().into()],
        ))
        .await?;
    if used_up.rows_affected() == 0 {
        return Ok(None);
    }

    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "update platform_staff set password_hash = $2, totp_seed = $3, totp_last_step = $4
         where id = $1",
        [
            link.staff_id.into(),
            access.password_hash.into(),
            link.totp_seed.into(),
            access.totp_step.into(),
        ],
    ))
    .await?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "insert into platform_recovery_code (staff_id, code_hash) select $1, unnest($2::bytea[])",
        [link.staff_id.into(), access.recovery_hashes.into()],
    ))
    .await?;
    let name: String = person.try_get_by_index(0)?;
    audit::record(
        tx,
        Actor {
            name: &name,
            staff_id: Some(link.staff_id),
        },
        "staff.set_up",
        Some(json!({"clientAddress": client_address, "factor": "totp"})),
    )
    .await?;
    let (session, _) = session::create(tx, link.staff_id).await?;
    Ok(Some(session))
}

/// `<origin>/setup#token=<token>`, built here and nowhere else. The token is in the fragment, which
/// a browser sends to no server.
pub(crate) fn url(console_origin: &WebOrigin, token: &SetupToken) -> String {
    format!("{}/setup#token={}", console_origin.as_str(), token.as_str())
}
