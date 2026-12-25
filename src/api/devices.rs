// Cashier devices: a till is enrolled to one outlet with a short code and keeps its credential
// fresh with a proof signed by its own key (`docs/contract/devices.md`).

pub(super) mod enrol;
pub(super) mod enrolment_code;
mod letter;
pub(super) mod manage;
pub(super) mod principal;
pub(super) mod refresh;
pub(super) mod staff;
mod state;

pub(super) use state::{DRAIN_WINDOW, DeviceState, OFFLINE_LIMIT};

use sea_orm::prelude::TimeDateTimeWithTimeZone;
use serde::Serialize;
use serde_json::{Value, json};
use utoipa::ToSchema;

use super::subscription::utc_text;
use crate::{db::entity::device, identity};

/// A cashier device: a till that is enrolled to one outlet. The public key, the epoch and the tokens are never in a response.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Device {
    /// Device id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    id: String,
    /// Label in the back office. Starts as `Till` and the device letter. Not unique.
    #[schema(min_length = 1, max_length = 100, examples("Till A"))]
    name: String,
    /// The outlet the device is enrolled to.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// One letter, `A` to `Z`, that no other device of the outlet that is not revoked holds. It starts the order numbers of the device. A device keeps its letter when it is enrolled again in the same outlet.
    #[schema(pattern = "^[A-Z]$", examples("A"))]
    device_letter: String,
    #[schema(inline)]
    state: DeviceState,
    /// When the current enrolment began.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    enrolled_at: String,
    /// The last sync call of the device that counted as contact. It starts at `enrolledAt`, and the device locks 7 days after it.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    last_contact_at: String,
    /// The last push that left nothing unsent. Null before the first.
    #[schema(required = true, format = DateTime, examples("2026-12-20T10:30:00.000Z"))]
    last_sync_at: Option<String>,
    /// How many operations and stock records the device still held after its last push, as that push said, and the operations the push skipped. 0 before the first push, so 0 says nothing while `lastSyncAt` is null.
    #[schema(format = Int32, minimum = 0, examples(0))]
    pending_operation_count: i32,
    /// When the device was revoked. Null unless `state` is `revoked`.
    #[schema(required = true, format = DateTime, examples("2026-12-21T09:00:00.000Z"))]
    revoked_at: Option<String>,
    /// When the device first enrolled.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    created_at: String,
    /// When the device last changed.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    updated_at: String,
}

impl Device {
    fn new(row: device::Model, now: TimeDateTimeWithTimeZone) -> Self {
        let state = DeviceState::of(row.revoked_at, row.last_contact_at, now);
        Self {
            id: row.id.to_string(),
            name: row.name,
            outlet_id: row.outlet_id.to_string(),
            device_letter: row.device_letter,
            state,
            enrolled_at: utc_text(row.enrolled_at),
            last_contact_at: utc_text(row.last_contact_at),
            last_sync_at: row.last_sync_at.map(utc_text),
            pending_operation_count: row.last_pending_operation_count,
            revoked_at: row.revoked_at.map(utc_text),
            created_at: utc_text(row.created_at),
            updated_at: utc_text(row.updated_at),
        }
    }
}

fn device_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10",
        "name": "Till A",
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "deviceLetter": "A",
        "state": "active",
        "enrolledAt": "2026-12-20T09:00:00.000Z",
        "lastContactAt": "2026-12-20T09:00:00.000Z",
        "lastSyncAt": null,
        "pendingOperationCount": 0,
        "revokedAt": null,
        "createdAt": "2026-12-20T09:00:00.000Z",
        "updatedAt": "2026-12-20T09:00:00.000Z",
    })
}

/// The credential of a cashier device. All tokens are opaque strings.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeviceTokens {
    /// Sent as the bearer token in the `Authorization` header.
    #[schema(
        min_length = 64,
        max_length = 64,
        pattern = "^[0-9a-f]{64}$",
        examples("5c8e2b0d4f6a1937e2b4d6f8a0c3e5b71d9f2a4c6e8b0d3f5a7c9e1b3d5f7a92")
    )]
    access_token: String,
    /// When the access token ends: 15 minutes after it was issued.
    #[schema(format = DateTime, examples("2026-12-20T09:15:00.000Z"))]
    access_expires_at: String,
    /// Sent to `refreshDeviceToken`. It works once, and a pair issued from it comes with a new one.
    #[schema(
        min_length = 64,
        max_length = 64,
        pattern = "^[0-9a-f]{64}$",
        examples("a1c3e5f70b2d4a6c8e0f1a3b5d7c9e2f4a6b8d0c1e3f5a799d1f3a5c7e2b4086")
    )]
    refresh_token: String,
    /// The id of the refresh token. It goes into the device proof of the next refresh, and is not a secret.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d20")
    )]
    refresh_token_id: String,
    /// When the refresh token ends: 30 days after it was issued.
    #[schema(format = DateTime, examples("2027-01-19T09:00:00.000Z"))]
    refresh_expires_at: String,
}

impl From<identity::DeviceTokens> for DeviceTokens {
    fn from(tokens: identity::DeviceTokens) -> Self {
        Self {
            access_token: tokens.access_token.as_str().to_owned(),
            access_expires_at: tokens.access_expires_at,
            refresh_token: tokens.refresh_token.as_str().to_owned(),
            refresh_token_id: tokens.refresh_token_id.to_string(),
            refresh_expires_at: tokens.refresh_expires_at,
        }
    }
}

fn tokens_example() -> Value {
    json!({
        "accessToken": "5c8e2b0d4f6a1937e2b4d6f8a0c3e5b71d9f2a4c6e8b0d3f5a7c9e1b3d5f7a92",
        "accessExpiresAt": "2026-12-20T09:15:00.000Z",
        "refreshToken": "a1c3e5f70b2d4a6c8e0f1a3b5d7c9e2f4a6b8d0c1e3f5a799d1f3a5c7e2b4086",
        "refreshTokenId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d20",
        "refreshExpiresAt": "2027-01-19T09:00:00.000Z",
    })
}
