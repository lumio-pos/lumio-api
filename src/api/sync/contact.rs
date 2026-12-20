// A sync call is contact: the server writes the time of it on the device row, which decides when
// the device locks (`docs/contract/sync.md`, "Contact").

use sea_orm::{
    ConnectionTrait, DbBackend, DbErr, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};

use crate::db::TenantTx;

/// Writes the last contact of the device, unless the last one is within the minute, so a device
/// that calls in a loop does not write on every call. Returns the new time, or none when nothing
/// was written.
pub(in crate::api) async fn record(
    tx: &TenantTx,
    device_id: Uuid,
) -> Result<Option<TimeDateTimeWithTimeZone>, DbErr> {
    tx.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "update device set last_contact_at = now()
         where tenant_id = $1 and id = $2 and last_contact_at <= now() - interval '1 minute'
         returning last_contact_at",
        [tx.tenant_id().into(), device_id.into()],
    ))
    .await?
    .map(|row| row.try_get_by_index(0))
    .transpose()
}
