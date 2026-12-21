// The invoice of a tenant, kept right by one function that the hourly job and the change of the
// interval both call. It issues the invoice for the next period when it is due, and until the
// invoice is paid it amends it in place, so a transfer made against its number still matches.

use std::time::Duration;

use sea_orm::{
    ConnectionTrait, DbBackend, DbErr, EntityTrait, FromQueryResult, QuerySelect, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};

use super::{BillingInterval, PlanPrices};
use crate::db::{TenantTx, entity::subscription};

// An invoice is issued this long before the period it covers starts. The identity function that
// lists the tenants of the job states the same time as 336 hours.
const ISSUE_BEFORE: Duration = Duration::from_secs(14 * 24 * 60 * 60);

// The one kind of line today. The invoice table allows no other.
const OUTLET_PERIOD: &str = "outlet_period";

#[derive(FromQueryResult)]
struct OpenInvoice {
    id: Uuid,
    billing_interval: String,
    period_start: TimeDateTimeWithTimeZone,
}

#[derive(Debug, PartialEq, Eq, FromQueryResult)]
struct Line {
    description: String,
    quantity: i32,
    unit_amount: i64,
}

impl Line {
    fn outlet_period(quantity: i32, interval: BillingInterval, unit_amount: i64) -> Self {
        let plural = if quantity == 1 { "" } else { "s" };
        Self {
            description: format!("{quantity} outlet{plural}, {}", interval.name()),
            quantity,
            unit_amount,
        }
    }
}

/// The row of the subscription, locked until the transaction ends. The job, the change of the
/// interval and the payment of an invoice all take this lock first, so they never write the
/// invoice at the same time or in different orders.
pub(crate) async fn lock_subscription(tx: &TenantTx) -> Result<Option<subscription::Model>, DbErr> {
    subscription::Entity::find().lock_exclusive().one(tx).await
}

/// Brings the invoice of the tenant of `tx` up to date and tells whether it wrote anything.
///
/// With an open invoice it recounts the outlets and rewrites the invoice when its lines or its
/// interval no longer match, and otherwise it issues the invoice for the next period once that is
/// due. A tenant with no outlet that counts gets no invoice, and its open invoice stays as it is.
pub(crate) async fn sync_invoice(
    tx: &TenantTx,
    prices: PlanPrices,
    now: TimeDateTimeWithTimeZone,
) -> Result<bool, DbErr> {
    let Some(subscription) = lock_subscription(tx).await? else {
        return Ok(false);
    };
    match open_invoice(tx).await? {
        Some(open) => amend(tx, prices, &subscription, &open).await,
        None => issue(tx, prices, &subscription, now).await,
    }
}

// The period after the trial or the paid period, which the next invoice covers.
fn next_start(subscription: &subscription::Model) -> TimeDateTimeWithTimeZone {
    subscription
        .current_period_end
        .map_or(subscription.trial_ends_at, |end| {
            end.max(subscription.trial_ends_at)
        })
}

async fn issue(
    tx: &TenantTx,
    prices: PlanPrices,
    subscription: &subscription::Model,
    now: TimeDateTimeWithTimeZone,
) -> Result<bool, DbErr> {
    let start = next_start(subscription);
    if now < start - ISSUE_BEFORE || has_invoice_from(tx, start).await? {
        return Ok(false);
    }
    let quantity = outlets_at(tx, start).await?;
    if quantity == 0 {
        return Ok(false);
    }
    let interval = chosen_interval(subscription)?.unwrap_or(BillingInterval::Monthly);
    // The end is worked out in UTC, because a month added in the session time zone could move with
    // it.
    let invoice_id: Uuid = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "insert into invoice
                 (tenant_id, billing_interval, period_start, period_end, issued_at, due_at,
                  buyer_name)
             select $1::uuid, $2::text, $3::timestamptz,
                    (($3::timestamptz at time zone 'UTC')
                        + case when $2::text = 'yearly' then interval '1 year'
                               else interval '1 month' end) at time zone 'UTC',
                    $4::timestamptz, $3::timestamptz, t.name
             from tenant t where t.id = $1::uuid
             returning id",
            [
                tx.tenant_id().into(),
                interval.name().into(),
                start.into(),
                now.into(),
            ],
        ))
        .await?
        .ok_or(DbErr::RecordNotInserted)?
        .try_get("", "id")?;
    let line = Line::outlet_period(quantity, interval, prices.per_outlet(interval));
    insert_line(tx, invoice_id, &line).await?;
    Ok(true)
}

async fn amend(
    tx: &TenantTx,
    prices: PlanPrices,
    subscription: &subscription::Model,
    open: &OpenInvoice,
) -> Result<bool, DbErr> {
    let quantity = outlets_at(tx, open.period_start).await?;
    if quantity == 0 {
        return Ok(false);
    }
    let stored_interval = interval_of(&open.billing_interval)?;
    let interval = chosen_interval(subscription)?.unwrap_or(stored_interval);
    let stored = lines(tx, open.id).await?;
    // A price that changed in the configuration applies from the next invoice, so a line keeps its
    // price until the interval changes.
    let unit_amount = match stored.first() {
        Some(line) if interval == stored_interval => line.unit_amount,
        _ => prices.per_outlet(interval),
    };
    let wanted = [Line::outlet_period(quantity, interval, unit_amount)];
    let mut written = false;
    if interval != stored_interval {
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "update invoice
             set billing_interval = $3::text,
                 period_end = ((period_start at time zone 'UTC')
                     + case when $3::text = 'yearly' then interval '1 year'
                            else interval '1 month' end) at time zone 'UTC'
             where tenant_id = $1 and id = $2",
            [
                tx.tenant_id().into(),
                open.id.into(),
                interval.name().into(),
            ],
        ))
        .await?;
        written = true;
    }
    if stored != wanted {
        // There is no update of a line: the lines are written again.
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "delete from invoice_line where tenant_id = $1 and invoice_id = $2",
            [tx.tenant_id().into(), open.id.into()],
        ))
        .await?;
        let [line] = &wanted;
        insert_line(tx, open.id, line).await?;
        written = true;
    }
    Ok(written)
}

// The interval the tenant chose, if it has.
fn chosen_interval(subscription: &subscription::Model) -> Result<Option<BillingInterval>, DbErr> {
    subscription
        .billing_interval
        .as_deref()
        .map(interval_of)
        .transpose()
}

// The table allows no other interval, so an unknown one is a bug.
fn interval_of(name: &str) -> Result<BillingInterval, DbErr> {
    BillingInterval::from_name(name)
        .ok_or_else(|| DbErr::Type(format!("unknown billing interval {name}")))
}

// The invoice the tenant has to pay, and the lock that keeps another writer from changing it.
async fn open_invoice(tx: &TenantTx) -> Result<Option<OpenInvoice>, DbErr> {
    OpenInvoice::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select id, billing_interval, period_start from invoice
         where tenant_id = $1 and status = 'open' for update",
        [tx.tenant_id().into()],
    ))
    .one(tx)
    .await
}

// Paid or not: a second invoice for the same start is never issued.
async fn has_invoice_from(tx: &TenantTx, start: TimeDateTimeWithTimeZone) -> Result<bool, DbErr> {
    tx.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select exists (
             select from invoice where tenant_id = $1 and period_start = $2::timestamptz
         ) as found",
        [tx.tenant_id().into(), start.into()],
    ))
    .await?
    .ok_or(DbErr::RecordNotFound("the invoice check".to_owned()))?
    .try_get("", "found")
}

// The outlets that were open when the period started: made by then and not archived by then. Before
// the start that is every outlet that is open now. After it the figure no longer moves, so an
// outlet archived during the period is still billed for it, and one added during it is billed
// pro rata on the next invoice and never also here.
async fn outlets_at(tx: &TenantTx, start: TimeDateTimeWithTimeZone) -> Result<i32, DbErr> {
    tx.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select count(*)::integer as quantity from outlet
         where tenant_id = $1 and created_at <= $2::timestamptz
             and (archived_at is null or archived_at > $2::timestamptz)",
        [tx.tenant_id().into(), start.into()],
    ))
    .await?
    .ok_or(DbErr::RecordNotFound("the outlet count".to_owned()))?
    .try_get("", "quantity")
}

async fn lines(tx: &TenantTx, invoice_id: Uuid) -> Result<Vec<Line>, DbErr> {
    Line::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select description, quantity, unit_amount from invoice_line
         where tenant_id = $1 and invoice_id = $2 order by position",
        [tx.tenant_id().into(), invoice_id.into()],
    ))
    .all(tx)
    .await
}

async fn insert_line(tx: &TenantTx, invoice_id: Uuid, line: &Line) -> Result<(), DbErr> {
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "insert into invoice_line
             (tenant_id, invoice_id, position, kind, description, quantity, unit_amount)
         values ($1, $2, 1, $3, $4, $5, $6)",
        [
            tx.tenant_id().into(),
            invoice_id.into(),
            OUTLET_PERIOD.into(),
            line.description.as_str().into(),
            line.quantity.into(),
            line.unit_amount.into(),
        ],
    ))
    .await?;
    Ok(())
}
