// The two jobs of the push alerts of the owner app (`docs/contract/reports-owner-app.md`,
// "registerPushToken"). One sends what the outbox holds, one raises the alert of a device that went
// silent. The events of shifts and stock write their own outbox rows when they happen
// (`crate::push::enqueue`).
//
// A job never holds a transaction while it talks to FCM: it reads what is due in a statement of its
// own, sends, and writes the result in a short transaction of the tenant.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid};

use super::{Job, JobError};
use crate::{
    db::{Database, TenantTx},
    push::{self, FcmClient, Outcome, PushAlertType},
};

const SEND_INTERVAL: Duration = Duration::from_secs(60);
const SILENT_INTERVAL: Duration = Duration::from_secs(15 * 60);

// The runner runs the jobs one after the other, so a long run of this one would hold up the others.
// A run stops when it has sent this many messages or has run this long, and the next run goes on.
const SEND_BATCH: i32 = 100;
const SEND_BUDGET: Duration = Duration::from_secs(45);

// The pool's statement_timeout is 5 s, so one statement reads a bounded batch.
const SILENT_BATCH: i32 = 1000;

// No new tenant is started after this time. A tenant already started is finished.
const SILENT_BUDGET: Duration = Duration::from_secs(45);

// A failed send waits twice as long each time, from a minute up to an hour.
const BACKOFF_START: Duration = Duration::from_secs(60);
const BACKOFF_MAX: Duration = Duration::from_secs(3600);

// The silent-device check runs first, so an alert it raises goes out in the same run.
pub(super) fn jobs(client: Option<FcmClient>) -> Vec<Job> {
    vec![
        Job::new("check_silent_devices", SILENT_INTERVAL, |database| {
            Box::pin(check_silent_devices(database))
        }),
        Job::new("send_push_alerts", SEND_INTERVAL, move |database| {
            let client = client.clone();
            Box::pin(send_push_alerts(database, client))
        }),
    ]
}

// One message for a token and a kind, which stands for every row of them up to `last_id`.
struct Due {
    tenant_id: Uuid,
    push_token_id: Uuid,
    token: String,
    alert: PushAlertType,
    last_id: Uuid,
    attempts: i16,
}

// What the outbox does with the rows of a message after the send.
enum Settled {
    // The rows are done: sent, or refused for good.
    Rows,
    // The token is dead, and its rows go with it.
    Token,
    Retry(Duration),
}

// A run that is cut short ends without error, because the rows are kept and the next run goes on.
// The purge of the rows of a session that ended is its own job (`purge.rs`), and the function that
// lists what is due skips the rows a day old, so this job needs no purge of its own.
async fn send_push_alerts(database: Database, client: Option<FcmClient>) -> Result<i64, JobError> {
    let Some(client) = client else {
        return Ok(0);
    };
    let started = Instant::now();
    let mut handled = 0;
    for due in load_due(&database).await? {
        if started.elapsed() >= SEND_BUDGET {
            break;
        }
        let Some(settled) = settled_of(&due, client.send(&due.token, due.alert).await) else {
            return Ok(handled);
        };
        // A retry says FCM is unwell as a whole, so the other messages would meet it too.
        let stop = matches!(settled, Settled::Retry(_));
        settle(&database, &due, settled).await?;
        handled += 1;
        if stop {
            break;
        }
    }
    Ok(handled)
}

// What to do with the rows after the answer, or `None` when the key or the setup is at fault and
// nothing can go until it is fixed, so no row changes.
fn settled_of(due: &Due, outcome: Outcome) -> Option<Settled> {
    let span = tracing::info_span!(
        "push",
        tenant_id = %due.tenant_id,
        push_token_id = %due.push_token_id,
        alert = due.alert.name(),
    );
    let _entered = span.enter();
    Some(match outcome {
        Outcome::Delivered => Settled::Rows,
        Outcome::TokenGone => {
            tracing::info!("FCM says the push token is gone, so it is dropped");
            Settled::Token
        }
        Outcome::Rejected(detail) => {
            tracing::error!(%detail, "FCM refused a push message, so it is dropped");
            Settled::Rows
        }
        Outcome::Retry { after, detail } => {
            tracing::warn!(%detail, "FCM could not take a push message, so it is tried again later");
            Settled::Retry(delay(due.attempts, after))
        }
        Outcome::Fault(detail) => {
            tracing::error!(%detail, "push messages cannot be sent until the key or the setup is fixed");
            return None;
        }
    })
}

// FCM's own wait counts when it is longer than ours.
fn delay(attempts: i16, after: Option<Duration>) -> Duration {
    let backoff = BACKOFF_START * (1u32 << attempts.clamp(0, 6));
    backoff.max(after.unwrap_or_default()).min(BACKOFF_MAX)
}

// The function is in migrations/20261220000023_push_alerts.sql. It returns only the messages
// whose token belongs to a sign-in that is still live and that are less than a day old.
async fn load_due(database: &Database) -> Result<Vec<Due>, DbErr> {
    database
        .identity_call_all(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select tenant_id, push_token_id, token, alert_type, last_id, attempts
             from identity_due_pushes($1)",
            [SEND_BATCH.into()],
        ))
        .await?
        .iter()
        .map(|row| {
            let name: String = row.try_get("", "alert_type")?;
            Ok(Due {
                tenant_id: row.try_get("", "tenant_id")?,
                push_token_id: row.try_get("", "push_token_id")?,
                token: row.try_get("", "token")?,
                alert: PushAlertType::from_name(&name)
                    .ok_or_else(|| DbErr::Type(format!("unknown alert type {name}")))?,
                last_id: row.try_get("", "last_id")?,
                attempts: row.try_get("", "attempts")?,
            })
        })
        .collect()
}

// The rows up to `last_id` are the ones the message stood for. A row made while it was sent has a
// later id, and stays for the next run.
async fn settle(database: &Database, due: &Due, settled: Settled) -> Result<(), DbErr> {
    let tx = TenantTx::begin(database, due.tenant_id).await?;
    let statement = match settled {
        Settled::Rows => Statement::from_sql_and_values(
            DbBackend::Postgres,
            "delete from push_outbox
             where tenant_id = $1 and push_token_id = $2 and alert_type = $3 and id <= $4",
            [
                due.tenant_id.into(),
                due.push_token_id.into(),
                due.alert.name().into(),
                due.last_id.into(),
            ],
        ),
        // The rows of the token go with it. The app registers a new token when FCM rotates one, and
        // that keeps the row, so a row that holds another token now is not the one that is gone.
        Settled::Token => Statement::from_sql_and_values(
            DbBackend::Postgres,
            "delete from push_token where tenant_id = $1 and id = $2 and token = $3",
            [
                due.tenant_id.into(),
                due.push_token_id.into(),
                due.token.as_str().into(),
            ],
        ),
        Settled::Retry(wait) => Statement::from_sql_and_values(
            DbBackend::Postgres,
            "update push_outbox
             set attempts = attempts + 1,
                 next_attempt_at = now() + make_interval(secs => $5::double precision)
             where tenant_id = $1 and push_token_id = $2 and alert_type = $3 and id <= $4",
            [
                due.tenant_id.into(),
                due.push_token_id.into(),
                due.alert.name().into(),
                due.last_id.into(),
                wait.as_secs_f64().into(),
            ],
        ),
    };
    tx.execute_raw(statement).await?;
    tx.commit().await
}

// A device is silent after a day without contact. Each tenant is flagged and enqueued in one
// transaction, so a device is never flagged without its alert or alerted twice. A device at an
// archived outlet is flagged too, which only keeps it out of the next run, and raises nothing. A
// tenant that fails does not stop the others: it is logged, and the run ends with the first error
// after it has been through the rest.
async fn check_silent_devices(database: Database) -> Result<i64, JobError> {
    let rows = database
        .identity_call_all(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select tenant_id, device_id from identity_silent_devices($1)",
            [SILENT_BATCH.into()],
        ))
        .await?;
    let mut by_tenant: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
    for row in &rows {
        by_tenant
            .entry(row.try_get("", "tenant_id")?)
            .or_default()
            .push(row.try_get("", "device_id")?);
    }
    let started = Instant::now();
    let mut alerted = 0;
    let mut failure = None;
    for (tenant_id, devices) in by_tenant {
        if started.elapsed() >= SILENT_BUDGET {
            break;
        }
        match flag_tenant(&database, tenant_id, devices).await {
            Ok(count) => alerted += count,
            Err(error) => {
                tracing::error!(%tenant_id, %error, "cannot raise the silent device alerts of a tenant");
                failure.get_or_insert(error);
            }
        }
    }
    failure.map_or(Ok(i64::try_from(alerted).unwrap_or(i64::MAX)), |error| {
        Err(error.into())
    })
}

// The alerts raised for the tenant.
async fn flag_tenant(
    database: &Database,
    tenant_id: Uuid,
    devices: Vec<Uuid>,
) -> Result<usize, DbErr> {
    let tx = TenantTx::begin(database, tenant_id).await?;
    // The conditions are those of the function, checked again under the lock of the update:
    // a device that made contact since is left alone.
    let outlets = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "with flagged as (
                 update device d set silent_alerted_at = now()
                 where d.tenant_id = $1 and d.id = any($2::uuid[]) and d.revoked_at is null
                     and d.last_contact_at <= now() - interval '24 hours'
                     and (d.silent_alerted_at is null or d.silent_alerted_at < d.last_contact_at)
                 returning d.outlet_id
             )
             select o.id as outlet_id from outlet o
             where o.tenant_id = $1 and o.archived_at is null
                 and o.id in (select outlet_id from flagged)
             order by o.id",
            [tenant_id.into(), devices.into()],
        ))
        .await?;
    for outlet in &outlets {
        push::enqueue(
            &tx,
            PushAlertType::DeviceSilent,
            outlet.try_get("", "outlet_id")?,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(outlets.len())
}
