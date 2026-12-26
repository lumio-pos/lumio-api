use std::time::Duration;

use sea_orm::{DbBackend, DbErr, Statement};

use super::{Job, JobError};
use crate::db::Database;

const INTERVAL: Duration = Duration::from_secs(3600);

// The pool's statement_timeout is 5 s, so one statement deletes a bounded batch.
const BATCH: i32 = 1000;

// The functions are in the migrations 20261220000003_job_purge_functions.sql,
// 20261220000004_sync_changes.sql, 20261220000023_push_alerts.sql,
// 20261224700001_create_platform_tables.sql and 20261226000002_add_platform_email_sign_in.sql. Password reset tokens are not here:
// identity_request_reset deletes the expired ones.
pub(super) fn jobs() -> Vec<Job> {
    vec![
        job("purge_credentials", &["identity_purge_credential"]),
        job(
            "purge_registrations",
            &[
                "identity_purge_pending_registration",
                "identity_purge_registration_failure",
            ],
        ),
        job("purge_enrolment_codes", &["identity_purge_enrolment_code"]),
        job("purge_invitations", &["identity_purge_invitation"]),
        job("purge_sync_tombstones", &["identity_purge_sync_change"]),
        job("purge_push", &["identity_purge_push"]),
        job("purge_platform_audit", &["identity_purge_platform_audit"]),
        job(
            "purge_platform_sign_ins",
            &[
                "identity_purge_platform_email_code",
                "identity_purge_platform_pending_sign_in",
            ],
        ),
    ]
}

fn job(name: &'static str, functions: &'static [&'static str]) -> Job {
    Job::new(name, INTERVAL, move |database| {
        Box::pin(async move {
            let mut rows = 0;
            for function in functions {
                rows += purge(&database, function).await?;
            }
            Ok(rows)
        })
    })
}

// Repeats until a batch is short, so every expired row goes in one run however many there are.
async fn purge(database: &Database, function: &str) -> Result<i64, JobError> {
    let mut total = 0;
    loop {
        let row = database
            .identity_call(Statement::from_sql_and_values(
                DbBackend::Postgres,
                format!("select {function}($1)"),
                [BATCH.into()],
            ))
            .await?
            .ok_or_else(|| DbErr::RecordNotFound(format!("{function} returned no row")))?;
        let deleted: i32 = row.try_get_by_index(0)?;
        total += i64::from(deleted);
        if deleted < BATCH {
            return Ok(total);
        }
    }
}
