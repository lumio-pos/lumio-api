// The push alerts of the owner app (`docs/contract/reports-owner-app.md`, "registerPushToken"). An
// event calls `enqueue` inside its own transaction, which writes one outbox row for each token that
// may see the alert. The background job of `crate::jobs` sends the rows after the commit, through
// `FcmClient`, so an event that rolls back sends nothing and a slow FCM never slows an event.

mod fcm;
mod key;

use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid};
use serde::Serialize;
use serde_json::json;
use utoipa::{
    ToSchema,
    openapi::{Ref, Schema, Type, schema::AllOfBuilder},
};

pub(crate) use fcm::Outcome;
pub use fcm::{FCM_ENDPOINT, FcmClient};
pub use key::{FcmServiceAccount, ServiceAccountError};

use crate::{db::TenantTx, permission::Permission};

/// The kinds of push alert. The push message carries only the kind, so the app loads the data after a tap.
///
/// - `shift_closed`: a shift was closed on a device.
/// - `low_stock`: the quantity on hand of an item fell to its low-stock threshold or below. An item without a threshold sends no alert. It alerts once when the quantity crosses the threshold, and again only after the quantity has risen above it.
/// - `device_silent`: a device has had no contact for 24 hours. It alerts once, and again only after the device made contact and went silent again.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("shift_closed"))]
pub enum PushAlertType {
    ShiftClosed,
    LowStock,
    DeviceSilent,
}

impl PushAlertType {
    /// The name the outbox stores and the message carries.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::ShiftClosed => "shift_closed",
            Self::LowStock => "low_stock",
            Self::DeviceSilent => "device_silent",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        [Self::ShiftClosed, Self::LowStock, Self::DeviceSilent]
            .into_iter()
            .find(|alert| alert.name() == name)
    }

    // The permission of the screen a tap opens, so a person is woken only for what they can read.
    fn permission(self) -> Permission {
        match self {
            Self::ShiftClosed => Permission::ShiftsView,
            Self::LowStock => Permission::StockView,
            Self::DeviceSilent => Permission::DevicesView,
        }
    }
}

/// The data of a push message, which is all of the message.
#[derive(Serialize, ToSchema)]
pub(crate) struct PushAlertPayload {
    #[schema(schema_with = alert_type)]
    r#type: PushAlertType,
}

impl PushAlertPayload {
    pub(crate) fn of(alert: PushAlertType) -> Self {
        Self { r#type: alert }
    }
}

fn alert_type() -> Schema {
    AllOfBuilder::new()
        .item(Ref::from_schema_name("PushAlertType"))
        .schema_type(Type::String)
        .description(Some(
            "The kind of alert. The app loads the data after a tap.",
        ))
        .examples([json!("shift_closed")])
        .into()
}

/// Writes the alert for every token whose person is active, works in the outlet and holds the
/// permission of the alert. A role or an outlet that changed applies from the next alert. It joins
/// the transaction of the event and writes nothing when no token qualifies. A token that another
/// transaction deletes meanwhile is skipped, so the foreign key of the outbox never fails on it.
pub(crate) async fn enqueue(
    tx: &TenantTx,
    alert: PushAlertType,
    outlet_id: Uuid,
) -> Result<(), DbErr> {
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "insert into push_outbox (tenant_id, push_token_id, alert_type)
         select t.tenant_id, t.id, $2
         from push_token t
         join staff s on s.tenant_id = t.tenant_id and s.id = t.staff_id
         join role r on r.tenant_id = s.tenant_id and r.id = s.role_id
         where t.tenant_id = $1 and s.deactivated_at is null
             and (r.is_owner or $3::text = any (r.permissions))
             and (s.has_all_outlets
                  or exists (select from staff_outlet so
                             where so.tenant_id = s.tenant_id and so.staff_id = s.id
                                 and so.outlet_id = $4))
         for key share of t",
        [
            tx.tenant_id().into(),
            alert.name().into(),
            alert.permission().name().into(),
            outlet_id.into(),
        ],
    ))
    .await?;
    Ok(())
}
