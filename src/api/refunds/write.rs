// The writes and checks of `refund_sale` that are one statement each. Each takes the open
// transaction of the refund, which holds the lock on the sale.

use axum::response::Response;
use sea_orm::{
    ConnectionTrait, DbBackend, EntityTrait, QuerySelect, Statement, prelude::Uuid,
    sea_query::LockType,
};

use super::StockAction;
use crate::{
    api::{
        error::{ApiError, database_error},
        fields::stored_name,
        shifts::ShiftStatus,
        stock,
        sync::shift::lock_shift,
        tenders::TenderKind,
    },
    db::{
        TenantTx,
        entity::{sale_line, shift},
    },
};

pub(super) struct Planned<'a> {
    pub(super) row: &'a sale_line::Model,
    pub(super) quantity: i32,
    pub(super) action: StockAction,
    pub(super) amount: i64,
    pub(super) tax: i64,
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

// Adds the refund to the counters of its lines. A line that does not move means the sale changed
// under the lock, which nothing can do.
pub(super) async fn count_refunded(
    tx: &TenantTx,
    sale_id: Uuid,
    planned: &[Planned<'_>],
) -> Result<(), ApiError> {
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
                    .map(|line| line.quantity)
                    .collect::<Vec<_>>()
                    .into(),
                planned
                    .iter()
                    .map(|line| line.amount)
                    .collect::<Vec<_>>()
                    .into(),
            ],
        ))
        .await
        .map_err(database_error)?;
    if usize::try_from(result.rows_affected()).ok() != Some(planned.len()) {
        tracing::error!(%sale_id, "a refund counted fewer lines than it names");
        return Err(ApiError::Internal);
    }
    Ok(())
}

// The sale is `refunded` when no line has a quantity left, and `partially_refunded` until then. A
// sale never goes back to `paid`.
pub(super) async fn set_status(tx: &TenantTx, sale_id: Uuid) -> Result<(), ApiError> {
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
    .await
    .map_err(database_error)?;
    Ok(())
}

// The cash that leaves the drawer: a movement of the shift, and the sum of its refunds, which
// lowers its expected cash. The shift row is locked already.
pub(super) async fn pay_cash(
    tx: &TenantTx,
    shift_id: Uuid,
    amount: i64,
    staff_id: Uuid,
    clock: &stock::Clock,
) -> Result<Uuid, ApiError> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "insert into cash_movement (tenant_id, id, shift_id, kind, amount, created_by, created_at)
             values ($1, uuidv7(), $2, 'cash_refund', $3, $4, $5)
             returning id",
            [
                tx.tenant_id().into(),
                shift_id.into(),
                amount.into(),
                staff_id.into(),
                clock.at.into(),
            ],
        ))
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!(%shift_id, "the insert of a cash movement returned no row");
            ApiError::Internal
        })?;
    let id = row.try_get("", "id").map_err(database_error)?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "update shift set cash_refunds = cash_refunds + $3 where tenant_id = $1 and id = $2",
        [tx.tenant_id().into(), shift_id.into(), amount.into()],
    ))
    .await
    .map_err(database_error)?;
    Ok(id)
}
