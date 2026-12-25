// The letter of a device, `A` to `Z`, which no other device of its outlet that is not revoked holds
// (`docs/contract/devices.md`, "Device").

use sea_orm::{ConnectionTrait, DbBackend, Statement, prelude::Uuid};

use crate::{
    api::error::{ApiError, database_error},
    db::TenantTx,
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

/// The letter for a new device of the outlet, or none when 26 devices that are not revoked hold them
/// all. A till starts its receipt numbers with its letter and a counter that begins at 1, so the
/// first letter that no device ever had in the outlet comes first. When there is none, a letter
/// comes back: one whose devices sold nothing first, then the one given out the longest ago.
///
/// A device that comes back to the outlet, `returning`, first gets a letter that only it had there,
/// because its counter goes on.
///
/// The device row has only the letter of today. The letters of devices that moved away are in the
/// audit entries of the enrolments, which are kept as long as the tenant. An enrolment and its entry
/// have the same instant, the start of their transaction, so the entry is found by the index on
/// `at` and not by reading the whole log, where every sale writes too. The look for a sale is
/// ordered by the receipt number for the same reason: it makes PostgreSQL take the index of a device.
/// It asks for a sale in any outlet: no index has the device and the outlet, so a filter on the
/// outlet could read every sale of a till that sold elsewhere.
pub(super) async fn next(
    tx: &TenantTx,
    outlet_id: Uuid,
    returning: Option<Uuid>,
) -> Result<Option<String>, ApiError> {
    tx.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "with held as (
             select d.device_letter::text as letter, d.id as device_id, d.enrolled_at as at,
                    d.revoked_at is null as in_use
             from device d
             where d.tenant_id = $1 and d.outlet_id = $2
             union all
             select a.after ->> 'deviceLetter', e.device_id, e.enrolled_at, false
             from device_enrolment e
             join audit_event a on a.tenant_id = e.tenant_id and a.at = e.enrolled_at
                  and a.entity_id = e.device_id and a.action in ('device.enrol', 'device.reenrol')
             where e.tenant_id = $1 and e.outlet_id = $2
         )
         select l.letter
         from (select chr(64 + n) as letter from generate_series(1, 26) n) l
         left join held h on h.letter = l.letter
         group by l.letter
         having bool_or(h.in_use) is not true
         order by bool_and(h.device_id = $3::uuid) is not true,
                  bool_or((
                      select true from sale s
                      where s.tenant_id = $1 and s.device_id = h.device_id
                      order by s.receipt_number limit 1
                  )) is true,
                  max(h.at) nulls first, l.letter
         limit 1",
        [tx.tenant_id().into(), outlet_id.into(), returning.into()],
    ))
    .await
    .map_err(database_error)?
    .map(|row| row.try_get("", "letter"))
    .transpose()
    .map_err(database_error)
}

/// Holds the letters of the outlet and takes the next one, or refuses with `E-170006`.
pub(super) async fn take(
    tx: &TenantTx,
    outlet_id: Uuid,
    returning: Option<Uuid>,
) -> Result<String, ApiError> {
    lock(tx, outlet_id).await?;
    next(tx, outlet_id, returning)
        .await?
        .ok_or(ApiError::DeviceLettersUsed)
}
