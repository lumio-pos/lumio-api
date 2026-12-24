use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid};
use serde_json::Value;

/// Who acted on the platform side.
pub(crate) struct Actor<'a> {
    pub name: &'a str,
    /// None for a server command, which has a typed name and no account.
    pub staff_id: Option<Uuid>,
}

/// Writes the entry of an action to the log of Lumio staff, in the transaction of that action, so
/// both stand or neither does. `details` never holds a secret.
pub(crate) async fn record(
    tx: &impl ConnectionTrait,
    actor: Actor<'_>,
    action: &str,
    details: Option<Value>,
) -> Result<(), DbErr> {
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "insert into platform_audit (actor, action, staff_id, details)
         values ($1, $2, $3, $4::text::jsonb)",
        [
            actor.name.into(),
            action.into(),
            actor.staff_id.into(),
            details.map(|details| details.to_string()).into(),
        ],
    ))
    .await?;
    Ok(())
}
