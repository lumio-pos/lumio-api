// The sign-in of the Lumio staff (`docs/contract/platform.md`): with the password and the code in one
// request, and the second step after a code by email. The password is checked between two
// transactions, because a hash takes long and the platform has one connection. Every code is checked
// under the lock of the staff row, so of two requests with one code the later one finds it used.

use std::net::IpAddr;

use sea_orm::{
    ConnectionTrait, DatabaseTransaction, DbBackend, DbErr, FromQueryResult, Statement, Value,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde::Serialize;
use serde_json::json;
use thiserror::Error;

use super::{
    Console,
    audit::{self, Actor},
    key::ConsoleKey,
    pending_sign_in,
    recovery::RecoveryCode,
    session::{self, PlatformSession},
    totp::{TotpCode, step_at},
};
use crate::{
    db::platform::PlatformDatabase,
    identity::{Email, Identity, IdentityError, Password, SessionToken},
};

const PASSWORD_STEP: &str = "password";

/// What a person sends to sign in with a password, and from where.
pub(crate) struct Attempt {
    pub email: Email,
    pub password: Password,
    /// The code as it was typed.
    pub code: String,
    pub client_address: IpAddr,
}

/// Checks the password and the code and starts a session, or refuses with none. The caller answers
/// every refusal alike. Each one costs a password check and runs the same statements, for an email
/// that nobody has as well, so the time of the answer does not tell them apart either.
pub(crate) async fn sign_in(
    console: &Console,
    identity: &Identity,
    attempt: Attempt,
) -> Result<Option<(SessionToken, PlatformSession)>, IdentityError> {
    let checked_hash = password_hash(&console.database, &attempt.email).await?;
    let password_ok = identity
        .verify_password(attempt.password, checked_hash.clone())
        .await?;

    let tx = console.database.begin().await?;
    let person = lock_person(
        &tx,
        "email = $1 and password_hash is not null",
        attempt.email.as_str().into(),
    )
    .await?;
    let factor = check_code(&tx, &console.key, person.as_ref(), &attempt.code).await?;
    // A new set-up link or a finished set-up since the check makes the checked hash an old one.
    let password_is_right = password_ok
        && person
            .as_ref()
            .is_some_and(|person| checked_hash == person.password_hash);
    match (person, factor) {
        (Some(person), Some(factor)) if password_is_right => {
            accept(tx, person, factor, PASSWORD_STEP, attempt.client_address)
                .await
                .map(Some)
        }
        (person, factor) => {
            let wrong = match (password_is_right, factor) {
                (true, _) => WrongPart::Code,
                (false, Some(_)) => WrongPart::Password,
                (false, None) => WrongPart::Both,
            };
            refuse(tx, person, wrong, PASSWORD_STEP, attempt.client_address).await?;
            Ok(None)
        }
    }
}

#[derive(Debug, Error)]
pub(crate) enum SecondStepError {
    #[error("no sign-in is under way")]
    NotUnderWay,
    #[error(transparent)]
    Database(#[from] DbErr),
    #[error(transparent)]
    Identity(#[from] IdentityError),
}

/// Checks the code of the person whose first step the token stands for and starts a session, or
/// refuses with none. A wrong code leaves the pending sign-in and counts as in `sign_in`.
pub(crate) async fn complete(
    console: &Console,
    token: &SessionToken,
    code: &str,
    client_address: IpAddr,
) -> Result<Option<(SessionToken, PlatformSession)>, SecondStepError> {
    let tx = console.database.begin().await?;
    let pending = pending_sign_in::find(&tx, token)
        .await?
        .ok_or(SecondStepError::NotUnderWay)?;
    let person = lock_person(
        &tx,
        "id = $1 and totp_seed is not null",
        pending.staff_id.into(),
    )
    .await?;
    // Another request with this cookie or a new set-up link can have ended it before the lock came.
    if pending_sign_in::find(&tx, token).await?.is_none() {
        return Err(SecondStepError::NotUnderWay);
    }
    let factor = check_code(&tx, &console.key, person.as_ref(), code).await?;
    match (person, factor) {
        (Some(person), Some(factor)) => {
            pending_sign_in::delete(&tx, token).await?;
            let session = accept(tx, person, factor, &pending.first_step, client_address).await?;
            Ok(Some(session))
        }
        (person, _) => {
            let first_step = &pending.first_step;
            refuse(tx, person, WrongPart::Code, first_step, client_address).await?;
            Ok(None)
        }
    }
}

/// The hash to check a password against. None for an unknown email and a person without a password.
async fn password_hash(
    database: &PlatformDatabase,
    email: &Email,
) -> Result<Option<String>, DbErr> {
    let tx = database.begin().await?;
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select password_hash from platform_staff where email = $1",
            [email.as_str().into()],
        ))
        .await?;
    tx.commit().await?;
    row.map_or(Ok(None), |row| row.try_get_by_index(0))
}

/// A member of the staff whose code can sign in now: the set-up is finished and no lock runs.
#[derive(FromQueryResult)]
struct Person {
    id: Uuid,
    name: String,
    password_hash: Option<String>,
    totp_seed: Vec<u8>,
    totp_last_step: i64,
}

async fn lock_person(
    tx: &DatabaseTransaction,
    condition: &'static str,
    value: Value,
) -> Result<Option<Person>, DbErr> {
    Person::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!(
            "select id, name::text as name, password_hash, totp_seed, totp_last_step
             from platform_staff
             where {condition} and (locked_until is null or locked_until <= now())
             for no key update"
        ),
        [value],
    ))
    .one(tx)
    .await
}

/// A second factor that is right for the person and was never used.
enum SecondFactor {
    /// The code of the authenticator app, with its step.
    Totp(i64),
    /// The hash of a recovery code.
    RecoveryCode(Vec<u8>),
}

/// What the typed code is, without using it up. None for a code that is wrong or was used.
async fn check_code(
    tx: &DatabaseTransaction,
    key: &ConsoleKey,
    person: Option<&Person>,
    typed: &str,
) -> Result<Option<SecondFactor>, DbErr> {
    if let Some(code) = TotpCode::parse(typed) {
        let now = step_at(TimeDateTimeWithTimeZone::now_utc().unix_timestamp());
        let step = person.and_then(|person| {
            key.totp_secret(person.id, &person.totp_seed).matching_step(
                &code,
                now,
                Some(person.totp_last_step),
            )
        });
        return Ok(step.map(SecondFactor::Totp));
    }
    let Some(code) = RecoveryCode::parse(typed) else {
        return Ok(None);
    };
    let staff_id = person.map(|person| person.id);
    let hash = key.recovery_hash(staff_id.unwrap_or_default(), &code);
    let unused = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select 1 from platform_recovery_code where staff_id = $1 and code_hash = $2",
            [staff_id.into(), hash.clone().into()],
        ))
        .await?;
    Ok(unused.map(|_| SecondFactor::RecoveryCode(hash)))
}

/// Uses the code up and starts the session.
async fn accept(
    tx: DatabaseTransaction,
    person: Person,
    factor: SecondFactor,
    first_step: &str,
    client_address: IpAddr,
) -> Result<(SessionToken, PlatformSession), IdentityError> {
    let (factor, step) = match factor {
        SecondFactor::Totp(step) => ("totp", Some(step)),
        SecondFactor::RecoveryCode(hash) => {
            tx.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "delete from platform_recovery_code where staff_id = $1 and code_hash = $2",
                [person.id.into(), hash.into()],
            ))
            .await?;
            ("recovery_code", None)
        }
    };
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "update platform_staff
         set failed_sign_ins = 0, locked_until = null,
             totp_last_step = coalesce($2, totp_last_step)
         where id = $1",
        [person.id.into(), step.into()],
    ))
    .await?;
    let session = session::create(&tx, person.id).await?;
    audit::record(
        &tx,
        Actor {
            name: &person.name,
            staff_id: Some(person.id),
        },
        "staff.sign_in",
        Some(json!({
            "clientAddress": client_address,
            "factor": factor,
            "firstStep": first_step,
        })),
    )
    .await?;
    // It waits for the disk, unlike a refusal: after a crash the code must still be used.
    tx.commit().await?;
    Ok(session)
}

/// What was wrong in a refused sign-in, as the log names it.
#[derive(PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum WrongPart {
    Password,
    Code,
    Both,
}

/// Writes the entry of a refused sign-in and counts it towards the lock, in one statement. With no
/// person the statement runs too and finds nobody.
async fn refuse(
    tx: DatabaseTransaction,
    person: Option<Person>,
    wrong: WrongPart,
    first_step: &str,
    client_address: IpAddr,
) -> Result<(), DbErr> {
    // Only a write waits for the disk at the commit, which would show that there is an account. A
    // crash that takes the last counts with it costs nothing.
    tx.execute_unprepared("set local synchronous_commit = off")
        .await?;
    // Whoever knows only the email gets both parts wrong. That counts nothing, or it would lock the
    // person out, and at most 5 such entries are written in 15 minutes, or it would fill the log.
    let counted = i32::from(wrong != WrongPart::Both);
    let locked = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "with refused as (
                 update platform_staff
                 set failed_sign_ins =
                         case when locked_until is null then failed_sign_ins else 0 end + $2,
                     locked_until = case
                         when locked_until is null and failed_sign_ins + $2 >= 5
                         then now() + interval '15 minutes'
                     end
                 where id = $1
                 returning id, name, locked_until
             ), entry as (
                 insert into platform_audit (actor, action, staff_id, details)
                 select name, 'staff.sign_in_failed', id, $3::text::jsonb
                 from refused
                 where $2 = 1 or (
                     select count(*) < 5 from platform_audit
                     where at > now() - interval '15 minutes' and staff_id = $1
                         and action = 'staff.sign_in_failed' and details ->> 'factor' = 'both'
                 )
             )
             select id from refused where locked_until is not null",
            [
                person.map(|person| person.id).into(),
                counted.into(),
                json!({
                    "clientAddress": client_address,
                    "factor": wrong,
                    "firstStep": first_step,
                })
                .to_string()
                .into(),
            ],
        ))
        .await?;
    // Before the commit: a client that hangs up ends the request wherever it waits, and a lock
    // without this line alerts nobody.
    if let Some(row) = locked {
        let staff_id: Uuid = row.try_get_by_index(0)?;
        tracing::error!(
            %staff_id,
            "a staff account of the console is locked for 15 minutes after 5 sign-ins with one right factor"
        );
    }
    tx.commit().await
}
