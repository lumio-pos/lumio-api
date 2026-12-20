// The operation `staff_lock.report`: a till says it locked a staff profile after wrong PINs
// (`docs/contract/sync.md`, "StaffLockReportPayload").

use sea_orm::prelude::Uuid;
use serde::Deserialize;
use serde_json::Value;
use utoipa::ToSchema;

use super::{
    instant::is_utc_instant,
    push::{Refusal, SyncOperationErrorCode},
};

const MAX_FAILED_ATTEMPTS: i64 = 10;
// The schema attributes take literals only, so the test at the end of this file keeps them equal.
// The payload field of the operation is `staffLockReport`.
pub(super) const PAYLOAD_FIELD: &str = "staffLockReport";

/// What the device reports about the lock.
///
/// - `timed_lock`: the timed lock began. The server keeps the report and changes nothing.
/// - `hard_lock`: the hard lock began. A manager must release it online.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("hard_lock"))]
pub(in crate::api) enum StaffLockEvent {
    TimedLock,
    HardLock,
}

/// The payload of a `staff_lock.report` operation: a staff profile was locked on the device.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StaffLockReportPayload {
    /// Event id made on the device.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f02")
    )]
    id: String,
    /// The staff profile that was locked.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")
    )]
    staff_id: String,
    #[schema(inline)]
    #[expect(
        dead_code,
        reason = "read by the apply of the report, which is the next change"
    )]
    event: StaffLockEvent,
    /// Wrong PINs counted on this device.
    #[schema(format = Int32, minimum = 1, maximum = 10, examples(5))]
    failed_attempts: i64,
    /// The device clock when the lock began, in UTC.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    occurred_at: String,
}

impl StaffLockReportPayload {
    // The payload as the type of the operation promises it. The field in a refusal is the first
    // that breaks a rule, in the order of the schema.
    pub(super) fn check(value: &Value) -> Result<(), Refusal> {
        let refuse = |field: &str| {
            Refusal::new(
                SyncOperationErrorCode::InvalidPayload,
                format!("{PAYLOAD_FIELD}.{field}"),
            )
        };
        let payload = Self::deserialize(value).map_err(|_| {
            Refusal::new(
                SyncOperationErrorCode::InvalidPayload,
                PAYLOAD_FIELD.to_owned(),
            )
        })?;
        if Uuid::parse_str(&payload.id).is_err() {
            return Err(refuse("id"));
        }
        if Uuid::parse_str(&payload.staff_id).is_err() {
            return Err(refuse("staffId"));
        }
        if !(1..=MAX_FAILED_ATTEMPTS).contains(&payload.failed_attempts) {
            return Err(refuse("failedAttempts"));
        }
        if !is_utc_instant(&payload.occurred_at) {
            return Err(refuse("occurredAt"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use utoipa::PartialSchema;

    use super::*;

    fn payload() -> Value {
        json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f02",
            "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20",
            "event": "hard_lock",
            "failedAttempts": 5,
            "occurredAt": "2026-12-20T09:00:00.000Z",
        })
    }

    fn refused_field(value: &Value) -> String {
        StaffLockReportPayload::check(value)
            .expect_err("the payload is refused")
            .field
    }

    #[test]
    fn a_report_that_follows_the_schema_passes_and_an_unknown_field_is_ignored() {
        StaffLockReportPayload::check(&payload()).unwrap_or_else(|_| panic!("refused"));
        let mut extra = payload();
        extra["note"] = json!("x");
        StaffLockReportPayload::check(&extra).unwrap_or_else(|_| panic!("refused"));
    }

    #[test]
    fn the_refusal_names_the_first_field_that_breaks_a_rule() {
        for (field, value, refused) in [
            ("id", json!("nope"), "staffLockReport.id"),
            ("staffId", json!("nope"), "staffLockReport.staffId"),
            ("failedAttempts", json!(0), "staffLockReport.failedAttempts"),
            (
                "failedAttempts",
                json!(11),
                "staffLockReport.failedAttempts",
            ),
            ("occurredAt", json!("now"), "staffLockReport.occurredAt"),
            ("event", json!("soft_lock"), "staffLockReport"),
            ("failedAttempts", json!("5"), "staffLockReport"),
        ] {
            let mut broken = payload();
            broken[field] = value;
            assert_eq!(refused_field(&broken), refused);
        }
        assert_eq!(refused_field(&json!({})), "staffLockReport");
        assert_eq!(refused_field(&json!("text")), "staffLockReport");
    }

    #[test]
    fn the_schema_states_the_limits_of_the_check() {
        let schema = serde_json::to_value(StaffLockReportPayload::schema()).unwrap();
        let attempts = &schema["properties"]["failedAttempts"];
        assert_eq!(attempts["minimum"], 1);
        assert_eq!(attempts["maximum"], MAX_FAILED_ATTEMPTS);
    }
}
