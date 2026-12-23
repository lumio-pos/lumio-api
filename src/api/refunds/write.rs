// The checks and writes of a refund, for `createRefund` and for the push of a till. Each takes the
// open transaction of the refund, which holds the lock on the sale if the server has the sale.

use axum::response::Response;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Statement, prelude::Uuid, sea_query::LockType,
};
use serde_json::{Value, json};

use super::{
    StockAction,
    amounts::{self, LineFacts, Share, cost_share},
    create::RequestLine,
};
use crate::{
    api::{
        error::{ApiError, database_error},
        fields::stored_name,
        reports::rollup,
        shifts::ShiftStatus,
        stock::{
            self,
            refunds::{Plan, PlanError, RefundedLine},
        },
        sync::shift::lock_shift,
        tenders::TenderKind,
    },
    audit::{self, Actor},
    db::{
        TenantTx,
        entity::{refund, refund_line, sale, sale_line, shift},
    },
};

pub(in crate::api) struct Planned<'a> {
    pub(in crate::api) row: &'a sale_line::Model,
    pub(in crate::api) quantity: i32,
    action: StockAction,
    pub(in crate::api) amount: i64,
    pub(in crate::api) tax: i64,
    // The units that were left on the line, and what the rule pays back for them. A till that did
    // not know of another refund can take back and pay more.
    pub(in crate::api) counted: i32,
    counted_amount: i64,
}

pub(in crate::api) async fn sold_lines(
    tx: &TenantTx,
    sale_id: Uuid,
) -> Result<Vec<sale_line::Model>, DbErr> {
    sale_line::Entity::find()
        .filter(sale_line::Column::TenantId.eq(tx.tenant_id()))
        .filter(sale_line::Column::SaleId.eq(sale_id))
        .order_by_asc(sale_line::Column::Position)
        .order_by_asc(sale_line::Column::Id)
        .all(tx)
        .await
}

impl From<&sale_line::Model> for LineFacts {
    fn from(row: &sale_line::Model) -> Self {
        Self {
            id: row.id,
            position: row.position,
            quantity: row.quantity,
            is_taxed: row.tax_rate_bp.is_some(),
            net_amount: row.net_amount,
            total_amount: row.total_amount,
        }
    }
}

// What each chosen line pays back and the tax inside it. It reads no row, and the tax of a line
// follows from every line of the sale. A line with no unit left has no share, because a line that
// sold nothing cannot be divided.
pub(in crate::api) fn plan_lines<'a>(
    sale: &sale::Model,
    sold: &'a [sale_line::Model],
    chosen: &[(usize, &RequestLine)],
) -> Vec<Planned<'a>> {
    let facts: Vec<LineFacts> = sold.iter().map(LineFacts::from).collect();
    let taxes = amounts::line_taxes(&facts, sale.is_tax_inclusive, sale.tax_amount);
    chosen
        .iter()
        .map(|(at, line)| {
            let row = &sold[*at];
            let counted = line
                .quantity
                .min(row.quantity.max(0) - row.refunded_quantity);
            let share = if counted > 0 {
                amounts::share(&facts[*at], taxes[*at], row.refunded_quantity, counted)
            } else {
                Share { amount: 0, tax: 0 }
            };
            let amount = line.paid.unwrap_or(share.amount);
            Planned {
                row,
                quantity: line.quantity,
                action: line.action,
                amount,
                tax: share.tax.min(amount),
                counted,
                counted_amount: share.amount,
            }
        })
        .collect()
}

// What the units that were left do to stock. It locks the levels.
pub(in crate::api) async fn plan_stock(
    tx: &TenantTx,
    sale: &sale::Model,
    planned: &[Planned<'_>],
) -> Result<Plan, PlanError> {
    let lines: Vec<RefundedLine> = planned
        .iter()
        .filter(|line| line.counted > 0)
        .map(|line| RefundedLine {
            id: line.row.id,
            position: line.row.position,
            sold: line.row.quantity,
            refunded: line.row.refunded_quantity,
            quantity: line.counted,
            action: line.action,
        })
        .collect();
    stock::refunds::plan(tx, sale.outlet_id, sale.id, &lines).await
}

// The sum of the amounts of the lines. A line holds what the till charged, so a sum that passes an
// `i64` is a sale the server cannot add up.
pub(super) fn sum(amounts: impl Iterator<Item = i64>) -> Result<i64, ApiError> {
    i64::try_from(amounts.map(i128::from).sum::<i128>()).map_err(|_| {
        tracing::error!("the amounts of a refund do not fit an i64");
        ApiError::Internal
    })
}

// The kind of the tender, when it is on and the outlet accepts it. The kind never changes, so it
// is read once and kept on the refund.
pub(super) async fn refund_tender(
    tx: &TenantTx,
    outlet_id: Uuid,
    tender_id: Uuid,
) -> Result<TenderKind, Response> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select t.kind
             from tender t
             join outlet_tender o on o.tenant_id = t.tenant_id and o.tender_id = t.id
             where t.tenant_id = $1 and t.id = $2 and o.outlet_id = $3 and t.is_active",
            [tx.tenant_id().into(), tender_id.into(), outlet_id.into()],
        ))
        .await
        .map_err(database_error)?
        .ok_or(ApiError::RefundTenderInvalid)?;
    let kind: String = row.try_get("", "kind").map_err(database_error)?;
    Ok(stored_name("tender kind", &kind)?)
}

// Locks the shift as a push does, the advisory lock first and then the row, and checks that it is
// an open shift of the outlet, and of the device when a device refunds. A shift that does not exist
// is not told apart from one that is not open or is not the caller's. A push that closes the shift
// takes the same locks, so a refund never lands on a shift that closes under it.
pub(super) async fn lock_open_shift(
    tx: &TenantTx,
    outlet_id: Uuid,
    shift_id: Uuid,
    device_id: Option<Uuid>,
) -> Result<(), Response> {
    lock_shift(tx, shift_id).await.map_err(database_error)?;
    let row = shift::Entity::find_by_id((tx.tenant_id(), shift_id))
        .lock(LockType::NoKeyUpdate)
        .one(tx)
        .await
        .map_err(database_error)?;
    if row.is_some_and(|row| {
        row.outlet_id == outlet_id
            && row.status == ShiftStatus::Open.name()
            && device_id.is_none_or(|device_id| row.device_id == device_id)
    }) {
        Ok(())
    } else {
        Err(ApiError::RefundShiftNotOpen.into())
    }
}

// Whether the refund takes cash out of its shift. One that pays back 0 moves none.
pub(super) fn moves_cash(refund: &refund::Model) -> bool {
    refund.kind == TenderKind::Cash.name() && refund.total_amount > 0
}

// Writes the parts of a refund after its header row: lines, stock, counters, status, cash, rollup
// and audit. False when the id of the refund is the id of another cash movement, and then the
// caller takes everything back.
pub(in crate::api) async fn store_parts(
    tx: &TenantTx,
    refund: &refund::Model,
    planned: &[Planned<'_>],
    stock: &Plan,
    actor: Actor,
) -> Result<bool, DbErr> {
    let clock = stock::Clock {
        at: refund.created_at,
        business_date: refund.business_date,
    };
    refund_line::Entity::insert_many(planned.iter().map(|line| refund_line::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        refund_id: Set(refund.id),
        sale_id: Set(refund.sale_id),
        sale_line_id: Set(line.row.id),
        quantity: Set(line.quantity),
        amount: Set(line.amount),
        tax_amount: Set(line.tax),
        stock_action: Set(line.action.name().to_owned()),
        cost_e4: Set(line.row.cost_e4.map(|cost| {
            if line.counted > 0 {
                cost_share(
                    cost,
                    line.row.quantity,
                    line.row.refunded_quantity,
                    line.counted,
                )
            } else {
                0
            }
        })),
        counted_amount: Set(Some(line.counted_amount)),
    }))
    .exec_without_returning(tx)
    .await?;
    stock
        .write(
            tx,
            &stock::refunds::Stamp {
                outlet_id: refund.outlet_id,
                sale_id: refund.sale_id,
                refund_id: refund.id,
                staff_id: refund.staff_id,
            },
            &clock,
        )
        .await?;
    count_refunded(tx, refund.sale_id, planned).await?;
    set_status(tx, refund.sale_id).await?;
    if let Some(shift_id) = refund.shift_id
        && moves_cash(refund)
        && !pay_cash(
            tx,
            refund.id,
            shift_id,
            refund.total_amount,
            refund.staff_id,
            &clock,
        )
        .await?
    {
        return Ok(false);
    }
    // The refund counts on its own business date, which is the one of the clock and may be a later
    // date than the sale's. A repeat of a refund never gets here.
    rollup::add_refund(tx, refund.outlet_id, refund.id).await?;
    audit::record(
        tx,
        actor,
        "refund.create",
        "refund",
        refund.id,
        None,
        Some(audit_after(refund, planned)),
    )
    .await?;
    Ok(true)
}

// What the audit entry keeps of a refund: no cost, and the cash movement only when one was
// written.
fn audit_after(refund: &refund::Model, planned: &[Planned<'_>]) -> Value {
    let mut after = json!({
        "saleId": refund.sale_id.to_string(),
        "outletId": refund.outlet_id.to_string(),
        "tenderId": refund.tender_id.to_string(),
        "kind": refund.kind,
        "shiftId": refund.shift_id.map(|id| id.to_string()),
        "reason": refund.reason,
        "note": refund.note,
        "referenceNumber": refund.reference_number,
        "totalAmount": refund.total_amount,
        "taxAmount": refund.tax_amount,
        "flags": refund.flags,
        "lines": planned
            .iter()
            .map(|line| json!({
                "saleLineId": line.row.id.to_string(),
                "quantity": line.quantity,
                "amount": line.amount,
                "stockAction": line.action.name(),
            }))
            .collect::<Vec<Value>>(),
    });
    if moves_cash(refund) {
        after["cashMovementId"] = json!(refund.id.to_string());
    }
    after
}

// Adds the refund to the counters of its lines. A line that does not move means the sale changed
// under the lock, which nothing can do.
async fn count_refunded(
    tx: &TenantTx,
    sale_id: Uuid,
    planned: &[Planned<'_>],
) -> Result<(), DbErr> {
    let result = tx
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "update sale_line as l
             set refunded_quantity = l.refunded_quantity + v.quantity,
                 refunded_amount = l.refunded_amount + v.amount
             from unnest($3::uuid[], $4::int[], $5::bigint[]) as v (id, quantity, amount)
             where l.tenant_id = $1 and l.sale_id = $2 and l.id = v.id",
            [
                tx.tenant_id().into(),
                sale_id.into(),
                planned
                    .iter()
                    .map(|line| line.row.id)
                    .collect::<Vec<_>>()
                    .into(),
                planned
                    .iter()
                    .map(|line| line.counted)
                    .collect::<Vec<_>>()
                    .into(),
                planned
                    .iter()
                    .map(|line| line.counted_amount)
                    .collect::<Vec<_>>()
                    .into(),
            ],
        ))
        .await?;
    if usize::try_from(result.rows_affected()).ok() != Some(planned.len()) {
        return Err(DbErr::Custom(format!(
            "a refund of the sale {sale_id} counted fewer lines than it names"
        )));
    }
    Ok(())
}

// The sale is `refunded` when no line has a quantity left, and `partially_refunded` until then. A
// sale never goes back to `paid`.
async fn set_status(tx: &TenantTx, sale_id: Uuid) -> Result<(), DbErr> {
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "update sale
         set status = case
             when exists (select 1 from sale_line l
                          where l.tenant_id = $1 and l.sale_id = $2
                            and l.refunded_quantity < greatest(l.quantity, 0))
             then 'partially_refunded' else 'refunded' end
         where tenant_id = $1 and id = $2",
        [tx.tenant_id().into(), sale_id.into()],
    ))
    .await?;
    Ok(())
}

// The cash that leaves the drawer: a movement of the shift with the id of the refund, and the sum
// of its refunds, which lowers its expected cash. The shift row is locked already, if there is one.
// A push can have taken the cash before the server could store the refund, and then nothing moves
// again. False when the id is held by another movement.
pub(in crate::api) async fn pay_cash(
    tx: &TenantTx,
    refund_id: Uuid,
    shift_id: Uuid,
    amount: i64,
    staff_id: Uuid,
    clock: &stock::Clock,
) -> Result<bool, DbErr> {
    let inserted = tx
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "insert into cash_movement (tenant_id, id, shift_id, kind, amount, created_by, created_at)
             values ($1, $2, $3, 'cash_refund', $4, $5, $6)
             on conflict (tenant_id, id) do nothing",
            [
                tx.tenant_id().into(),
                refund_id.into(),
                shift_id.into(),
                amount.into(),
                staff_id.into(),
                clock.at.into(),
            ],
        ))
        .await?
        .rows_affected();
    if inserted == 0 {
        return tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select shift_id = $3 and kind = 'cash_refund' and amount = $4 as same
                 from cash_movement where tenant_id = $1 and id = $2",
                [
                    tx.tenant_id().into(),
                    refund_id.into(),
                    shift_id.into(),
                    amount.into(),
                ],
            ))
            .await?
            .ok_or_else(|| DbErr::RecordNotFound("the movement of a repeated id".to_owned()))?
            .try_get("", "same");
    }
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "update shift set cash_refunds = cash_refunds + $3 where tenant_id = $1 and id = $2",
        [tx.tenant_id().into(), shift_id.into(), amount.into()],
    ))
    .await?;
    Ok(true)
}
