// The operation `staff_lock.report`: a till says it locked a staff profile after wrong PINs
// (`docs/contract/sync.md`, "StaffLockReportPayload").

use std::collections::BTreeSet;

use sea_orm::{ConnectionTrait, DbBackend, DbErr, EntityTrait, Statement, prelude::Uuid};
use serde::Deserialize;
use serde_json::{Value, json};
use utoipa::ToSchema;

use super::{
    change::{Reach, stamp_staff},
    instant::is_utc_instant,
    push::{Refusal, SyncOperationErrorCode, parse_uuid},
};
use crate::{
    api::{
        error::{ApiError, database_error},
        staff::scope::outlet_ids_of,
    },
    audit::{self, Actor},
    db::{TenantTx, entity::staff},
};

const MAX_FAILED_ATTEMPTS: i64 = 10;
// The schema attributes take literals only, so the test at the end of this file keeps them equal.
// The payload field of the operation is `staffLockReport`.
pub(super) const PAYLOAD_FIELD: &str = "staffLockReport";

/// What the device reports about the lock.
///
/// - `timed_lock`: the timed lock began. The server keeps the report and changes nothing.
/// - `hard_lock`: the hard lock began. A manager must release it online.
#[derive(Clone, Copy, Deserialize, ToSchema)]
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
    event: StaffLockEvent,
    /// Wrong PINs counted on this device.
    #[schema(format = Int32, minimum = 1, maximum = 10, examples(5))]
    failed_attempts: i64,
    /// The device clock when the lock began, in UTC.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    occurred_at: String,
}

impl StaffLockEvent {
    fn name(self) -> &'static str {
        match self {
            Self::TimedLock => "timed_lock",
            Self::HardLock => "hard_lock",
        }
    }
}

/// What the server needs of a report that passed its checks.
pub(super) struct StaffLockReport {
    staff_id: Uuid,
    event: StaffLockEvent,
    occurred_at: String,
}

impl StaffLockReportPayload {
    // The payload as the type of the operation promises it. The field in a refusal is the first
    // that breaks a rule, in the order of the schema.
    pub(super) fn parse(value: &Value) -> Result<StaffLockReport, Refusal> {
        let refuse = |field: &str| {
            Refusal::new(
                SyncOperationErrorCode::InvalidPayload,
                format!("{PAYLOAD_FIELD}.{field}"),
            )
        };
        // An array would also deserialise, by position, and is not the schema.
        let unreadable = || {
            Refusal::new(
                SyncOperationErrorCode::InvalidPayload,
                PAYLOAD_FIELD.to_owned(),
            )
        };
        if !value.is_object() {
            return Err(unreadable());
        }
        let payload = Self::deserialize(value).map_err(|_| unreadable())?;
        if parse_uuid(&payload.id).is_none() {
            return Err(refuse("id"));
        }
        let staff_id = parse_uuid(&payload.staff_id).ok_or_else(|| refuse("staffId"))?;
        if !(1..=MAX_FAILED_ATTEMPTS).contains(&payload.failed_attempts) {
            return Err(refuse("failedAttempts"));
        }
        if !is_utc_instant(&payload.occurred_at) {
            return Err(refuse("occurredAt"));
        }
        Ok(StaffLockReport {
            staff_id,
            event: payload.event,
            occurred_at: payload.occurred_at,
        })
    }
}

/// Applies a report in the savepoint of its operation and returns the profile it locked, if it did.
/// Only a `hard_lock` changes anything, and only when all of these hold: the pushing device is not
/// revoked, the profile is pulled by the outlet of the operation's epoch, it has a PIN that was set
/// no later than the device says the lock began, and it is not locked already. A PIN set after the
/// lock wins, because setting a PIN is how a manager releases the lock. The audit entry is written
/// whatever happened, so a report that changed nothing can still be traced.
pub(super) async fn apply(
    tx: &TenantTx,
    device_id: Uuid,
    device_revoked: bool,
    outlet_id: Uuid,
    report: &StaffLockReport,
) -> Result<Option<Uuid>, DbErr> {
    let hard = matches!(report.event, StaffLockEvent::HardLock);
    let locked = if hard && !device_revoked {
        // One conditional statement, so there is no read of the profile to go stale, and the row
        // that is locked is the row that was checked. It is the scope of the pull: a profile that is
        // deactivated, or that does not work in the outlet, is not there.
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "update staff s set lock_state = 'hard', locked_at = now()
             where s.tenant_id = $1 and s.id = $2 and s.lock_state = 'none'
               and s.pin_set_at is not null and s.pin_set_at <= $3::timestamptz
               and s.deactivated_at is null
               and (s.has_all_outlets
                    or exists (select 1 from staff_outlet o
                               where o.tenant_id = s.tenant_id and o.staff_id = s.id
                                 and o.outlet_id = $4))",
            [
                tx.tenant_id().into(),
                report.staff_id.into(),
                report.occurred_at.clone().into(),
                outlet_id.into(),
            ],
        ))
        .await?
        .rows_affected()
            == 1
    } else {
        false
    };
    audit::record(
        tx,
        Actor::Device(device_id),
        "staff.lock",
        "staff",
        report.staff_id,
        None,
        Some(json!({"event": report.event.name(), "applied": locked})),
    )
    .await?;
    Ok(locked.then_some(report.staff_id))
}

/// Stamps the profiles a batch locked, in the order of their ids. The counter row of the tenant
/// stays locked until the commit, so everything the profiles need is read first and the stamps are
/// the last statements of the transaction. Two batches that lock profiles in opposite order could
/// otherwise wait for each other.
pub(super) async fn stamp_locked(
    tx: &TenantTx,
    staff_ids: &BTreeSet<Uuid>,
) -> Result<(), ApiError> {
    let mut reaches = Vec::with_capacity(staff_ids.len());
    for staff_id in staff_ids {
        // The profile was updated by this transaction, so the row is there.
        let Some(row) = staff::Entity::find_by_id((tx.tenant_id(), *staff_id))
            .one(tx)
            .await
            .map_err(database_error)?
        else {
            continue;
        };
        let outlet_ids = outlet_ids_of(tx, *staff_id).await?;
        reaches.push((*staff_id, Reach::of(&row, &outlet_ids)));
    }
    for (staff_id, reach) in &reaches {
        stamp_staff(tx, *staff_id, reach, reach)
            .await
            .map_err(database_error)?;
    }
    Ok(())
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
        StaffLockReportPayload::parse(value)
            .map(|_| ())
            .expect_err("the payload is refused")
            .field
    }

    #[test]
    fn a_report_that_follows_the_schema_passes_and_an_unknown_field_is_ignored() {
        StaffLockReportPayload::parse(&payload()).unwrap_or_else(|_| panic!("refused"));
        let mut extra = payload();
        extra["note"] = json!("x");
        StaffLockReportPayload::parse(&extra).unwrap_or_else(|_| panic!("refused"));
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
