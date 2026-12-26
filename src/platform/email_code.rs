// The first step of the sign-in with a code by email (`docs/contract/platform.md`, "Email code").

use rand::rngs::SysError;
use sea_orm::{
    ConnectionTrait, DbBackend, DbErr, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};

use super::{Console, pending_sign_in};
use crate::{
    db::platform::PlatformDatabase,
    identity::{
        Email, IdentityError, SessionToken,
        enrolment_code::{normalise, random_symbols},
    },
};

pub(crate) const CODE_MINUTES: u32 = 10;

/// The code of an email. It has the symbols of a recovery code and is read like one. Only its hash
/// under the server key is stored (`ConsoleKey::email_code_hash`). It has no `Debug`, so no log
/// line can print it.
pub struct EmailCode(String);

impl EmailCode {
    pub(crate) fn generate() -> Result<Self, SysError> {
        random_symbols().map(Self)
    }

    /// The code a person typed, or none when it cannot be one of ours.
    pub(crate) fn parse(typed: &str) -> Option<Self> {
        normalise(typed).map(Self)
    }

    /// The 10 symbols without a hyphen, which is the form that is hashed.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// `XXX-XXXX-XXX`. A recovery code has other groups, so nobody takes one for the other.
    pub(crate) fn shown(&self) -> String {
        let code = &self.0;
        format!("{}-{}-{}", &code[..3], &code[3..7], &code[7..])
    }
}

/// A stored code that has to go out by email.
pub(crate) struct NewCode {
    pub id: Uuid,
    pub code: EmailCode,
}

/// Makes a code for the person with the address, or none when nobody with access has it or a limit
/// says no. The caller answers both alike, and both run the same statements.
pub(crate) async fn create(
    console: &Console,
    email: &Email,
) -> Result<Option<NewCode>, IdentityError> {
    let code = EmailCode::generate()?;
    let tx = console.database.begin().await?;
    // Only a new code writes, and a commit that waits for the disk would show that there is one.
    tx.execute_unprepared("set local synchronous_commit = off")
        .await?;
    // A statement of its own, so the next one sees the code of a request that held the lock before.
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select pg_advisory_xact_lock(hashtextextended('platform_email_code:' || $1::text, 0))",
        [email.as_str().into()],
    ))
    .await?;
    // The lock on the staff row makes a new set-up link and a new code wait for each other, so the
    // link leaves no code behind.
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "with person as (
                 select id from platform_staff
                 where email = $1 and totp_seed is not null
                 for share
             ), earlier as (
                 select count(*) filter (where not is_unsent) as sent,
                     count(*) filter (
                         where ended_at is null and created_at > now() - interval '5 minutes'
                     ) as live,
                     count(*) filter (
                         where is_unsent and created_at > now() - interval '1 minute'
                     ) as unsent
                 from platform_email_code
                 where staff_id = (select id from person)
                     and created_at > now() - interval '24 hours'
             ), code as (
                 insert into platform_email_code (staff_id, code_hash, expires_at)
                 select person.id, $2, now() + make_interval(mins => $3::integer)
                 from person, earlier
                 where sent < 30 and live = 0 and unsent = 0
                 returning id, staff_id
             )
             select code.id, code.staff_id, sent = 29 from code, earlier",
            [
                email.as_str().into(),
                console.key.email_code_hash(email, &code).into(),
                CODE_MINUTES.into(),
            ],
        ))
        .await?;
    let new_code = match row {
        Some(row) => {
            if row.try_get_by_index(2)? {
                let staff_id: Uuid = row.try_get_by_index(1)?;
                tracing::error!(
                    %staff_id,
                    "a staff account of the console got 30 sign-in codes by email in 24 hours and gets no more for now"
                );
            }
            Some(NewCode {
                id: row.try_get_by_index(0)?,
                code,
            })
        }
        None => None,
    };
    tx.commit().await?;
    Ok(new_code)
}

/// Ends a code whose email did not go out. It does not count as an email any more.
pub(crate) async fn mark_unsent(database: &PlatformDatabase, id: Uuid) -> Result<(), DbErr> {
    let tx = database.begin().await?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "update platform_email_code set is_unsent = true, ended_at = coalesce(ended_at, now())
         where id = $1",
        [id.into()],
    ))
    .await?;
    tx.commit().await
}

/// Checks a typed code and makes a pending sign-in in place of the one that `replaced` names. None
/// for a wrong code, an address that nobody with access has and a text that cannot be a code, which
/// all run the same statements.
pub(crate) async fn confirm(
    console: &Console,
    email: &Email,
    typed: &str,
    replaced: Option<SessionToken>,
) -> Result<Option<(SessionToken, TimeDateTimeWithTimeZone)>, IdentityError> {
    let hash = EmailCode::parse(typed).map(|code| console.key.email_code_hash(email, &code));
    let tx = console.database.begin().await?;
    let staff_id: Option<Uuid> = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select id from platform_staff
             where email = $1 and totp_seed is not null
             for no key update",
            [email.as_str().into()],
        ))
        .await?
        .map(|row| row.try_get_by_index(0))
        .transpose()?;
    let live = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select 1 from platform_email_code
             where staff_id = $1 and code_hash = $2 and ended_at is null and expires_at > now()
             limit 1",
            [staff_id.into(), hash.into()],
        ))
        .await?;
    let (Some(staff_id), Some(_)) = (staff_id, live) else {
        // The lock is a write, so a commit would wait for the disk and show that there is an
        // account. A rollback does not wait.
        tx.rollback().await?;
        return Ok(None);
    };
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "update platform_email_code set ended_at = now() where staff_id = $1 and ended_at is null",
        [staff_id.into()],
    ))
    .await?;
    if let Some(replaced) = replaced {
        pending_sign_in::delete(&tx, &replaced).await?;
    }
    let pending = pending_sign_in::create(&tx, staff_id, "email").await?;
    tx.commit().await?;
    Ok(Some(pending))
}
