// The invoice of a tenant, kept right by one function that the hourly job and the change of the
// interval both call. It issues the invoice for the next period when it is due, and until the
// invoice is paid it amends it in place, so a transfer made against its number still matches. The
// lines are the outlets of the period and one line for each outlet that an earlier paid invoice did
// not charge for.

use std::time::Duration;

use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DbBackend, DbErr, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set, Statement,
    prelude::{TimeDate, TimeDateTimeWithTimeZone, Uuid},
};

use super::{BillingInterval, PlanPrices, pro_rata::pro_rata};
use crate::db::{
    TenantTx,
    entity::{invoice, invoice_line, outlet, subscription},
};

// An invoice is issued this long before the period it covers starts. The same 14 days is `336
// hours` in `identity_billing_due_tenants`. Change both together.
const ISSUE_BEFORE: Duration = Duration::from_secs(14 * 24 * 60 * 60);

// The two kinds of line. The invoice table allows no other. The outlet_period line is always the
// first, which `amend` relies on.
const OUTLET_PERIOD: &str = "outlet_period";
const OUTLET_PRO_RATA: &str = "outlet_pro_rata";

// The whole line is compared on an amendment, so a change in any column rewrites the lines.
#[derive(Debug, PartialEq, Eq)]
struct Line {
    kind: String,
    description: String,
    quantity: i32,
    unit_amount: i64,
    outlet_id: Option<Uuid>,
    covered_invoice_id: Option<Uuid>,
    covered_from: Option<TimeDateTimeWithTimeZone>,
    covered_to: Option<TimeDateTimeWithTimeZone>,
}

impl From<invoice_line::Model> for Line {
    fn from(row: invoice_line::Model) -> Self {
        Self {
            kind: row.kind,
            description: row.description,
            quantity: row.quantity,
            unit_amount: row.unit_amount,
            outlet_id: row.outlet_id,
            covered_invoice_id: row.covered_invoice_id,
            covered_from: row.covered_from,
            covered_to: row.covered_to,
        }
    }
}

impl Line {
    fn outlet_period(quantity: i32, interval: BillingInterval, unit_amount: i64) -> Self {
        let plural = if quantity == 1 { "" } else { "s" };
        Self {
            kind: OUTLET_PERIOD.to_owned(),
            description: format!("{quantity} outlet{plural}, {}", interval.name()),
            quantity,
            unit_amount,
            outlet_id: None,
            covered_invoice_id: None,
            covered_from: None,
            covered_to: None,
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
    let quantity = outlets_at(tx, start.max(now)).await?;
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
    let mut wanted = vec![Line::outlet_period(
        quantity,
        interval,
        prices.per_outlet(interval),
    )];
    wanted.extend(pro_rata_lines(tx, invoice_id, start).await?);
    write_lines(tx, invoice_id, &wanted).await?;
    Ok(true)
}

async fn amend(
    tx: &TenantTx,
    prices: PlanPrices,
    subscription: &subscription::Model,
    open: &invoice::Model,
) -> Result<bool, DbErr> {
    let stored = lines(tx, open.id).await?;
    // With no outlet left the invoice keeps its count, because the tenant is billed for the period
    // it was issued for. An interval change still applies to it.
    let quantity = match (
        outlets_at(tx, open.period_start.max(open.issued_at)).await?,
        stored.first(),
    ) {
        (0, Some(line)) => line.quantity,
        (0, None) => return Ok(false),
        (counted, _) => counted,
    };
    let stored_interval = interval_of(&open.billing_interval)?;
    let interval = chosen_interval(subscription)?.unwrap_or(stored_interval);
    // A price that changed in the configuration applies from the next invoice, so a line keeps its
    // price until the interval changes.
    let unit_amount = match stored.first() {
        Some(line) if interval == stored_interval => line.unit_amount,
        _ => prices.per_outlet(interval),
    };
    let mut wanted = vec![Line::outlet_period(quantity, interval, unit_amount)];
    // The lines are worked out again on every run, so an outlet archived before the covered period
    // ends shortens its line, and a line that a paid invoice carries is never counted as owed again.
    wanted.extend(pro_rata_lines(tx, open.id, open.period_start).await?);
    let mut written = false;
    if interval != stored_interval {
        // Raw, like the insert in `issue`: the new end is worked out in UTC.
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
        invoice_line::Entity::delete_many()
            .filter(invoice_line::Column::InvoiceId.eq(open.id))
            .exec(tx)
            .await?;
        write_lines(tx, open.id, &wanted).await?;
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
async fn open_invoice(tx: &TenantTx) -> Result<Option<invoice::Model>, DbErr> {
    invoice::Entity::find()
        .filter(invoice::Column::Status.eq("open"))
        .lock_exclusive()
        .one(tx)
        .await
}

// Paid or not: a second invoice for the same start is never issued.
async fn has_invoice_from(tx: &TenantTx, start: TimeDateTimeWithTimeZone) -> Result<bool, DbErr> {
    Ok(invoice::Entity::find()
        .filter(invoice::Column::PeriodStart.eq(start))
        .count(tx)
        .await?
        > 0)
}

// The outlets that were open at `at`: made by then and not archived by then. `at` is the later of
// the start of the period and the moment the invoice was issued, so an invoice that is issued late
// bills the outlets it was issued with. Until then the figure follows the outlets, and after it
// nothing moves it: an outlet archived during the period is still billed for it, and one added
// during it is billed pro rata by `pro_rata_lines`, which counts the outlets of the period against
// this figure and not by the instant, so an outlet is never billed twice and never missed.
async fn outlets_at(tx: &TenantTx, at: TimeDateTimeWithTimeZone) -> Result<i32, DbErr> {
    let count = outlet::Entity::find()
        .filter(outlet::Column::CreatedAt.lte(at))
        .filter(
            Condition::any()
                .add(outlet::Column::ArchivedAt.is_null())
                .add(outlet::Column::ArchivedAt.gt(at)),
        )
        .count(tx)
        .await?;
    i32::try_from(count).map_err(|_| DbErr::Type("too many outlets".to_owned()))
}

async fn lines(tx: &TenantTx, invoice_id: Uuid) -> Result<Vec<Line>, DbErr> {
    Ok(invoice_line::Entity::find()
        .filter(invoice_line::Column::InvoiceId.eq(invoice_id))
        .order_by_asc(invoice_line::Column::Position)
        .all(tx)
        .await?
        .into_iter()
        .map(Line::from)
        .collect())
}

// The line of an outlet that a paid invoice did not charge for, for every such outlet of every paid
// period that ended by `open_start`, which is the start of the invoice that takes the lines.
//
// By count and not by instant, because the quantity of a paid invoice follows the outlets until the
// payment and nothing moves it after: for each paid invoice, the outlets that were open at some
// moment of its period, less the outlets its outlet_period line charged and less the outlets that a
// paid invoice already carries a line for. The outlets added last are the ones that are owed. So an
// outlet archived during the period keeps its place and gets no credit, and an invoice paid early
// still bills an outlet that came after the count. The lines that the open invoice itself carries
// are left out of the count, because they are written again here.
async fn pro_rata_lines(
    tx: &TenantTx,
    open_id: Uuid,
    open_start: TimeDateTimeWithTimeZone,
) -> Result<Vec<Line>, DbErr> {
    // The days are local dates in the zone of the outlet, and the covered instants are their
    // midnights, so the dates and the instants come from one place and cannot disagree.
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select x.*,
                    greatest(x.created_on, x.starts_on)::timestamp at time zone x.time_zone
                        as covered_from,
                    least(coalesce(x.archived_on, x.ends_on), x.ends_on)::timestamp
                        at time zone x.time_zone as covered_to
             from (
                 select p.id as invoice_id, pl.quantity, pl.unit_amount, o.id as outlet_id,
                        o.name::text as outlet_name, o.time_zone,
                        (o.created_at at time zone o.time_zone)::date as created_on,
                        (o.archived_at at time zone o.time_zone)::date as archived_on,
                        (p.period_start at time zone o.time_zone)::date as starts_on,
                        (p.period_end at time zone o.time_zone)::date as ends_on,
                        o.created_at, p.period_start,
                        exists (
                            select from invoice_line b
                            where b.tenant_id = p.tenant_id and b.covered_invoice_id = p.id
                                and b.outlet_id = o.id and b.invoice_id <> $2::uuid
                        ) as billed
                 from invoice p
                 join invoice_line pl on pl.tenant_id = p.tenant_id
                     and pl.invoice_id = p.id and pl.position = 1
                 join outlet o on o.tenant_id = p.tenant_id
                 where p.tenant_id = $1::uuid and p.status = 'paid' and p.period_end <= $3::timestamptz
                     and o.created_at < p.period_end
                     and (o.archived_at is null or o.archived_at > p.period_start)
             ) x
             order by x.period_start, x.created_at desc, x.outlet_id desc",
            [tx.tenant_id().into(), open_id.into(), open_start.into()],
        ))
        .await?;
    let mut lines = Vec::new();
    let mut rows = rows.iter().peekable();
    while let Some(first) = rows.peek() {
        let covered: Uuid = first.try_get("", "invoice_id")?;
        let quantity: i32 = first.try_get("", "quantity")?;
        let unit_amount: i64 = first.try_get("", "unit_amount")?;
        let mut period = Vec::new();
        while let Some(row) = rows.next_if(|row| {
            row.try_get::<Uuid>("", "invoice_id")
                .is_ok_and(|id| id == covered)
        }) {
            period.push(row);
        }
        let mut billed = 0;
        let mut candidates = Vec::new();
        for row in &period {
            if row.try_get::<bool>("", "billed")? {
                billed += 1;
            } else {
                candidates.push(row);
            }
        }
        let owed = period
            .len()
            .saturating_sub(usize::try_from(quantity).unwrap_or(0))
            .saturating_sub(billed);
        // Newest first, so the first `owed` are the outlets added last. The lines go in the order
        // the outlets were added.
        let mut period_lines = Vec::new();
        for row in candidates.into_iter().take(owed) {
            let Some(days) = pro_rata(
                row.try_get::<TimeDate>("", "created_on")?,
                row.try_get::<Option<TimeDate>>("", "archived_on")?,
                row.try_get::<TimeDate>("", "starts_on")?,
                row.try_get::<TimeDate>("", "ends_on")?,
                unit_amount,
            ) else {
                continue;
            };
            let name: String = row.try_get("", "outlet_name")?;
            period_lines.push(Line {
                kind: OUTLET_PRO_RATA.to_owned(),
                description: format!("{name}, {} of {} days", days.days, days.period_days),
                quantity: 1,
                unit_amount: days.amount,
                outlet_id: Some(row.try_get("", "outlet_id")?),
                covered_invoice_id: Some(covered),
                covered_from: Some(row.try_get("", "covered_from")?),
                covered_to: Some(row.try_get("", "covered_to")?),
            });
        }
        lines.extend(period_lines.into_iter().rev());
    }
    Ok(lines)
}

// The lines of an invoice, in the order they are given, which is their position.
async fn write_lines(tx: &TenantTx, invoice_id: Uuid, lines: &[Line]) -> Result<(), DbErr> {
    let rows = lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let position = i16::try_from(index + 1)
                .map_err(|_| DbErr::Type("too many invoice lines".to_owned()))?;
            Ok(invoice_line::ActiveModel {
                tenant_id: Set(tx.tenant_id()),
                invoice_id: Set(invoice_id),
                position: Set(position),
                kind: Set(line.kind.clone()),
                description: Set(line.description.clone()),
                quantity: Set(line.quantity),
                unit_amount: Set(line.unit_amount),
                outlet_id: Set(line.outlet_id),
                covered_invoice_id: Set(line.covered_invoice_id),
                covered_from: Set(line.covered_from),
                covered_to: Set(line.covered_to),
            })
        })
        .collect::<Result<Vec<_>, DbErr>>()?;
    invoice_line::Entity::insert_many(rows)
        .exec_without_returning(tx)
        .await?;
    Ok(())
}
