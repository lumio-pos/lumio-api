// What a device must obey after a sync call (`docs/contract/sync.md`, "SyncDeviceState").

use sea_orm::prelude::TimeDateTimeWithTimeZone;
use serde::Serialize;
use utoipa::{
    ToSchema,
    openapi::{Ref, Schema, Type, schema::AllOfBuilder},
};

use crate::{
    api::{
        devices::OFFLINE_LIMIT,
        subscription::{self, SubscriptionStatus, utc_text},
    },
    client_version::ClientVersion,
};

/// Where the device stands for the server.
///
/// - `active`: the device may sync and sell.
/// - `revoked`: a manager revoked it. It finishes pushing, then wipes its local data.
#[derive(Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("active"))]
pub(in crate::api) enum SyncDeviceStatus {
    Active,
    Revoked,
}

/// The state a cashier device must obey, sent with every sync answer.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SyncDeviceState {
    #[schema(inline)]
    status: SyncDeviceStatus,
    #[schema(schema_with = subscription_status)]
    subscription: SubscriptionStatus,
    /// False when the device is revoked or `subscription.sellingAllowed` is false. A version below `minClientVersion` does not change it.
    #[schema(examples(true))]
    device_selling_allowed: bool,
    /// The last contact of the device plus 7 days. The device locks selling and the recording of stock at this instant on its monotonic clock, not on its wall clock.
    #[schema(format = DateTime, examples("2026-12-27T09:00:00.000Z"))]
    offline_lock_at: String,
    /// The lowest version of the app that the server asks for, as it is configured.
    #[schema(min_length = 1, examples("1.4.0"))]
    min_client_version: String,
    /// True when `clientVersion` is below `minClientVersion`. Sync still works and selling is not blocked.
    #[schema(examples(false))]
    update_required: bool,
}

impl SyncDeviceState {
    // The state is built from the row of the device as the call left it, so `last_contact_at` is
    // the one this call wrote or the one a call within the minute wrote.
    pub(super) fn new(
        revoked_at: Option<TimeDateTimeWithTimeZone>,
        last_contact_at: TimeDateTimeWithTimeZone,
        subscription: SubscriptionStatus,
        client_version: &ClientVersion,
        min_client_version: &ClientVersion,
    ) -> Self {
        let revoked = revoked_at.is_some();
        Self {
            status: if revoked {
                SyncDeviceStatus::Revoked
            } else {
                SyncDeviceStatus::Active
            },
            device_selling_allowed: !revoked && subscription.selling_allowed(),
            subscription,
            offline_lock_at: utc_text(last_contact_at + OFFLINE_LIMIT),
            min_client_version: min_client_version.as_str().to_owned(),
            update_required: client_version.is_below(min_client_version),
        }
    }
}

fn subscription_status() -> Schema {
    AllOfBuilder::new()
        .item(Ref::from_schema_name(SubscriptionStatus::name()))
        .schema_type(Type::Object)
        .description(Some(
            "The subscription state of the tenant, as `getSubscriptionStatus` returns it. It holds no price and no payment link.",
        ))
        .examples([subscription::example()])
        .into()
}
