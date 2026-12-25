use std::collections::HashMap;

use sea_orm::{
    ConnectionTrait, DbBackend, Statement,
    prelude::{TimeDate, TimeDateTimeWithTimeZone, TimeTime, Uuid},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use axum::response::Response;

use super::error::{ApiError, database_error, internal, invalid_field};
use crate::db::TenantTx;

const DAY: i64 = 24 * 60 * 60;

/// The zone an outlet works its business dates in.
///
/// - `Asia/Jakarta`: WIB, UTC+7.
/// - `Asia/Makassar`: WITA, UTC+8.
/// - `Asia/Jayapura`: WIT, UTC+9.
// Indonesia has no daylight saving, so each zone is a fixed offset from UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(examples("Asia/Makassar"))]
pub(super) enum OutletTimeZone {
    #[serde(rename = "Asia/Jakarta")]
    Jakarta,
    #[serde(rename = "Asia/Makassar")]
    Makassar,
    #[serde(rename = "Asia/Jayapura")]
    Jayapura,
}

impl OutletTimeZone {
    pub(super) const ALL: [Self; 3] = [Self::Jakarta, Self::Makassar, Self::Jayapura];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Jakarta => "Asia/Jakarta",
            Self::Makassar => "Asia/Makassar",
            Self::Jayapura => "Asia/Jayapura",
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|zone| zone.name() == name)
    }

    fn offset_seconds(self) -> i64 {
        match self {
            Self::Jakarta => 7 * 60 * 60,
            Self::Makassar => 8 * 60 * 60,
            Self::Jayapura => 9 * 60 * 60,
        }
    }
}

/// The local time a business date starts at, in whole minutes, written `HH:MM`.
pub(super) fn parse_cutoff(raw: &str) -> Option<TimeTime> {
    let (hours, minutes) = raw.split_once(':')?;
    let two_digits = |part: &str| part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_digit());
    if !(two_digits(hours) && two_digits(minutes)) {
        return None;
    }
    TimeTime::from_hms(hours.parse().ok()?, minutes.parse().ok()?, 0).ok()
}

pub(super) fn cutoff_text(cutoff: TimeTime) -> String {
    format!("{:02}:{:02}", cutoff.hour(), cutoff.minute())
}

/// What decides the business date of an instant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Schedule {
    pub(super) zone: OutletTimeZone,
    pub(super) cutoff: TimeTime,
}

impl Schedule {
    fn cutoff_seconds(self) -> i64 {
        i64::from(self.cutoff.hour()) * 3600 + i64::from(self.cutoff.minute()) * 60
    }

    // The business date of an instant as a day number, one more each day.
    fn date(self, instant: i64) -> i64 {
        (instant + self.zone.offset_seconds() - self.cutoff_seconds()).div_euclid(DAY)
    }

    // A business date starts when the local clock minus the cut-off is a whole number of days.
    // The first start after `from`, or at it when `inclusive`, as unix seconds.
    fn start_from(self, from: i64, inclusive: bool) -> i64 {
        let local = from + self.zone.offset_seconds() - self.cutoff_seconds();
        let wait = (-local).rem_euclid(DAY);
        if wait == 0 && !inclusive {
            from + DAY
        } else {
            from + wait
        }
    }
}

/// Whether a move from `in_force` to `new` keeps business dates in order: the date that `new`
/// starts at T2 is never earlier than the date running just before T2. Both sides move one date a
/// day, so any start of `new` answers for all of them.
fn keeps_dates_in_order(in_force: Schedule, new: Schedule) -> bool {
    let start = new.start_from(0, true);
    new.date(start) >= in_force.date(start - 1)
}

/// When a change from `in_force` to `new`, made at `now`, takes effect, as unix seconds. T1 is the
/// next start of a business date under `in_force`. T2, the answer, is the first start of one under
/// `new` at or after T1. Until T2 the old values stay, so the date that starts at T1 runs on into
/// T2 and no instant after T1 gets an earlier date than the one T1 starts.
fn takes_effect(now: i64, in_force: Schedule, new: Schedule) -> i64 {
    let t1 = in_force.start_from(now, false);
    new.start_from(t1, true)
}

/// The first row of a new outlet, which holds from the start of time.
pub(super) async fn start(
    tx: &TenantTx,
    outlet_id: Uuid,
    schedule: Schedule,
) -> Result<(), ApiError> {
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "insert into outlet_business_day
             (tenant_id, outlet_id, effective_from, time_zone, business_day_cutoff)
         values ($1, $2, '-infinity', $3, $4)",
        [
            tx.tenant_id().into(),
            outlet_id.into(),
            schedule.zone.name().into(),
            schedule.cutoff.into(),
        ],
    ))
    .await
    .map_err(database_error)?;
    Ok(())
}

/// Changes the schedule of an outlet. A change that has not started yet is replaced. When the new
/// values equal the ones in force, the replaced change is only dropped. A change that would start
/// a business date earlier than the one running just before it is refused.
pub(super) async fn change(tx: &TenantTx, outlet_id: Uuid, new: Schedule) -> Result<(), Response> {
    // The database clock for the delete, the lookup and T1 alike, so they agree on what has started.
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "delete from outlet_business_day
         where tenant_id = $1 and outlet_id = $2 and effective_from > now()",
        [tx.tenant_id().into(), outlet_id.into()],
    ))
    .await
    .map_err(database_error)?;
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select time_zone, business_day_cutoff, now() as now from outlet_business_day
             where tenant_id = $1 and outlet_id = $2
             order by effective_from desc limit 1",
            [tx.tenant_id().into(), outlet_id.into()],
        ))
        .await
        .map_err(database_error)?;
    let Some(row) = row else {
        tracing::error!(%outlet_id, "the outlet has no business day schedule");
        return Err(ApiError::Internal.into());
    };
    let zone: String = row.try_get("", "time_zone").map_err(database_error)?;
    let cutoff: TimeTime = row
        .try_get("", "business_day_cutoff")
        .map_err(database_error)?;
    let now: TimeDateTimeWithTimeZone = row.try_get("", "now").map_err(database_error)?;
    let Some(zone) = OutletTimeZone::from_name(&zone) else {
        tracing::error!(%outlet_id, zone, "the outlet has an unknown time zone");
        return Err(ApiError::Internal.into());
    };
    let in_force = Schedule { zone, cutoff };
    if in_force == new {
        return Ok(());
    }
    if !keeps_dates_in_order(in_force, new) {
        return Err(invalid_field(
            "businessDayCutoff",
            "This time zone and cut-off would start a business date that has already run. Change the time zone first, and the cut-off after that change takes effect.".to_owned(),
        ));
    }
    let effective_from = TimeDateTimeWithTimeZone::from_unix_timestamp(takes_effect(
        now.unix_timestamp(),
        in_force,
        new,
    ))
    .map_err(|error| {
        tracing::error!(%error, "the instant of a business day change is out of range");
        ApiError::Internal
    })?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "insert into outlet_business_day
             (tenant_id, outlet_id, effective_from, time_zone, business_day_cutoff)
         values ($1, $2, $3, $4, $5)",
        [
            tx.tenant_id().into(),
            outlet_id.into(),
            effective_from.into(),
            new.zone.name().into(),
            new.cutoff.into(),
        ],
    ))
    .await
    .map_err(database_error)?;
    Ok(())
}

/// One business date of one outlet, as the instants it covers: `starts_at` up to but not including
/// `ends_at`.
pub(in crate::api) struct BusinessDay {
    pub(in crate::api) outlet_id: Uuid,
    pub(in crate::api) date: TimeDate,
    pub(in crate::api) starts_at: TimeDateTimeWithTimeZone,
    pub(in crate::api) ends_at: TimeDateTimeWithTimeZone,
}

impl BusinessDay {
    // A date starts at its cut-off in the zone of some row of the schedule, and `business_date` never
    // goes back (`keeps_dates_in_order`). So the earliest of those instants whose own date is the
    // wanted one or later is where the date starts, also across a change of the cut-off, and the
    // same for the next date gives the end. A date that a change skipped starts where it ends.
    pub(in crate::api) async fn of(
        tx: &TenantTx,
        outlet_id: Uuid,
        date: TimeDate,
    ) -> Result<Self, ApiError> {
        let row = tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select min(c.s) filter (where business_date(c.s, $2) >= $3::date) as starts_at,
                        min(c.s) filter (where business_date(c.s, $2) >= $3::date + 1) as ends_at
                 from (select ($3::date + r.business_day_cutoff) at time zone r.time_zone as s
                       from outlet_business_day r where r.tenant_id = $1 and r.outlet_id = $2
                       union all
                       select ($3::date + 1 + r.business_day_cutoff) at time zone r.time_zone
                       from outlet_business_day r where r.tenant_id = $1 and r.outlet_id = $2) c",
                [tx.tenant_id().into(), outlet_id.into(), date.into()],
            ))
            .await
            .map_err(database_error)?
            .ok_or(ApiError::Internal)?;
        let starts_at: Option<TimeDateTimeWithTimeZone> =
            row.try_get("", "starts_at").map_err(database_error)?;
        let ends_at: Option<TimeDateTimeWithTimeZone> =
            row.try_get("", "ends_at").map_err(database_error)?;
        let (Some(starts_at), Some(ends_at)) = (starts_at, ends_at) else {
            tracing::error!(%outlet_id, %date, "the business day of the outlet has no bounds");
            return Err(ApiError::Internal);
        };
        Ok(Self {
            outlet_id,
            date,
            starts_at,
            ends_at,
        })
    }
}

/// The business date that the database clock gives the outlet now.
pub(in crate::api) async fn today(tx: &TenantTx, outlet_id: Uuid) -> Result<TimeDate, ApiError> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select business_date(now(), $1) as today",
            [outlet_id.into()],
        ))
        .await
        .map_err(database_error)?
        .ok_or(ApiError::Internal)?;
    let today: Option<TimeDate> = row.try_get("", "today").map_err(database_error)?;
    today.ok_or_else(|| {
        tracing::error!(%outlet_id, "the outlet has no business day schedule");
        ApiError::Internal
    })
}

/// `today` for each of the outlets, in one read.
pub(super) async fn todays(
    tx: &TenantTx,
    outlet_ids: &[Uuid],
) -> Result<HashMap<Uuid, TimeDate>, ApiError> {
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select o.id as outlet_id, business_date(now(), o.id) as today
             from unnest($1::uuid[]) as o (id)",
            [outlet_ids.to_vec().into()],
        ))
        .await
        .map_err(database_error)?;
    rows.iter()
        .map(|row| Ok((row.try_get("", "outlet_id")?, row.try_get("", "today")?)))
        .collect::<Result<_, sea_orm::DbErr>>()
        .map_err(database_error)
}

/// The time zone the outlet had at an instant.
pub(in crate::api) async fn zone_at(
    tx: &TenantTx,
    outlet_id: Uuid,
    at: TimeDateTimeWithTimeZone,
) -> Result<OutletTimeZone, ApiError> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select time_zone from outlet_business_day
             where tenant_id = $1 and outlet_id = $2 and effective_from <= $3
             order by effective_from desc limit 1",
            [tx.tenant_id().into(), outlet_id.into(), at.into()],
        ))
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!(%outlet_id, "the outlet has no business day schedule");
            ApiError::Internal
        })?;
    let zone: String = row.try_get("", "time_zone").map_err(database_error)?;
    OutletTimeZone::from_name(&zone).ok_or_else(|| internal("time zone", &zone))
}

/// The start of the latest change of each of the outlets that has had one. An outlet whose
/// schedule never changed is absent.
pub(super) async fn latest_changes(
    tx: &TenantTx,
    outlet_ids: &[Uuid],
) -> Result<HashMap<Uuid, TimeDateTimeWithTimeZone>, ApiError> {
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select distinct on (outlet_id) outlet_id, effective_from from outlet_business_day
             where outlet_id = any($1) and isfinite(effective_from)
             order by outlet_id, effective_from desc",
            [outlet_ids.to_vec().into()],
        ))
        .await
        .map_err(database_error)?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("", "outlet_id")?,
                row.try_get("", "effective_from")?,
            ))
        })
        .collect::<Result<_, sea_orm::DbErr>>()
        .map_err(database_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-19T10:00:00Z, which is 17:00 in Jakarta.
    const NOW: i64 = 1_797_674_400;
    const HOUR: i64 = 3600;

    fn schedule(zone: OutletTimeZone, hour: u8, minute: u8) -> Schedule {
        Schedule {
            zone,
            cutoff: TimeTime::from_hms(hour, minute, 0).unwrap(),
        }
    }

    #[test]
    fn every_allowed_change_keeps_dates_in_order_across_zones() {
        for (old_zone, new_zone) in ZONES.into_iter().flat_map(|a| ZONES.map(|b| (a, b))) {
            for (old_cutoff, new_cutoff) in
                CUTOFFS.into_iter().flat_map(|a| CUTOFFS.map(|b| (a, b)))
            {
                let old = schedule(old_zone, old_cutoff.0, old_cutoff.1);
                let new = schedule(new_zone, new_cutoff.0, new_cutoff.1);
                if !keeps_dates_in_order(old, new) {
                    continue;
                }
                for now in changes_at() {
                    let t2 = takes_effect(now, old, new);
                    assert!(
                        new.date(t2) >= old.date(t2 - 1),
                        "{old:?} to {new:?} at {now}"
                    );
                }
            }
        }
        let jayapura = schedule(OutletTimeZone::Jayapura, 0, 0);
        assert!(!keeps_dates_in_order(
            jayapura,
            schedule(OutletTimeZone::Jakarta, 23, 0)
        ));
    }

    #[test]
    fn a_later_cutoff_takes_effect_that_many_hours_after_the_next_midnight() {
        let midnight = schedule(OutletTimeZone::Jakarta, 0, 0);
        let four = schedule(OutletTimeZone::Jakarta, 4, 0);
        // The next local midnight is 17:00Z the same day, and 04:00 local is 21:00Z.
        assert_eq!(takes_effect(NOW, midnight, four), NOW + 7 * HOUR + 4 * HOUR);
    }

    #[test]
    fn an_instant_that_starts_a_date_belongs_to_the_next_start() {
        let midnight = schedule(OutletTimeZone::Jakarta, 0, 0);
        let start = NOW + 7 * HOUR;
        assert_eq!(midnight.start_from(start, false), start + DAY);
        assert_eq!(midnight.start_from(start, true), start);
        assert_eq!(takes_effect(start, midnight, midnight), start + DAY);
    }

    #[test]
    fn a_zone_move_waits_for_the_first_start_of_the_new_zone() {
        let jakarta = schedule(OutletTimeZone::Jakarta, 0, 0);
        let makassar = schedule(OutletTimeZone::Makassar, 0, 0);
        // T1 is 17:00Z. Makassar midnight is 16:00Z, so the next one after T1 is a day later.
        assert_eq!(
            takes_effect(NOW, jakarta, makassar),
            NOW + 7 * HOUR + 23 * HOUR
        );
    }

    const ZONES: [OutletTimeZone; 3] = OutletTimeZone::ALL;
    const CUTOFFS: [(u8, u8); 5] = [(0, 0), (4, 0), (6, 30), (12, 0), (23, 59)];

    // Every half hour of a day, as the instant a change is made.
    fn changes_at() -> impl Iterator<Item = i64> {
        (0..DAY).step_by(1_800).map(|offset| NOW + offset)
    }

    #[test]
    fn a_change_takes_effect_within_a_day_after_the_next_start() {
        for (old_zone, new_zone) in ZONES.into_iter().flat_map(|a| ZONES.map(|b| (a, b))) {
            for (old_cutoff, new_cutoff) in
                CUTOFFS.into_iter().flat_map(|a| CUTOFFS.map(|b| (a, b)))
            {
                let old = schedule(old_zone, old_cutoff.0, old_cutoff.1);
                let new = schedule(new_zone, new_cutoff.0, new_cutoff.1);
                for now in changes_at() {
                    let t1 = old.start_from(now, false);
                    let t2 = takes_effect(now, old, new);
                    assert!(t1 > now && t1 <= now + DAY);
                    assert!(t2 >= t1 && t2 < t1 + DAY);
                    assert_eq!(new.start_from(t2, true), t2);
                }
            }
        }
    }

    // A zone change shifts the dates of one instant by a day for a cut-off that is minutes
    // from midnight, so only a change of the cut-off in one zone can promise this.
    #[test]
    fn no_instant_after_t1_gets_an_earlier_date_than_the_one_t1_starts() {
        for zone in ZONES {
            for (old_cutoff, new_cutoff) in
                CUTOFFS.into_iter().flat_map(|a| CUTOFFS.map(|b| (a, b)))
            {
                let old = schedule(zone, old_cutoff.0, old_cutoff.1);
                let new = schedule(zone, new_cutoff.0, new_cutoff.1);
                for now in changes_at() {
                    let t1 = old.start_from(now, false);
                    let t2 = takes_effect(now, old, new);
                    let mut previous = old.date(t1);
                    for instant in (t1..t2 + 3 * DAY).step_by(600) {
                        let in_force = if instant < t2 { old } else { new };
                        let current = in_force.date(instant);
                        assert!(
                            current >= previous,
                            "{old:?} to {new:?} at {now}: {previous} then {current} at {instant}"
                        );
                        previous = current;
                    }
                }
            }
        }
    }

    // The case of the contract: the date that starts at midnight goes on through the new cut-off
    // instead of turning back to the date before it.
    #[test]
    fn moving_the_cutoff_from_midnight_to_4_keeps_one_date_from_t1_until_the_next_start() {
        let midnight = schedule(OutletTimeZone::Jakarta, 0, 0);
        let four = schedule(OutletTimeZone::Jakarta, 4, 0);
        let t1 = midnight.start_from(NOW, false);
        let t2 = takes_effect(NOW, midnight, four);
        let date_at_t1 = midnight.date(t1);
        assert_eq!(midnight.date(t1 - 1), date_at_t1 - 1);
        for instant in (t1..t2 + 24 * HOUR).step_by(300) {
            let in_force = if instant < t2 { midnight } else { four };
            assert_eq!(in_force.date(instant), date_at_t1, "{instant}");
        }
        assert_eq!(four.date(t2 + 24 * HOUR - 1), date_at_t1);
        assert_eq!(four.date(t2 + 24 * HOUR), date_at_t1 + 1);
    }

    #[test]
    fn a_cutoff_is_two_digits_a_colon_and_two_digits_of_a_valid_time() {
        for valid in ["00:00", "04:30", "23:59"] {
            assert_eq!(cutoff_text(parse_cutoff(valid).unwrap()), valid);
        }
        for invalid in [
            "", "4:00", "24:00", "12:60", "12:5", "12:30:00", "+1:00", "12-30", " 1:00",
        ] {
            assert!(parse_cutoff(invalid).is_none(), "{invalid}");
        }
    }
}
