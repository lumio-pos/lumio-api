use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, prelude::Uuid};

use super::{
    error::{ApiError, database_error},
    subscription,
};
use crate::{
    billing::lock_subscription,
    db::{TenantTx, entity::outlet},
};

/// Refuses a write of a tenant whose subscription is `read_only` (`docs/contract/conventions.md`,
/// "Read-only tenant"). It reads the row inside the transaction of the write, so the answer and
/// the write see the same row. It takes no lock: the app role cannot update the row, a payment only
/// lifts the block, and a write that passed just before a suspension counts as before it.
pub(super) async fn ensure_writable(tx: &TenantTx) -> Result<(), ApiError> {
    if subscription::load_in(tx).await?.is_read_only() {
        return Err(ApiError::TenantReadOnly);
    }
    Ok(())
}

/// As `ensure_writable`, except that a `read_only` tenant with no active outlet may add one, or it
/// could never be invoiced and pay. The lock lets only one of two creates at the same time pass.
/// The outlet `id` itself does not count, so a repeat of that create is answered as a repeat.
pub(super) async fn ensure_can_create_outlet(tx: &TenantTx, id: Uuid) -> Result<(), ApiError> {
    if !subscription::load_in(tx).await?.is_read_only() {
        return Ok(());
    }
    lock_subscription(tx).await.map_err(database_error)?;
    let active = outlet::Entity::find()
        .filter(outlet::Column::ArchivedAt.is_null())
        .filter(outlet::Column::Id.ne(id))
        .count(tx)
        .await
        .map_err(database_error)?;
    if active > 0 {
        return Err(ApiError::TenantReadOnly);
    }
    Ok(())
}
