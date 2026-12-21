// The hourly job that issues the invoices of the subscriptions (`docs/contract/billing.md`,
// "Invoice period rule") and keeps the open ones right when outlets are added or archived. The
// work of one tenant is `crate::billing::sync_invoice`. The job writes no audit entry, because an
// entry needs a staff member or a device as its actor, and the invoice carries the time it was
// issued.

use std::time::{Duration, Instant};

use sea_orm::{
    DbBackend, DbErr, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};

use super::{Job, JobError};
use crate::{
    billing::{PlanPrices, sync_invoice},
    db::{Database, TenantTx},
};

const INTERVAL: Duration = Duration::from_secs(60 * 60);

// The pool's statement_timeout is 5 s, so one statement lists a bounded batch.
const BATCH: i32 = 1000;

// The runner runs the jobs one after the other, so a long run of this one would hold up the others.
// A run stops at this time and the next one goes on. An invoice is issued 14 days ahead, so a late
// invoice costs nothing.
const BUDGET: Duration = Duration::from_secs(45);

pub(super) fn jobs(prices: PlanPrices) -> Vec<Job> {
    vec![Job::new("sync_invoices", INTERVAL, move |database| {
        Box::pin(async move {
            sync_invoices(&database, prices, TimeDateTimeWithTimeZone::now_utc()).await
        })
    })]
}

/// Issues and amends the invoices that are due at `now`, one transaction for each tenant, and
/// returns how many tenants it wrote to. A tenant that fails does not stop the others: it is logged,
/// and the run ends with the first error after it has been through the rest.
pub async fn sync_invoices(
    database: &Database,
    prices: PlanPrices,
    now: TimeDateTimeWithTimeZone,
) -> Result<i64, JobError> {
    let started = Instant::now();
    let mut written = 0;
    let mut failure = None;
    for tenant_id in due_tenants(database, now).await? {
        if started.elapsed() >= BUDGET {
            break;
        }
        match sync_tenant(database, tenant_id, prices, now).await {
            Ok(true) => written += 1,
            Ok(false) => {}
            Err(error) => {
                tracing::error!(%tenant_id, %error, "cannot bring the invoice of a tenant up to date");
                failure.get_or_insert(error);
            }
        }
    }
    failure.map_or(Ok(written), |error| Err(error.into()))
}

// The function is in migrations/20261220000025_create_invoices.sql. It returns only tenant ids, and
// `sync_tenant` checks the conditions again under the lock of the subscription.
async fn due_tenants(
    database: &Database,
    now: TimeDateTimeWithTimeZone,
) -> Result<Vec<Uuid>, DbErr> {
    database
        .identity_call_all(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select tenant_id from identity_billing_due_tenants($1, $2)",
            [now.into(), BATCH.into()],
        ))
        .await?
        .iter()
        .map(|row| row.try_get("", "tenant_id"))
        .collect()
}

async fn sync_tenant(
    database: &Database,
    tenant_id: Uuid,
    prices: PlanPrices,
    now: TimeDateTimeWithTimeZone,
) -> Result<bool, DbErr> {
    let tx = TenantTx::begin(database, tenant_id).await?;
    let written = sync_invoice(&tx, prices, now).await?;
    tx.commit().await?;
    Ok(written)
}
