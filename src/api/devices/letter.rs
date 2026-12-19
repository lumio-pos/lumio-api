// The letter of a device, `A` to `Z`, which no other device of its outlet that is not revoked holds
// (`docs/contract/devices.md`, "Device").

use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, QueryFilter, QuerySelect, Statement,
    prelude::Uuid,
};

use crate::{
    api::error::{ApiError, database_error},
    db::{TenantTx, entity::device},
};

/// Holds the letters of the outlet until the end of the transaction, so two enrolments at once
/// take two letters. The unique index of the migration only stops one that this did not order.
async fn lock(tx: &TenantTx, outlet_id: Uuid) -> Result<(), ApiError> {
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select pg_advisory_xact_lock(hashtextextended($1, 0))",
        [format!("device_letter:{outlet_id}").into()],
    ))
    .await
    .map_err(database_error)?;
    Ok(())
}

/// The first letter that no device of the outlet that is not revoked holds, or none when all 26
/// are taken.
pub(super) async fn first_free(tx: &TenantTx, outlet_id: Uuid) -> Result<Option<String>, ApiError> {
    let taken: Vec<String> = device::Entity::find()
        .select_only()
        .column(device::Column::DeviceLetter)
        .filter(device::Column::OutletId.eq(outlet_id))
        .filter(device::Column::RevokedAt.is_null())
        .into_tuple()
        .all(tx)
        .await
        .map_err(database_error)?;
    Ok(('A'..='Z')
        .map(String::from)
        .find(|letter| !taken.contains(letter)))
}

/// Holds the letters of the outlet and takes the first free one, or refuses with `E-170006`.
pub(super) async fn take(tx: &TenantTx, outlet_id: Uuid) -> Result<String, ApiError> {
    lock(tx, outlet_id).await?;
    first_free(tx, outlet_id)
        .await?
        .ok_or(ApiError::DeviceLettersUsed)
}
