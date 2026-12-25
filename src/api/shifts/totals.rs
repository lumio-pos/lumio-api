// The totals per tender of one shift or of one business day of an outlet. `getShift`,
// `forceCloseShift`, `getShiftReport` and the day close read them from here, so the four never
// disagree.

use sea_orm::{DbBackend, FromQueryResult, Statement, Value, prelude::Uuid};

use super::TenderTotal;
use crate::{
    api::{
        business_day::BusinessDay,
        error::{ApiError, database_error},
        fields::stored_name,
        tenders::TenderKind,
    },
    db::TenantTx,
};

/// Which sales and refunds a total covers.
pub(in crate::api) enum Scope<'a> {
    /// The sales of the shift and the refunds that name it.
    Shift(Uuid),
    /// The sales of the shifts of the business day, the refunds that name one of those shifts, and
    /// the refunds that name no shift and were made in the business day. A sale counts in the day
    /// of its shift, never in its own business date.
    Day(&'a BusinessDay),
}

// The shifts of a business day, with the parameters of `day_values`. A macro, so `concat!` can put
// it in both conditions below and the day rule is written once.
macro_rules! day_shifts {
    () => {
        "select h.id from shift h
         where h.tenant_id = $1 and h.outlet_id = $2 and h.business_date = $3"
    };
}

// The two conditions of a business day, with the parameters of `day_values`. Both the totals and
// the list of non-cash payments of the day use them, so the two cover the same rows.
pub(in crate::api) const DAY_SALES: &str = concat!("s.shift_id in (", day_shifts!(), ")");
// The range on `created_at` lets the refunds with no shift use the index of the outlet. The
// business date keeps it exact.
pub(in crate::api) const DAY_REFUNDS: &str = concat!(
    "(r.shift_id in (",
    day_shifts!(),
    ")
    or (r.shift_id is null and r.outlet_id = $2 and r.created_at >= $4 and r.created_at < $5
        and r.business_date = $3))"
);

pub(in crate::api) fn day_values(tx: &TenantTx, day: &BusinessDay) -> Vec<Value> {
    vec![
        tx.tenant_id().into(),
        day.outlet_id.into(),
        day.date.into(),
        day.starts_at.into(),
        day.ends_at.into(),
    ]
}

#[derive(FromQueryResult)]
struct TotalRow {
    tender_id: Uuid,
    tender_name: String,
    kind: String,
    payment_count: i64,
    paid_amount: i64,
    refunded_amount: i64,
}

/// One row for each tender that took a payment or paid a refund in the scope, by name.
pub(in crate::api) async fn tender_totals(
    tx: &TenantTx,
    scope: Scope<'_>,
) -> Result<Vec<TenderTotal>, ApiError> {
    // `$2` is the shift for a shift and the outlet for a day, each with its own conditions.
    let (sales, refunds, values) = match scope {
        Scope::Shift(shift_id) => (
            "s.shift_id = $2",
            "r.shift_id = $2",
            vec![tx.tenant_id().into(), shift_id.into()],
        ),
        Scope::Day(day) => (DAY_SALES, DAY_REFUNDS, day_values(tx, day)),
    };
    // The amount of a payment is what was applied to the bill, so for cash it is already less the
    // change and nothing is taken off again. The name and the kind are those of the payment in the
    // latest sale. A refund of 0 pays nothing back, so it makes no row of its own.
    let rows = TotalRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!(
            "with paid as (
                 select t.tender_id,
                        count(*) as payment_count,
                        sum(t.amount)::bigint as paid_amount,
                        (array_agg(t.kind order by s.sold_at desc, s.id desc, t.id desc))[1] as kind,
                        (array_agg(t.name order by s.sold_at desc, s.id desc, t.id desc))[1] as name
                 from sale s
                 join sale_tender t on t.tenant_id = s.tenant_id and t.sale_id = s.id
                 where s.tenant_id = $1 and {sales}
                 group by t.tender_id
             ), refunded as (
                 select r.tender_id, max(r.kind) as kind,
                        sum(r.total_amount)::bigint as refunded_amount
                 from refund r
                 where r.tenant_id = $1 and r.total_amount > 0 and {refunds}
                 group by r.tender_id
             )
             select coalesce(p.tender_id, f.tender_id) as tender_id,
                    coalesce(p.name, d.name::text) as tender_name,
                    coalesce(p.kind, f.kind) as kind,
                    coalesce(p.payment_count, 0)::bigint as payment_count,
                    coalesce(p.paid_amount, 0)::bigint as paid_amount,
                    coalesce(f.refunded_amount, 0)::bigint as refunded_amount
             from paid p
             full join refunded f on f.tender_id = p.tender_id
             left join tender d on d.tenant_id = $1 and d.id = f.tender_id
             order by lower(coalesce(p.name, d.name::text)), tender_id"
        ),
        values,
    ))
    .all(tx)
    .await
    .map_err(database_error)?;
    rows.into_iter()
        .map(|row| {
            Ok(TenderTotal {
                tender_id: row.tender_id.to_string(),
                tender_name: row.tender_name,
                kind: stored_name::<TenderKind>("tender kind", &row.kind)?,
                payment_count: row.payment_count,
                paid_amount: row.paid_amount,
                refunded_amount: row.refunded_amount,
                net_amount: row
                    .paid_amount
                    .checked_sub(row.refunded_amount)
                    .ok_or(ApiError::Internal)?,
            })
        })
        .collect()
}
