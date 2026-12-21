// The writes of the rollups that the sales reports read (`docs/contract/reports-owner-app.md`). A
// sale adds itself when the server stores it, and a refund when it is made, in the transaction
// that holds them, so a rollback takes the rollup back with the sale, and a sale or refund that is
// seen twice is counted once because the callers reach this only for a new row.
//
// Every write takes the stock lock of the outlet first. The stock writers take it too, and a
// transaction that holds it is the only one of its outlet that touches a rollup row, so the rows
// can be taken in any order without two pushes waiting on each other in a cycle. The lock comes
// after the device, the shift and the sale, and before the rollup rows, as everywhere else.

use sea_orm::{
    ConnectionTrait, DbBackend, DbErr, Statement,
    prelude::{TimeDate, Uuid},
};

use crate::{api::stock::lock_outlet, db::TenantTx};

/// The channel that tells the owner dashboard a rollup row changed. The payload is the tenant id.
pub(in crate::api) const CHANNEL: &str = "owner_dashboard";

// Reads the stored sale, so the rollup is what the sale table holds and never a second reading of
// the payload. The sale is counted as it is, flagged or free, because a report shows every sale.
//
// The `returning` tells the owner dashboard that a row changed. PostgreSQL delivers a notification
// when the transaction commits and drops it when the transaction or the savepoint rolls back, so a
// sale that is refused, deferred or lost to a failed push never reaches a stream, and a stream that
// reads after the notification sees the row. The payload is the tenant and nothing else.
const ADD_SALE: &str = "insert into daily_sales_rollup as r
         (tenant_id, business_date, outlet_id, sales_count, items_amount, discount_amount,
          tax_amount, total_amount)
     select tenant_id, business_date, outlet_id, 1, items_amount, discount_amount, tax_amount,
            total_amount
     from sale
     where tenant_id = $1 and id = $2
     on conflict (tenant_id, business_date, outlet_id) do update set
         sales_count = r.sales_count + excluded.sales_count,
         items_amount = r.items_amount + excluded.items_amount,
         discount_amount = r.discount_amount + excluded.discount_amount,
         tax_amount = r.tax_amount + excluded.tax_amount,
         total_amount = r.total_amount + excluded.total_amount
     returning pg_notify($3, r.tenant_id::text)";

// One row for each item, so two lines of one item in a sale reach the upsert as one row: a
// statement that updates a row twice is refused, and that refusal would end the whole push. The
// discount of a line is what is left of its amount after the discounts, the order discounts
// included. The name is the one of the latest line of the sale.
const ADD_ITEMS: &str = "insert into daily_item_sales_rollup as r
         (tenant_id, business_date, outlet_id, item_id, item_name, quantity, items_amount,
          discount_amount)
     select s.tenant_id, s.business_date, s.outlet_id, l.item_id,
            (array_agg(l.item_name order by l.position desc, l.id desc))[1],
            sum(l.quantity), sum(l.line_amount), sum(l.line_amount - l.net_amount)
     from sale s
     join sale_line l on l.tenant_id = s.tenant_id and l.sale_id = s.id
     where s.tenant_id = $1 and s.id = $2
     group by s.tenant_id, s.business_date, s.outlet_id, l.item_id
     on conflict (tenant_id, business_date, outlet_id, item_id) do update set
         item_name = excluded.item_name,
         quantity = r.quantity + excluded.quantity,
         items_amount = r.items_amount + excluded.items_amount,
         discount_amount = r.discount_amount + excluded.discount_amount";

const ADD_REFUND: &str = "insert into daily_sales_rollup as r
         (tenant_id, business_date, outlet_id, refund_amount, refund_tax_amount)
     values ($1, $2, $3, $4, $5)
     on conflict (tenant_id, business_date, outlet_id) do update set
         refund_amount = r.refund_amount + excluded.refund_amount,
         refund_tax_amount = r.refund_tax_amount + excluded.refund_tax_amount
     returning pg_notify($6, r.tenant_id::text)";

/// Adds a sale that was just stored, with its lines, to the rollups of its outlet and business
/// date. The caller reaches it only for a sale that is new, after the lines are stored, so a sale
/// the server held already never counts twice.
pub(in crate::api) async fn add_sale(
    tx: &TenantTx,
    outlet_id: Uuid,
    sale_id: Uuid,
) -> Result<(), DbErr> {
    lock_outlet(tx, outlet_id).await?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        ADD_SALE,
        [tx.tenant_id().into(), sale_id.into(), CHANNEL.into()],
    ))
    .await?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        ADD_ITEMS,
        [tx.tenant_id().into(), sale_id.into()],
    ))
    .await?;
    Ok(())
}

/// Adds a refund that was just stored to the rollup of the outlet on the business date of the
/// refund, which is not the date of its sale. A refund of 0 changes nothing and adds no row. The
/// caller reaches it only for a refund that is new.
pub(in crate::api) async fn add_refund(
    tx: &TenantTx,
    outlet_id: Uuid,
    business_date: TimeDate,
    total_amount: i64,
    tax_amount: i64,
) -> Result<(), DbErr> {
    if total_amount == 0 && tax_amount == 0 {
        return Ok(());
    }
    lock_outlet(tx, outlet_id).await?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        ADD_REFUND,
        [
            tx.tenant_id().into(),
            business_date.into(),
            outlet_id.into(),
            total_amount.into(),
            tax_amount.into(),
            CHANNEL.into(),
        ],
    ))
    .await?;
    Ok(())
}
