// The writes of the rollups that the sales reports read (`docs/contract/reports-owner-app.md`). A
// sale and a refund add themselves when the server stores them, in the transaction that holds them,
// so a rollback takes the rollup back with the sale, and a sale or refund that is seen twice is
// counted once because the callers reach this only for a new row.
//
// Every write takes the stock lock of the outlet first. The stock writers take it too, and a
// transaction that holds it is the only one of its outlet that touches a rollup row, so the rows
// can be taken in any order without two pushes waiting on each other in a cycle. The lock comes
// after the device, the shift and the sale, and before the rollup rows, as everywhere else.

use sea_orm::{ConnectionTrait, DbBackend, DbErr, EntityTrait, Statement, prelude::Uuid};

use crate::{
    api::{
        refunds::{
            amounts::{LineFacts, line_taxes},
            write::sold_lines,
        },
        stock::lock_outlet,
    },
    db::{TenantTx, entity::sale},
};

/// The channel that tells the owner dashboard a rollup row changed. The payload is the tenant id.
pub(in crate::api) const CHANNEL: &str = "owner_dashboard";

// Reads the stored sale, so the rollup is what the sale table holds and never a second reading of
// the payload. The sale is counted as it is, flagged or free, because a report shows every sale.
//
// The `returning` tells the owner dashboard that a row changed. PostgreSQL delivers a notification
// when the transaction commits and drops it when the transaction or the savepoint rolls back, so a
// sale that is refused, deferred or lost to a failed push never reaches a stream, and a stream that
// reads after the notification sees the row. The payload is the tenant and nothing else.
//
// The money that the shop only hands on leaves the items and the total alike, so the items less the
// discount plus the tax still give the total, also when a flagged sale taxes or discounts it.
//
// The cost of a line that is only handed on is always null, so `cost_e4 is not null` leaves those
// lines out.
const ADD_SALE: &str = "insert into daily_sales_rollup as r
         (tenant_id, business_date, outlet_id, sales_count, items_amount, discount_amount,
          tax_amount, total_amount, pass_through_amount, costed_amount, cost_e4)
     select s.tenant_id, s.business_date, s.outlet_id, 1, s.items_amount - p.amount,
            s.discount_amount, s.tax_amount, s.total_amount - p.amount, p.amount,
            p.costed_amount, p.cost_e4
     from sale s
     cross join lateral (
         select coalesce(sum(l.total_amount) filter (where l.is_pass_through), 0)::bigint
                    as amount,
                coalesce(sum(v.income) filter (where l.cost_e4 is not null), 0)::bigint
                    as costed_amount,
                coalesce(sum(l.cost_e4), 0) as cost_e4
         from sale_line l
         join unnest($4::uuid[], $5::bigint[]) as v (line_id, income) on v.line_id = l.id
         where l.tenant_id = s.tenant_id and l.sale_id = s.id) p
     where s.tenant_id = $1 and s.id = $2
     on conflict (tenant_id, business_date, outlet_id) do update set
         sales_count = r.sales_count + excluded.sales_count,
         items_amount = r.items_amount + excluded.items_amount,
         discount_amount = r.discount_amount + excluded.discount_amount,
         tax_amount = r.tax_amount + excluded.tax_amount,
         total_amount = r.total_amount + excluded.total_amount,
         pass_through_amount = r.pass_through_amount + excluded.pass_through_amount,
         costed_amount = r.costed_amount + excluded.costed_amount,
         cost_e4 = r.cost_e4 + excluded.cost_e4
     returning pg_notify($3, r.tenant_id::text)";

// One row for each item, so two lines of one item in a sale reach the upsert as one row: a
// statement that updates a row twice is refused, and that refusal would end the whole push. The
// discount of a line is what is left of its amount after the discounts, the order discounts
// included. The name is the one of the latest line of the sale.
const ADD_ITEMS: &str = "insert into daily_item_sales_rollup as r
         (tenant_id, business_date, outlet_id, item_id, item_name, quantity, items_amount,
          discount_amount, pass_through_amount, costed_amount, uncosted_amount, cost_e4)
     select s.tenant_id, s.business_date, s.outlet_id, l.item_id,
            (array_agg(l.item_name order by l.position desc, l.id desc))[1],
            coalesce(sum(l.quantity) filter (where not l.is_pass_through), 0),
            coalesce(sum(l.line_amount) filter (where not l.is_pass_through), 0),
            coalesce(sum(l.line_amount - l.net_amount) filter (where not l.is_pass_through), 0),
            coalesce(sum(l.total_amount) filter (where l.is_pass_through), 0),
            coalesce(sum(v.income) filter (where l.cost_e4 is not null), 0),
            coalesce(sum(v.income) filter (where l.cost_e4 is null and not l.is_pass_through), 0),
            coalesce(sum(l.cost_e4), 0)
     from sale s
     join sale_line l on l.tenant_id = s.tenant_id and l.sale_id = s.id
     join unnest($3::uuid[], $4::bigint[]) as v (line_id, income) on v.line_id = l.id
     where s.tenant_id = $1 and s.id = $2
     group by s.tenant_id, s.business_date, s.outlet_id, l.item_id
     on conflict (tenant_id, business_date, outlet_id, item_id) do update set
         item_name = excluded.item_name,
         quantity = r.quantity + excluded.quantity,
         items_amount = r.items_amount + excluded.items_amount,
         discount_amount = r.discount_amount + excluded.discount_amount,
         pass_through_amount = r.pass_through_amount + excluded.pass_through_amount,
         costed_amount = r.costed_amount + excluded.costed_amount,
         uncosted_amount = r.uncosted_amount + excluded.uncosted_amount,
         cost_e4 = r.cost_e4 + excluded.cost_e4";

// `came_back` is the money of a service that came back to the shop. It was no sale, so it is no
// refund of one. `waste` says that the money is gone, and the shop bears it. An item row that is
// there keeps its name.
//
// `counted` is the amount, up to what the rule pays back for the units that were left. What was paid
// above it is a loss in full, so it comes off `costed`, also for goods whose cost is unknown. Goods
// that are waste keep their cost, because the shop lost them (`docs/contract/reports-owner-app.md`,
// "Gross profit").
const ADD_REFUND: &str = "with refunded as (
         select l.item_id, l.item_name, l.position, l.id, p.came_back,
                case when l.is_pass_through then rl.amount - p.came_back
                     when l.cost_e4 is null then rl.amount - c.counted
                     else rl.amount - rl.tax_amount end as costed,
                case when l.cost_e4 is null and not l.is_pass_through
                     then c.counted - rl.tax_amount else 0 end as uncosted,
                case when rl.stock_action = 'return_to_stock'
                     then coalesce(rl.cost_e4, 0) else 0 end as cost_e4
         from refund_line rl
         join sale_line l on l.tenant_id = rl.tenant_id and l.sale_id = rl.sale_id
             and l.id = rl.sale_line_id
         cross join lateral (
             select least(rl.amount, coalesce(rl.counted_amount, rl.amount)) as counted) c
         cross join lateral (
             select case when l.is_pass_through and rl.stock_action = 'return_to_stock'
                         then c.counted else 0 end as came_back) p
         where rl.tenant_id = $1 and rl.refund_id = $2
     ), item_rows as (
         insert into daily_item_sales_rollup as r
             (tenant_id, business_date, outlet_id, item_id, item_name, pass_through_amount,
              costed_amount, uncosted_amount, cost_e4)
         select f.tenant_id, f.business_date, f.outlet_id, d.item_id,
                (array_agg(d.item_name order by d.position desc, d.id desc))[1], -sum(d.came_back),
                -sum(d.costed), -sum(d.uncosted), -sum(d.cost_e4)
         from refund f cross join refunded d
         where f.tenant_id = $1 and f.id = $2
         group by f.tenant_id, f.business_date, f.outlet_id, d.item_id
         having sum(d.came_back) <> 0 or sum(d.costed) <> 0 or sum(d.uncosted) <> 0
             or sum(d.cost_e4) <> 0
         on conflict (tenant_id, business_date, outlet_id, item_id) do update set
             pass_through_amount = r.pass_through_amount + excluded.pass_through_amount,
             costed_amount = r.costed_amount + excluded.costed_amount,
             uncosted_amount = r.uncosted_amount + excluded.uncosted_amount,
             cost_e4 = r.cost_e4 + excluded.cost_e4
     )
     insert into daily_sales_rollup as r
         (tenant_id, business_date, outlet_id, refund_amount, refund_tax_amount,
          pass_through_amount, costed_amount, cost_e4)
     select f.tenant_id, f.business_date, f.outlet_id, f.total_amount - b.came_back, f.tax_amount,
            -b.came_back, -b.costed, -b.cost_e4
     from refund f
     cross join (select coalesce(sum(came_back), 0)::bigint as came_back,
                        coalesce(sum(costed), 0)::bigint as costed,
                        coalesce(sum(cost_e4), 0) as cost_e4 from refunded) b
     where f.tenant_id = $1 and f.id = $2 and (f.total_amount > 0 or b.cost_e4 <> 0)
     on conflict (tenant_id, business_date, outlet_id) do update set
         refund_amount = r.refund_amount + excluded.refund_amount,
         refund_tax_amount = r.refund_tax_amount + excluded.refund_tax_amount,
         pass_through_amount = r.pass_through_amount + excluded.pass_through_amount,
         costed_amount = r.costed_amount + excluded.costed_amount,
         cost_e4 = r.cost_e4 + excluded.cost_e4
     returning pg_notify($3, r.tenant_id::text)";

/// Adds a sale that was just stored, with its lines, to the rollups of its outlet and business
/// date. The caller reaches it only for a sale that is new, after the lines are stored, so a sale
/// the server held already never counts twice.
pub(in crate::api) async fn add_sale(
    tx: &TenantTx,
    outlet_id: Uuid,
    sale_id: Uuid,
) -> Result<(), DbErr> {
    lock_outlet(tx, outlet_id).await?;
    let (line_ids, incomes) = line_incomes(tx, sale_id).await?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        ADD_SALE,
        [
            tx.tenant_id().into(),
            sale_id.into(),
            CHANNEL.into(),
            line_ids.clone().into(),
            incomes.clone().into(),
        ],
    ))
    .await?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        ADD_ITEMS,
        [
            tx.tenant_id().into(),
            sale_id.into(),
            line_ids.into(),
            incomes.into(),
        ],
    ))
    .await?;
    Ok(())
}

// The lines of the sale and the total of each without its tax. The tax inside a price is stored on
// the sale only, so it is split by the rule that a refund uses, and a sale and its refunds agree.
async fn line_incomes(tx: &TenantTx, sale_id: Uuid) -> Result<(Vec<Uuid>, Vec<i64>), DbErr> {
    let sale = sale::Entity::find_by_id((tx.tenant_id(), sale_id))
        .one(tx)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound(format!("the sale {sale_id} is not stored")))?;
    let lines = sold_lines(tx, sale_id).await?;
    let facts: Vec<LineFacts> = lines.iter().map(LineFacts::from).collect();
    let taxes = line_taxes(&facts, sale.is_tax_inclusive, sale.tax_amount);
    Ok(lines
        .iter()
        .zip(taxes)
        .map(|(line, tax)| (line.id, line.total_amount - tax))
        .unzip())
}

/// Adds a refund that was just stored, with its lines, to the rollups of the outlet on the business
/// date of the refund, which is not the date of its sale. A refund of 0 adds no row, unless it takes
/// back goods that have a cost. The caller reaches it only for a refund that is new.
pub(in crate::api) async fn add_refund(
    tx: &TenantTx,
    outlet_id: Uuid,
    refund_id: Uuid,
) -> Result<(), DbErr> {
    lock_outlet(tx, outlet_id).await?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        ADD_REFUND,
        [tx.tenant_id().into(), refund_id.into(), CHANNEL.into()],
    ))
    .await?;
    Ok(())
}
