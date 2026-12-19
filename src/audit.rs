use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid};
use serde_json::{Map, Value};

use crate::db::TenantTx;

/// Writes the audit entry of a write in the transaction of that write, so both stand or neither
/// does. `before` and `after` hold the changed fields only, and never a secret.
pub async fn record(
    tx: &TenantTx,
    staff_id: Uuid,
    action: &str,
    entity_type: &str,
    entity_id: Uuid,
    before: Option<Value>,
    after: Option<Value>,
) -> Result<(), DbErr> {
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "insert into audit_event
             (tenant_id, actor_staff_id, action, entity_type, entity_id, before, after)
         values ($1, $2, $3, $4, $5, $6::text::jsonb, $7::text::jsonb)",
        [
            tx.tenant_id().into(),
            staff_id.into(),
            action.into(),
            entity_type.into(),
            entity_id.into(),
            before.map(|value| value.to_string()).into(),
            after.map(|value| value.to_string()).into(),
        ],
    ))
    .await?;
    Ok(())
}

/// The fields a write changed, as they were and as they are, for the `before` and `after` of its
/// audit entry. A field that did not change is never recorded.
#[derive(Default)]
pub struct Changes {
    before: Map<String, Value>,
    after: Map<String, Value>,
}

impl Changes {
    pub fn record(&mut self, field: &str, before: impl Into<Value>, after: impl Into<Value>) {
        self.before.insert(field.to_owned(), before.into());
        self.after.insert(field.to_owned(), after.into());
    }

    pub fn is_empty(&self) -> bool {
        self.after.is_empty()
    }

    /// Writes the audit entry of an update that made these changes.
    pub async fn write(
        self,
        tx: &TenantTx,
        staff_id: Uuid,
        action: &str,
        entity_type: &str,
        entity_id: Uuid,
    ) -> Result<(), DbErr> {
        record(
            tx,
            staff_id,
            action,
            entity_type,
            entity_id,
            Some(Value::Object(self.before)),
            Some(Value::Object(self.after)),
        )
        .await
    }
}
