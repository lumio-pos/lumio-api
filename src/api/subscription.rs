use std::time::Duration;

use axum::{
    Json,
    extract::{FromRef, FromRequestParts, State},
    http::request::Parts,
};
use sea_orm::{
    EntityTrait,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde::Serialize;
use utoipa::{
    ToSchema,
    openapi::{Ref, Schema, Type, schema::AllOfBuilder},
};

use super::{
    envelope::{Meta, meta, no_errors, success_true},
    error::{
        ApiError, DatabaseUnavailable, ErrorDetail, Internal, NotSignedIn, database_error,
        response_type,
    },
    principal::{AnyPrincipal, UserOrDevice, user_or_device},
};
use crate::{
    db::{Database, TenantTx, entity::subscription},
    identity::Identity,
};

// Grace lasts 7 days after a lapse (`docs/contract/questions.md`, Q4b), unless Lumio staff extend it.
// The same 7 days is `168 hours` in `subscription_grace_ends_at`. Change both together.
const GRACE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
// The data of a tenant is not deleted in the 30 days after a suspension. The same time is `720
// hours` in `identity_deletion_at`.
const AFTER_SUSPENSION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Where the tenant is in the subscription life, and what each state means for selling.
///
/// - `trial`: the 30-day trial runs. Selling is allowed.
/// - `active`: a paid period runs. Selling is allowed.
/// - `grace`: the trial or the paid period ended unpaid, and the 7 days of grace run, or more when Lumio staff extended them. Selling is allowed.
/// - `read_only`: the grace ended, or Lumio staff suspended the tenant. Selling is blocked. Reports and export stay available.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("trial"))]
pub(super) enum SubscriptionState {
    Trial,
    Active,
    Grace,
    ReadOnly,
}

/// The subscription state of a tenant, as every signed-in client sees it. It holds no price and no link to pay.
#[derive(Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct SubscriptionStatus {
    #[schema(inline)]
    state: SubscriptionState,
    /// Whether a cashier may start a sale. It covers the subscription only: a device can still be locked or revoked. Clients read this flag and never derive it from `state`.
    #[schema(examples(true))]
    selling_allowed: bool,
    /// When the state ends unless the tenant pays: the end of the trial, of the paid period or of the grace. Null in `read_only`.
    #[schema(required = true, format = DateTime, examples("2027-01-18T09:00:00.000Z"))]
    state_ends_at: Option<String>,
    /// When the state last changed.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    changed_at: String,
    /// When Lumio staff suspended the tenant. Null while it is not suspended. A payment does not end a suspension, so a client shows another text than "pay the invoice" when it is set.
    #[schema(required = true, format = DateTime, examples("2027-01-10T09:00:00.000Z"))]
    suspended_at: Option<String>,
    // When the data of the tenant is deleted, in `read_only` only. It is not part of this object:
    // `getSubscription` shows it next to the state.
    #[serde(skip)]
    deletion_at: Option<TimeDateTimeWithTimeZone>,
}

impl SubscriptionStatus {
    pub(super) fn is_read_only(&self) -> bool {
        self.state == SubscriptionState::ReadOnly
    }

    pub(super) fn selling_allowed(&self) -> bool {
        self.selling_allowed
    }

    /// The end of the grace, while the tenant is in it.
    pub(super) fn grace_ends_at(&self) -> Option<String> {
        self.state_ends_at
            .clone()
            .filter(|_| self.state == SubscriptionState::Grace)
    }

    /// When the data of the tenant is deleted, while the tenant is in `read_only`.
    pub(super) fn deletion_scheduled_at(&self) -> Option<String> {
        self.deletion_at.map(utc_text)
    }
}

/// Body of a successful response that returns the subscription state.
#[derive(Serialize, ToSchema)]
pub(super) struct SubscriptionStatusBody {
    #[schema(schema_with = success_true)]
    success: bool,
    /// Explanation in English for developers. Not meant to be shown to end users.
    #[schema(min_length = 1, examples("OK."))]
    message: &'static str,
    #[schema(schema_with = meta)]
    meta: Meta,
    #[schema(schema_with = no_errors)]
    errors: [ErrorDetail; 0],
    #[schema(schema_with = result)]
    result: SubscriptionStatus,
}

impl From<SubscriptionStatus> for SubscriptionStatusBody {
    fn from(status: SubscriptionStatus) -> Self {
        Self {
            success: true,
            message: "OK.",
            meta: Meta::default(),
            errors: [],
            result: status,
        }
    }
}

fn result() -> Schema {
    AllOfBuilder::new()
        .item(Ref::from_schema_name(SubscriptionStatus::name()))
        .schema_type(Type::Object)
        .description(Some("The subscription state of the tenant."))
        .examples([example()])
        .into()
}

/// The documented example of a `SubscriptionStatus`, also embedded in the `Session` example.
pub(super) fn example() -> serde_json::Value {
    serde_json::json!({
        "state": "trial",
        "sellingAllowed": true,
        "stateEndsAt": "2027-01-18T09:00:00.000Z",
        "changedAt": "2026-12-19T09:00:00.000Z",
        "suspendedAt": null,
    })
}

response_type!(
    DeviceRevoked,
    ApiError::DeviceRevoked,
    "The caller is a cashier device that is revoked (`E-170005`)."
);

// The tenant of whoever asks: a signed-in user or a cashier device, the one credential of a request.
pub(super) struct StatusCaller {
    tenant_id: Uuid,
}

impl<S> FromRequestParts<S> for StatusCaller
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let tenant_id = match user_or_device::<AnyPrincipal, _>(parts, state).await? {
            UserOrDevice::User(principal) => principal.session.tenant_id,
            UserOrDevice::Device(session) => session.tenant_id,
        };
        Ok(Self { tenant_id })
    }
}

#[utoipa::path(
    get,
    path = "/subscription/status",
    operation_id = "getSubscriptionStatus",
    tag = super::BILLING_TAG,
    summary = "Get the subscription state of the tenant",
    description = "Returns the state of the tenant of the cookie, of the owner-app bearer token or of a cashier device's access token, and whether it may sell. It needs no permission beyond a live session and works in every state, `read_only` included. A device that is locked can call it too, and the call is not a contact that unlocks it. A revoked device gets 403 `E-170005`. The state is worked out from the stored trial and paid period and the time of the request, so it moves on its own at each end. While Lumio staff have suspended the tenant it is `read_only`, whatever the stored dates give. An instant that ends a state already belongs to the next one. `createSession` and `getSession` return the same object as `subscriptionStatus`.",
    security(("session" = []), ("bearer" = []), ("device" = [])),
    responses(
        (status = OK, description = "The subscription state of the tenant.", body = SubscriptionStatusBody),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(DeviceRevoked)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_subscription_status(
    State(database): State<Database>,
    caller: StatusCaller,
) -> Result<Json<SubscriptionStatusBody>, ApiError> {
    let status = load(&database, caller.tenant_id).await?;
    Ok(Json(SubscriptionStatusBody::from(status)))
}

/// The state of a tenant now. The tenant is always the one of a live session, never one a client names.
pub(super) async fn load(
    database: &Database,
    tenant_id: Uuid,
) -> Result<SubscriptionStatus, ApiError> {
    let tx = TenantTx::begin(database, tenant_id)
        .await
        .map_err(database_error)?;
    let status = load_in(&tx).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(status)
}

/// The state of the tenant of `tx` now, read inside that transaction.
pub(super) async fn load_in(tx: &TenantTx) -> Result<SubscriptionStatus, ApiError> {
    let row = row_in(tx).await?;
    // The process clock: `status` stays pure, and the API and PostgreSQL run on the one VM.
    Ok(status(&row, TimeDateTimeWithTimeZone::now_utc()))
}

/// The subscription row of the tenant of `tx`.
pub(super) async fn row_in(tx: &TenantTx) -> Result<subscription::Model, ApiError> {
    let row = subscription::Entity::find()
        .one(tx)
        .await
        .map_err(database_error)?;
    row.ok_or_else(|| missing_row(tx))
}

// Sign-up writes the row together with the tenant, so a tenant without one is a bug, and no state
// is made up for it.
pub(super) fn missing_row(tx: &TenantTx) -> ApiError {
    tracing::error!(tenant_id = %tx.tenant_id(), "the tenant has no subscription row");
    ApiError::Internal
}

// What the stored dates give, without a suspension.
struct ByDates {
    state: SubscriptionState,
    ends_at: Option<TimeDateTimeWithTimeZone>,
    changed_at: TimeDateTimeWithTimeZone,
}

// The state is derived, never stored. A boundary instant belongs to the later state, so every
// range is closed at its start and open at its end. `subscription_state_by_dates` in the database is
// its twin: change them together. `subscription_state`, which the console filters by, only lays
// `suspended` over it.
fn by_dates(row: &subscription::Model, now: TimeDateTimeWithTimeZone) -> ByDates {
    let paid = match (row.current_period_start, row.current_period_end) {
        (Some(start), Some(end)) if start <= now && now < end => Some((start, end)),
        _ => None,
    };
    let (state, ends_at, changed_at) = if let Some((start, end)) = paid {
        (SubscriptionState::Active, Some(end), start)
    } else if now < row.trial_ends_at {
        (
            SubscriptionState::Trial,
            Some(row.trial_ends_at),
            row.created_at,
        )
    } else {
        // Only a period end that has passed can be the lapse. A period that has not started yet
        // covers nothing now, and counting its end would keep a lapsed tenant in grace, selling.
        let lapse = match row.current_period_end {
            Some(end) if end <= now => end.max(row.trial_ends_at),
            _ => row.trial_ends_at,
        };
        // An extended grace is over before the next lapse, so an old extension never wins here.
        let grace_ends = row
            .grace_extended_to
            .map_or(lapse + GRACE, |end| end.max(lapse + GRACE));
        if now < grace_ends {
            (SubscriptionState::Grace, Some(grace_ends), lapse)
        } else {
            (SubscriptionState::ReadOnly, None, grace_ends)
        }
    };
    ByDates {
        state,
        ends_at,
        changed_at,
    }
}

/// The state as the tenant itself gets it. A suspended tenant is in `read_only`, whatever its dates
/// give, so everything that `read_only` stops is stopped with no check of its own.
pub(super) fn status(
    row: &subscription::Model,
    now: TimeDateTimeWithTimeZone,
) -> SubscriptionStatus {
    let mut dates = by_dates(row, now);
    if let Some(suspended_at) = row.suspended_at {
        dates.changed_at = if dates.state == SubscriptionState::ReadOnly {
            dates.changed_at.min(suspended_at)
        } else {
            suspended_at
        };
        dates.state = SubscriptionState::ReadOnly;
        dates.ends_at = None;
    }
    with_suspension(row, dates)
}

/// The state as Lumio staff get it: what the dates give, so they see what a suspended tenant
/// returns to.
pub(super) fn status_for_console(
    row: &subscription::Model,
    now: TimeDateTimeWithTimeZone,
) -> SubscriptionStatus {
    with_suspension(row, by_dates(row, now))
}

fn with_suspension(row: &subscription::Model, dates: ByDates) -> SubscriptionStatus {
    let read_only = dates.state == SubscriptionState::ReadOnly;
    let suspended = row.suspended_at.is_some();
    // After a suspension the tenant has time to pay or to export.
    let deletion_at = if read_only && !suspended {
        add_twelve_months_utc(dates.changed_at)
            .max(row.suspension_ended_at.map(|end| end + AFTER_SUSPENSION))
    } else {
        None
    };
    SubscriptionStatus {
        state: dates.state,
        selling_allowed: !read_only && !suspended,
        state_ends_at: dates.ends_at.map(utc_text),
        changed_at: utc_text(dates.changed_at),
        suspended_at: row.suspended_at.map(utc_text),
        deletion_at,
    }
}

// The data of a tenant is deleted 12 months after `read_only` starts, counted in UTC
// (`docs/contract/billing.md`, "Data retention"). The database counts the same way in
// `identity_deletion_at`, and 29 February goes to 28 February in a year that has no 29th, as
// PostgreSQL's `interval '12 months'` does. None only past the year 9999, which no stored instant
// reaches.
fn add_twelve_months_utc(time: TimeDateTimeWithTimeZone) -> Option<TimeDateTimeWithTimeZone> {
    let utc = time.to_utc();
    let next_year = utc.year() + 1;
    utc.replace_year(next_year)
        .or_else(|_| utc.replace_day(28)?.replace_year(next_year))
        .ok()
        // `to_utc` gives a `UtcDateTime`, which is not the type of the column.
        .map(Into::into)
}

/// Whether the data of the tenant of `row` is due for deletion at `now`. The retention job checks
/// it again after reading the files, and the database decides in the end.
pub(crate) fn deletion_due(row: &subscription::Model, now: TimeDateTimeWithTimeZone) -> bool {
    status(row, now).deletion_at.is_some_and(|at| at <= now)
}

// The same text the identity functions write (`identity_utc_text`): UTC with milliseconds. Done here
// because `status` works on the stored instants, and `identity_utc_text` has no grant for `lumio_app`.
pub(crate) fn utc_text(time: TimeDateTimeWithTimeZone) -> String {
    let time = time.to_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        time.year(),
        u8::from(time.month()),
        time.day(),
        time.hour(),
        time.minute(),
        time.second(),
        time.millisecond(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-01T00:00:00Z. Every instant of a test is this plus a number of seconds.
    const T0: i64 = 1_796_083_200;

    fn at(seconds: i64) -> TimeDateTimeWithTimeZone {
        TimeDateTimeWithTimeZone::from_unix_timestamp(T0 + seconds).unwrap()
    }

    fn days(count: i64) -> i64 {
        count * 24 * 60 * 60
    }

    fn row(trial_ends_at: i64, period: Option<(i64, i64)>) -> subscription::Model {
        subscription::Model {
            tenant_id: Uuid::nil(),
            trial_ends_at: at(trial_ends_at),
            current_period_start: period.map(|(start, _)| at(start)),
            current_period_end: period.map(|(_, end)| at(end)),
            billing_interval: period.map(|_| "monthly".to_owned()),
            created_at: at(0),
            updated_at: at(0),
            suspended_at: None,
            suspension_ended_at: None,
            grace_extended_to: None,
        }
    }

    fn expected(
        state: SubscriptionState,
        ends_at: Option<i64>,
        changed_at: i64,
    ) -> SubscriptionStatus {
        SubscriptionStatus {
            state,
            selling_allowed: state != SubscriptionState::ReadOnly,
            state_ends_at: ends_at.map(|seconds| utc_text(at(seconds))),
            changed_at: utc_text(at(changed_at)),
            suspended_at: None,
            // Every test here is in 2026 or 2027, so 12 months later is 365 days later.
            deletion_at: (state == SubscriptionState::ReadOnly).then(|| at(changed_at + days(365))),
        }
    }

    #[test]
    fn times_are_written_in_utc_with_milliseconds() {
        assert_eq!(utc_text(at(0)), "2026-12-01T00:00:00.000Z");
        assert_eq!(utc_text(at(days(30) + 3_661)), "2026-12-31T01:01:01.000Z");
        let with_millis = at(0) + Duration::from_millis(1_234);
        assert_eq!(utc_text(with_millis), "2026-12-01T00:00:01.234Z");
        assert_eq!(
            utc_text(at(0) + Duration::from_micros(999_999)),
            "2026-12-01T00:00:00.999Z"
        );
    }

    #[test]
    fn the_trial_runs_until_its_end_and_the_end_belongs_to_grace() {
        let trial_end = days(30);
        let row = row(trial_end, None);
        let trial = expected(SubscriptionState::Trial, Some(trial_end), 0);
        assert_eq!(status(&row, at(0)), trial);
        assert_eq!(status(&row, at(trial_end - 1)), trial);
        assert_eq!(
            status(&row, at(trial_end)),
            expected(
                SubscriptionState::Grace,
                Some(trial_end + days(7)),
                trial_end
            )
        );
    }

    #[test]
    fn grace_lasts_7_days_and_its_end_belongs_to_read_only() {
        let trial_end = days(30);
        let grace_end = trial_end + days(7);
        let row = row(trial_end, None);
        let grace = expected(SubscriptionState::Grace, Some(grace_end), trial_end);
        assert_eq!(status(&row, at(grace_end - 1)), grace);
        let read_only = status(&row, at(grace_end));
        assert_eq!(
            read_only,
            expected(SubscriptionState::ReadOnly, None, grace_end)
        );
        assert!(!read_only.selling_allowed);
        assert_eq!(status(&row, at(grace_end + days(400))), read_only);
    }

    #[test]
    fn an_extended_grace_lasts_to_its_new_end_and_the_next_one_7_days_again() {
        let trial_end = days(30);
        let grace_end = trial_end + days(20);
        let mut row = row(trial_end, None);
        row.grace_extended_to = Some(at(grace_end));
        let grace = expected(SubscriptionState::Grace, Some(grace_end), trial_end);
        assert_eq!(status(&row, at(trial_end)), grace);
        assert_eq!(status(&row, at(grace_end - 1)), grace);
        assert_eq!(
            status(&row, at(grace_end)),
            expected(SubscriptionState::ReadOnly, None, grace_end)
        );

        // Paid in the extended grace, from the start of the grace.
        let paid_end = trial_end + days(31);
        row.current_period_start = Some(at(trial_end));
        row.current_period_end = Some(at(paid_end));
        assert_eq!(
            status(&row, at(grace_end)),
            expected(SubscriptionState::Active, Some(paid_end), trial_end)
        );
        assert_eq!(
            status(&row, at(paid_end)),
            expected(SubscriptionState::Grace, Some(paid_end + days(7)), paid_end)
        );
    }

    #[test]
    fn a_paid_period_is_active_from_its_start_and_its_end_belongs_to_grace() {
        let trial_end = days(30);
        let (start, end) = (trial_end, trial_end + days(30));
        let row = row(trial_end, Some((start, end)));
        let active = expected(SubscriptionState::Active, Some(end), start);
        // Paying during the trial does not end it: the period starts where the trial ends.
        assert_eq!(
            status(&row, at(start - 1)),
            expected(SubscriptionState::Trial, Some(trial_end), 0)
        );
        assert_eq!(status(&row, at(start)), active);
        assert_eq!(status(&row, at(end - 1)), active);
        assert_eq!(
            status(&row, at(end)),
            expected(SubscriptionState::Grace, Some(end + days(7)), end)
        );
        assert_eq!(
            status(&row, at(end + days(7) - 1)).state,
            SubscriptionState::Grace
        );
        assert_eq!(
            status(&row, at(end + days(7))),
            expected(SubscriptionState::ReadOnly, None, end + days(7))
        );
    }

    #[test]
    fn grace_after_a_period_counts_from_the_later_of_the_trial_and_the_period() {
        let trial_end = days(30);
        // A period that ended before the trial did leaves the trial end as the lapse.
        let row = row(trial_end, Some((days(1), days(10))));
        assert_eq!(
            status(&row, at(days(20))),
            expected(SubscriptionState::Trial, Some(trial_end), 0)
        );
        assert_eq!(
            status(&row, at(trial_end)),
            expected(
                SubscriptionState::Grace,
                Some(trial_end + days(7)),
                trial_end
            )
        );
    }

    // A period written to start after a gap does not cover the gap.
    #[test]
    fn a_period_that_has_not_started_does_not_extend_grace() {
        let trial_end = days(30);
        let (start, end) = (days(50), days(80));
        let row = row(trial_end, Some((start, end)));
        assert_eq!(
            status(&row, at(days(33))),
            expected(
                SubscriptionState::Grace,
                Some(trial_end + days(7)),
                trial_end
            )
        );
        assert_eq!(
            status(&row, at(days(45))),
            expected(SubscriptionState::ReadOnly, None, trial_end + days(7))
        );
        assert_eq!(
            status(&row, at(start)),
            expected(SubscriptionState::Active, Some(end), start)
        );
    }

    #[test]
    fn the_data_is_deleted_12_months_after_read_only_starts_and_in_no_other_state() {
        let trial_end = days(30);
        let row = row(trial_end, None);
        for seconds in [0, trial_end - 1, trial_end, trial_end + days(7) - 1] {
            assert_eq!(status(&row, at(seconds)).deletion_scheduled_at(), None);
        }
        let read_only = status(&row, at(trial_end + days(7)));
        assert_eq!(
            read_only.deletion_scheduled_at(),
            Some(utc_text(at(trial_end + days(7) + days(365))))
        );
        let paid = self::row(trial_end, Some((trial_end, trial_end + days(30))));
        assert_eq!(status(&paid, at(trial_end)).deletion_scheduled_at(), None);
    }

    #[test]
    fn a_suspended_tenant_is_read_only_and_the_console_sees_what_its_dates_give() {
        let trial_end = days(30);
        let grace_end = trial_end + days(7);
        let mut row = row(trial_end, None);
        let since = trial_end - days(1);
        row.suspended_at = Some(at(since));
        // The start of the suspension stays the last change when the grace ends after it.
        for now in [since, trial_end, grace_end - 1, grace_end, days(900)] {
            let tenant = status(&row, at(now));
            assert_eq!(
                tenant,
                SubscriptionStatus {
                    suspended_at: Some(utc_text(at(since))),
                    deletion_at: None,
                    ..expected(SubscriptionState::ReadOnly, None, since)
                }
            );
            assert!(!deletion_due(&row, at(now)));

            let console = status_for_console(&row, at(now));
            let not_suspended = subscription::Model {
                suspended_at: None,
                ..row.clone()
            };
            assert_eq!(
                console,
                SubscriptionStatus {
                    selling_allowed: false,
                    suspended_at: Some(utc_text(at(since))),
                    deletion_at: None,
                    ..status(&not_suspended, at(now))
                }
            );
        }
        // The grace ended first, so the state did not change at the suspension.
        for (since, changed_at) in [(-1, grace_end - 1), (0, grace_end), (1, grace_end)] {
            row.suspended_at = Some(at(grace_end + since));
            let tenant = status(&row, at(grace_end + 1));
            assert_eq!(tenant.changed_at, utc_text(at(changed_at)), "{since}");
        }
    }

    #[test]
    fn the_data_stays_for_30_days_after_a_suspension() {
        let trial_end = days(30);
        let year_later = trial_end + days(7) + days(365);
        let mut row = row(trial_end, None);
        for (ended, due) in [
            (year_later - days(30) - 1, year_later),
            (year_later - days(30) + 1, year_later + 1),
            (year_later + days(100), year_later + days(130)),
        ] {
            row.suspension_ended_at = Some(at(ended));
            assert_eq!(
                status(&row, at(ended)).deletion_scheduled_at(),
                Some(utc_text(at(due)))
            );
            assert!(!deletion_due(&row, at(due - 1)));
            assert!(deletion_due(&row, at(due)));
        }
        // It is about the deletion alone: the trial goes on as before.
        row.suspension_ended_at = Some(at(1));
        assert_eq!(
            status(&row, at(2)),
            expected(SubscriptionState::Trial, Some(trial_end), 0)
        );
    }

    // 2028-02-29T10:00:00Z, the end of a grace, plus 12 months. 2029 has no 29 February.
    #[test]
    fn a_leap_day_goes_to_the_last_day_of_february() {
        let leap_day = TimeDateTimeWithTimeZone::from_unix_timestamp(1_835_431_200).unwrap();
        assert_eq!(utc_text(leap_day), "2028-02-29T10:00:00.000Z");
        let moved = add_twelve_months_utc(leap_day).unwrap();
        assert_eq!(utc_text(moved), "2029-02-28T10:00:00.000Z");
        let ordinary =
            TimeDateTimeWithTimeZone::from_unix_timestamp(1_835_431_200 + 86_400).unwrap();
        assert_eq!(
            utc_text(add_twelve_months_utc(ordinary).unwrap()),
            "2029-03-01T10:00:00.000Z"
        );
    }

    #[test]
    fn the_deletion_is_due_at_its_instant_and_not_a_millisecond_before() {
        let row = row(days(30), None);
        let due = at(days(30) + days(7) + days(365));
        assert!(deletion_due(&row, due));
        assert!(deletion_due(&row, due + Duration::from_millis(1)));
        assert!(!deletion_due(&row, due - Duration::from_millis(1)));
        assert!(!deletion_due(&row, at(days(30) + days(7))));
    }
}
