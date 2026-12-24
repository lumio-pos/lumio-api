use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid};
use serde_json::{Map, Value};

use crate::db::TenantTx;

/// Who made a write: a staff member in the back office, a cashier device, or a staff member signed
/// in on a cashier device. An entry names at least one of the two.
#[derive(Clone, Copy)]
pub enum Actor {
    Staff(Uuid),
    Device(Uuid),
    StaffOnDevice { staff_id: Uuid, device_id: Uuid },
}

impl Actor {
    fn columns(self) -> (Option<Uuid>, Option<Uuid>) {
        match self {
            Self::Staff(id) => (Some(id), None),
            Self::Device(id) => (None, Some(id)),
            Self::StaffOnDevice {
                staff_id,
                device_id,
            } => (Some(staff_id), Some(device_id)),
        }
    }
}

/// Writes the audit entry of a write in the transaction of that write, so both stand or neither
/// does. `before` and `after` hold the changed fields only, and never a secret.
pub async fn record(
    tx: &TenantTx,
    actor: Actor,
    action: &str,
    entity_type: &str,
    entity_id: Uuid,
    before: Option<Value>,
    after: Option<Value>,
) -> Result<(), DbErr> {
    let (staff_id, device_id) = actor.columns();
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "insert into audit_event
             (tenant_id, actor_staff_id, actor_device_id, action, entity_type, entity_id, before,
              after)
         values ($1, $2, $3, $4, $5, $6, $7::text::jsonb, $8::text::jsonb)",
        [
            tx.tenant_id().into(),
            staff_id.into(),
            device_id.into(),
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

    /// Whether nothing but `field` changed.
    pub fn is_only(&self, field: &str) -> bool {
        self.after.keys().all(|key| key == field)
    }

    /// The changed fields as they were and as they are, one JSON object each.
    pub fn into_before_and_after(self) -> (Value, Value) {
        (Value::Object(self.before), Value::Object(self.after))
    }

    /// Writes the audit entry of an update that made these changes.
    pub async fn write(
        self,
        tx: &TenantTx,
        actor: Actor,
        action: &str,
        entity_type: &str,
        entity_id: Uuid,
    ) -> Result<(), DbErr> {
        let (before, after) = self.into_before_and_after();
        record(
            tx,
            actor,
            action,
            entity_type,
            entity_id,
            Some(before),
            Some(after),
        )
        .await
    }
}
