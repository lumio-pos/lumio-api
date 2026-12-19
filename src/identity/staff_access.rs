use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid};

use crate::db::TenantTx;

/// Ends every session and token of the account linked to a staff profile, in the transaction that
/// deactivates the profile, so both stand or neither does. A profile with no account has nothing to
/// end. The function reads the account under the tenant of the transaction, so a profile of another
/// tenant is never reached.
pub async fn revoke_staff_access(tx: &TenantTx, staff_id: Uuid) -> Result<(), DbErr> {
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select identity_revoke_staff_credentials($1)",
        [staff_id.into()],
    ))
    .await?;
    Ok(())
}
