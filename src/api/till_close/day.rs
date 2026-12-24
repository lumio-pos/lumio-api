// What one business date of one outlet holds: its shifts and their cash, the totals per tender, the
// devices that may still hold sales, and the counts that warn. `getDayCloseReport` shows all of it
// and `listDayCloseReports` shows the part a summary needs.

use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, FromQueryResult, QueryFilter, QueryOrder,
    Statement, Value,
    prelude::{TimeDate, TimeDateTimeWithTimeZone, Uuid},
};

use super::{DayCloseCashSummary, DayCloseDevice, DayCloseReport, DayCloseSummary, payments};
use crate::{
    api::{
        business_day::{BusinessDay, zone_at},
        devices::principal::push_closed,
        error::{ApiError, database_error},
        shifts::{
            ShiftCashBreakdown, TenderTotal, shifts_of,
            totals::{Scope, tender_totals},
        },
        subscription::utc_text,
    },
    db::{TenantTx, entity::shift},
};

pub(super) struct DayFacts {
    day: BusinessDay,
    shifts: Vec<shift::Model>,
    cash: DayCloseCashSummary,
    tender_totals: Vec<TenderTotal>,
    devices: Vec<DayCloseDevice>,
    open_shift_count: i64,
    pending_device_count: i64,
}

impl DayFacts {
    // A warning count never changes this: a shift that never arrives would keep the day open for
    // good.
    fn is_complete(&self) -> bool {
        self.open_shift_count == 0 && self.pending_device_count == 0
    }
}

// The sums are of the kept columns of the shifts. The counted cash is unknown when a shift is open,
// which has no count, and when one was closed without a count, so one missing count leaves the sum
// and the difference null. A day with no shift adds up to 0.
fn cash_of(shifts: &[shift::Model]) -> Result<DayCloseCashSummary, ApiError> {
    let sum = |column: fn(&shift::Model) -> i64| total(shifts.iter().map(column));
    let expected_cash = sum(|row| row.expected_cash)?;
    let counted_cash = shifts
        .iter()
        .map(|row| row.counted_cash)
        .collect::<Option<Vec<_>>>()
        .map(|counts| total(counts.into_iter()))
        .transpose()?;
    Ok(DayCloseCashSummary {
        opening_float: sum(|row| row.opening_float)?,
        breakdown: ShiftCashBreakdown {
            cash_sales: sum(|row| row.cash_sales)?,
            cash_refunds: sum(|row| row.cash_refunds)?,
            pay_ins: sum(|row| row.pay_ins)?,
            pay_outs: sum(|row| row.pay_outs)?,
        },
        expected_cash,
        counted_cash,
        cash_difference: counted_cash
            .map(|counted| counted.checked_sub(expected_cash).ok_or(ApiError::Internal))
            .transpose()?,
    })
}

// Added in 128 bits and brought back with a check, so a sum past the range is an error and never a
// wrapped number.
fn total(values: impl Iterator<Item = i64>) -> Result<i64, ApiError> {
    i64::try_from(values.map(i128::from).sum::<i128>()).map_err(|_| ApiError::Internal)
}

#[derive(FromQueryResult)]
struct DeviceRow {
    id: Uuid,
    name: String,
    last_sync_at: Option<TimeDateTimeWithTimeZone>,
    revoked_at: Option<TimeDateTimeWithTimeZone>,
    drained_at: Option<TimeDateTimeWithTimeZone>,
    has_open_shift: bool,
}

// A device is listed when one of its stays at the outlet began before the day ended and did not
// end before the day began, because a device that left earlier books its later operations to
// another outlet.
async fn devices(tx: &TenantTx, day: &BusinessDay) -> Result<Vec<DayCloseDevice>, ApiError> {
    let rows = DeviceRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select d.id, d.name::text as name, d.last_sync_at, d.revoked_at, d.drained_at,
                exists (
                    select 1 from shift h
                    where h.tenant_id = d.tenant_id and h.device_id = d.id
                      and h.outlet_id = $2 and h.status = 'open' and h.business_date <= $3
                ) as has_open_shift
         from device d
         where d.tenant_id = $1
           and exists (
               select 1
               from (select e.outlet_id, e.enrolled_at,
                            lead(e.enrolled_at) over (order by e.enrolled_at, e.id) as left_at
                     from device_enrolment e
                     where e.tenant_id = d.tenant_id and e.device_id = d.id) w
               where w.outlet_id = $2 and w.enrolled_at < $5
                 and (w.left_at is null or w.left_at > $4))
         order by lower(d.name), d.id",
        [
            tx.tenant_id().into(),
            day.outlet_id.into(),
            day.date.into(),
            day.starts_at.into(),
            day.ends_at.into(),
        ],
    ))
    .all(tx)
    .await
    .map_err(database_error)?;
    let now = TimeDateTimeWithTimeZone::now_utc();
    Ok(rows
        .into_iter()
        // A revoked device that can no longer push has nothing more to send.
        .filter(|row| !push_closed(row.revoked_at, row.drained_at, now))
        .map(|row| DayCloseDevice {
            device_id: row.id.to_string(),
            device_name: row.name,
            last_sync_at: row.last_sync_at.map(utc_text),
            has_open_shift: row.has_open_shift,
            may_have_pending_sales: row.last_sync_at.is_none_or(|at| at < day.ends_at),
        })
        .collect())
}

pub(super) async fn facts(
    tx: &TenantTx,
    outlet_id: Uuid,
    date: TimeDate,
) -> Result<DayFacts, ApiError> {
    let day = BusinessDay::of(tx, outlet_id, date).await?;
    let shifts = shift::Entity::find()
        .filter(shift::Column::TenantId.eq(tx.tenant_id()))
        .filter(shift::Column::OutletId.eq(outlet_id))
        .filter(shift::Column::BusinessDate.eq(date))
        .order_by_asc(shift::Column::OpenedAt)
        .order_by_asc(shift::Column::Id)
        .all(tx)
        .await
        .map_err(database_error)?;
    let tender_totals = tender_totals(tx, Scope::Day(&day)).await?;
    let devices = devices(tx, &day).await?;
    let open_shift_count = count_of(shifts.iter().filter(|row| row.status == "open").count());
    let pending_device_count = count_of(
        devices
            .iter()
            .filter(|device| device.may_have_pending_sales)
            .count(),
    );
    Ok(DayFacts {
        cash: cash_of(&shifts)?,
        day,
        shifts,
        tender_totals,
        devices,
        open_shift_count,
        pending_device_count,
    })
}

fn count_of(count: usize) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

pub(super) async fn count(tx: &TenantTx, sql: &str, values: Vec<Value>) -> Result<i64, ApiError> {
    tx.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        values,
    ))
    .await
    .map_err(database_error)?
    .ok_or(ApiError::Internal)?
    .try_get("", "n")
    .map_err(database_error)
}

pub(super) async fn report(tx: &TenantTx, facts: DayFacts) -> Result<DayCloseReport, ApiError> {
    let is_complete = facts.is_complete();
    let DayFacts {
        day,
        shifts,
        cash,
        tender_totals,
        devices,
        ..
    } = facts;
    let time_zone = zone_at(tx, day.outlet_id, day.starts_at).await?;
    let non_cash_payment_count = payments::count(tx, &day).await?;
    let values =
        || -> Vec<Value> { vec![tx.tenant_id().into(), day.outlet_id.into(), day.date.into()] };
    // An operation with no readable time is counted on the day it arrived, so it is counted
    // somewhere. One with no outlet belongs to no outlet.
    let quarantined_operation_count = count(
        tx,
        "select count(*) as n from sync_quarantine
         where tenant_id = $1 and outlet_id = $2
           and business_date(coalesce(op_created_at, received_at), $2) = $3",
        values(),
    )
    .await?;
    let unknown_shift_operation_count = count(
        tx,
        "select (select count(*) from sale s
                 where s.tenant_id = $1 and s.outlet_id = $2 and s.business_date = $3
                   and not exists (select 1 from shift h
                                   where h.tenant_id = s.tenant_id and h.id = s.shift_id))
              + (select count(*) from shift_orphan_op o
                 where o.tenant_id = $1 and o.outlet_id = $2
                   and business_date(o.received_at, $2) = $3
                   and not exists (select 1 from shift h
                                   where h.tenant_id = o.tenant_id and h.id = o.shift_id)) as n",
        values(),
    )
    .await?;
    Ok(DayCloseReport {
        outlet_id: day.outlet_id.to_string(),
        business_date: day.date.to_string(),
        time_zone,
        business_day_starts_at: utc_text(day.starts_at),
        business_day_ends_at: utc_text(day.ends_at),
        generated_at: utc_text(TimeDateTimeWithTimeZone::now_utc()),
        is_complete,
        tender_totals,
        cash,
        shifts: shifts_of(tx, shifts).await?,
        devices,
        non_cash_payment_count,
        quarantined_operation_count,
        unknown_shift_operation_count,
    })
}

pub(super) async fn summary(
    tx: &TenantTx,
    outlet_id: Uuid,
    date: TimeDate,
) -> Result<DayCloseSummary, ApiError> {
    let facts = facts(tx, outlet_id, date).await?;
    Ok(DayCloseSummary {
        business_date: date.to_string(),
        is_complete: facts.is_complete(),
        open_shift_count: facts.open_shift_count,
        pending_device_count: facts.pending_device_count,
        pending_device_names: facts
            .devices
            .into_iter()
            .filter(|device| device.may_have_pending_sales)
            .map(|device| device.device_name)
            .collect(),
        cash_difference: facts.cash.cash_difference,
        tender_totals: facts.tender_totals,
    })
}
