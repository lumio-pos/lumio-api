use std::time::Duration;

use sea_orm::{ColumnTrait, Condition, prelude::TimeDateTimeWithTimeZone};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::db::entity::device;

// A device that has not called a sync route for longer than this sells no more until it does.
pub(in crate::api) const OFFLINE_LIMIT: Duration = Duration::from_secs(7 * 24 * 60 * 60);

// A revoked device may push its queue for this long after the revoke. It equals the offline limit
// today, but it is another rule, so a change to one must not move the other.
pub(in crate::api) const DRAIN_WINDOW: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Where a device is, worked out on every read from `revokedAt` and the last contact.
///
/// - `active`: the device may sync and sell.
/// - `locked`: the last contact was more than 7 days ago. The device still syncs and pushes, and its next contact makes it `active`.
/// - `revoked`: a manager revoked it, or it was enrolled again. It is accepted by `pushOperations` only, and gets 403 `E-170005` on every other route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("active"))]
pub enum DeviceState {
    Active,
    Locked,
    Revoked,
}

impl DeviceState {
    /// The state of a device at `now`. A revoked device is `revoked` whatever its last contact.
    pub fn of(
        revoked_at: Option<TimeDateTimeWithTimeZone>,
        last_contact_at: TimeDateTimeWithTimeZone,
        now: TimeDateTimeWithTimeZone,
    ) -> Self {
        if revoked_at.is_some() {
            Self::Revoked
        } else if last_contact_at + OFFLINE_LIMIT < now {
            Self::Locked
        } else {
            Self::Active
        }
    }

    /// The devices that are in this state at `now`, as a condition of a query. It gives the same
    /// answer as `of`, so a filter by state can run before paging.
    pub fn holds(self, now: TimeDateTimeWithTimeZone) -> Condition {
        let cutoff = now - OFFLINE_LIMIT;
        match self {
            Self::Revoked => Condition::all().add(device::Column::RevokedAt.is_not_null()),
            Self::Locked => Condition::all()
                .add(device::Column::RevokedAt.is_null())
                .add(device::Column::LastContactAt.lt(cutoff)),
            Self::Active => Condition::all()
                .add(device::Column::RevokedAt.is_null())
                .add(device::Column::LastContactAt.gte(cutoff)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    fn now() -> TimeDateTimeWithTimeZone {
        TimeDateTimeWithTimeZone::now_utc()
    }

    #[test]
    fn the_state_follows_the_revoke_and_the_last_contact() {
        let now = now();
        let table = [
            ("a fresh contact", None, now, DeviceState::Active),
            ("6 days ago", None, now - 6 * DAY, DeviceState::Active),
            (
                "exactly 7 days ago",
                None,
                now - 7 * DAY,
                DeviceState::Active,
            ),
            (
                "just over 7 days ago",
                None,
                now - 7 * DAY - Duration::from_millis(1),
                DeviceState::Locked,
            ),
            ("a month ago", None, now - 30 * DAY, DeviceState::Locked),
            (
                "a clock ahead of ours",
                None,
                now + DAY,
                DeviceState::Active,
            ),
            ("revoked, in contact", Some(now), now, DeviceState::Revoked),
            (
                "revoked, locked",
                Some(now),
                now - 30 * DAY,
                DeviceState::Revoked,
            ),
        ];
        for (case, revoked_at, last_contact_at, expected) in table {
            assert_eq!(
                DeviceState::of(revoked_at, last_contact_at, now),
                expected,
                "{case}"
            );
        }
    }
}
