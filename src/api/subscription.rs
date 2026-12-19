use std::time::Duration;

use axum::{Json, extract::State};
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
    error::{ApiError, DatabaseUnavailable, ErrorDetail, Internal, NotSignedIn, database_error},
    principal::AnyPrincipal,
};
use crate::db::{
    Database, TenantTx,
    entity::subscription::{self, Entity},
};

// Grace lasts 7 days after a lapse (`docs/contract/questions.md`, Q4b).
const GRACE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Where the tenant is in the subscription life, and what each state means for selling.
///
/// - `trial`: the 30-day trial runs. Selling is allowed.
/// - `active`: a paid period runs. Selling is allowed.
/// - `grace`: the trial or the paid period ended unpaid, and the 7 days of grace run. Selling is allowed.
/// - `read_only`: the grace ended. Selling is blocked. Reports and export stay available.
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
    })
}

#[utoipa::path(
    get,
    path = "/subscription/status",
    operation_id = "getSubscriptionStatus",
    tag = super::BILLING_TAG,
    summary = "Get the subscription state of the tenant",
    description = "Returns the state of the tenant of the cookie or of the bearer token, and whether it may sell. It needs no permission beyond a live session and works in every state, `read_only` included. The state is worked out from the stored trial and paid period and the time of the request, so it moves on its own at each end. An instant that ends a state already belongs to the next one. It holds no price and no link to a payment page. `createSession` and `getSession` return the same object as `subscriptionStatus`.",
    security(("session" = []), ("bearer" = [])),
    responses(
        (status = OK, description = "The subscription state of the tenant.", body = SubscriptionStatusBody),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_subscription_status(
    State(database): State<Database>,
    principal: AnyPrincipal,
) -> Result<Json<SubscriptionStatusBody>, ApiError> {
    let status = load(&database, principal.session.tenant_id).await?;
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
    let row = Entity::find().one(&tx).await.map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    // Sign-up writes the row together with the tenant, so a tenant without one is a bug, and no
    // state is made up for it.
    let Some(row) = row else {
        tracing::error!(%tenant_id, "the tenant has no subscription row");
        return Err(ApiError::Internal);
    };
    Ok(status(&row, TimeDateTimeWithTimeZone::now_utc()))
}

// The state is derived, never stored. A boundary instant belongs to the later state, so every
// range is closed at its start and open at its end.
fn status(row: &subscription::Model, now: TimeDateTimeWithTimeZone) -> SubscriptionStatus {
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
        let lapse = row
            .current_period_end
            .map_or(row.trial_ends_at, |end| end.max(row.trial_ends_at));
        let grace_ends = lapse + GRACE;
        if now < grace_ends {
            (SubscriptionState::Grace, Some(grace_ends), lapse)
        } else {
            (SubscriptionState::ReadOnly, None, grace_ends)
        }
    };
    SubscriptionStatus {
        state,
        selling_allowed: state != SubscriptionState::ReadOnly,
        state_ends_at: ends_at.map(utc_text),
        changed_at: utc_text(changed_at),
    }
}

// The format of every time in the API: UTC, with milliseconds. The offset is moved to UTC first,
// so the text is right whatever offset the value came with.
fn utc_text(time: TimeDateTimeWithTimeZone) -> String {
    let time = time.to_offset(TimeDateTimeWithTimeZone::UNIX_EPOCH.offset());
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

    const DAY: u64 = 24 * 60 * 60;

    // 2026-12-01T00:00:00Z. Every instant of a test is this plus a number of seconds.
    const T0: i64 = 1_796_083_200;

    fn at(seconds: i64) -> TimeDateTimeWithTimeZone {
        TimeDateTimeWithTimeZone::from_unix_timestamp(T0 + seconds).unwrap()
    }

    fn days(count: u64) -> i64 {
        i64::try_from(count * DAY).unwrap()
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
        }
    }

    #[test]
    fn times_are_written_in_utc_with_milliseconds() {
        assert_eq!(utc_text(at(0)), "2026-12-01T00:00:00.000Z");
        assert_eq!(utc_text(at(days(30) + 3_661)), "2026-12-31T01:01:01.000Z");
        let with_millis = at(0) + Duration::from_millis(1_234);
        assert_eq!(utc_text(with_millis), "2026-12-01T00:00:01.234Z");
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

    // The row of a payment made after read_only starts: the period begins at the payment date.
    #[test]
    fn a_payment_after_read_only_makes_the_tenant_active_again() {
        let trial_end = days(30);
        let payment = trial_end + days(60);
        let row = row(trial_end, Some((payment, payment + days(30))));
        assert_eq!(
            status(&row, at(payment)),
            expected(SubscriptionState::Active, Some(payment + days(30)), payment)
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

    #[test]
    fn selling_is_blocked_only_in_read_only() {
        let row = row(days(30), None);
        for (seconds, allowed) in [
            (0, true),
            (days(30), true),
            (days(37) - 1, true),
            (days(37), false),
        ] {
            assert_eq!(status(&row, at(seconds)).selling_allowed, allowed);
        }
    }
}
