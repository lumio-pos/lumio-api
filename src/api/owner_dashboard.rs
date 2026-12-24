// `getOwnerDashboard` and `streamOwnerDashboard` (`docs/contract/reports-owner-app.md`). Both
// return the sales of the current business date of each outlet, read from the rollup row of that
// date and never from the sales (`reports::rollup`), so a read costs the same on a busy day. The
// snapshot answers one request. The stream sends the same body again whenever a sale or a refund
// of the tenant is stored (`stream`), told by the listener of the `hub`. Only the owner app calls
// them, so they take the bearer token and refuse the cookie of the back office.

use std::time::Duration;

use axum::{Json, extract::State};
use sea_orm::{
    DbBackend, FromQueryResult, Statement,
    prelude::{TimeDate, TimeDateTimeWithTimeZone, Uuid},
};
use serde::Serialize;
use serde_json::{Value, json};
use utoipa::ToSchema;

use super::{
    envelope::{Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, NotSignedIn, PermissionRefused, database_error,
    },
    principal::AppPrincipal,
    reports::{SalesTotals, Totals, sum_totals, totals_example},
    stock::Costs,
    subscription::utc_text,
};
use crate::{
    db::{Database, TenantTx},
    identity::Session,
    permission::Permission,
};

mod hub;
mod places;
pub(in crate::api) mod stream;

pub(in crate::api) use self::hub::Hub;

const OUTLET_EXAMPLE: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0";

/// One outlet and the sales of its current business date.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct OwnerDashboardOutlet {
    /// The outlet.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// The name the outlet has now, so the app needs no second call.
    #[schema(min_length = 1, max_length = 100, examples("Kedai Pusat"))]
    outlet_name: String,
    /// The current business date of the outlet, by the cut-off and the time zone it has now. Outlets in other time zones, or with another cut-off, can be on another date.
    #[schema(format = Date, examples("2026-12-21"))]
    business_date: String,
    #[schema(schema_with = outlet_totals)]
    totals: SalesTotals,
}

fn outlet_totals() -> utoipa::openapi::Schema {
    object_result(
        "SalesTotals",
        "The sales and refunds of the outlet on its current business date. All zeros when it has none yet.",
        totals_example(),
    )
}

fn outlet_example() -> Value {
    json!({
        "outletId": OUTLET_EXAMPLE,
        "outletName": "Kedai Pusat",
        "businessDate": "2026-12-21",
        "totals": totals_example(),
    })
}

/// The sales of today at every outlet the caller works in.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct OwnerDashboard {
    #[schema(schema_with = dashboard_outlets)]
    outlets: Vec<OwnerDashboardOutlet>,
    #[schema(schema_with = all_outlets)]
    all_outlets: SalesTotals,
    /// When the server read the figures, by the clock of the database. A sale on a till that has not synced is not in them.
    #[schema(format = DateTime, examples("2026-12-21T02:00:00.000Z"))]
    generated_at: String,
}

fn dashboard_outlets() -> utoipa::openapi::Schema {
    array_result(
        "OwnerDashboardOutlet",
        "The outlets the caller works in, by name and then id. An archived outlet is listed only while it has a sale or a refund on its current business date.",
        json!([outlet_example()]),
    )
}

fn all_outlets() -> utoipa::openapi::Schema {
    object_result(
        "SalesTotals",
        "The sum of `totals` of all the outlets, each on its own business date.",
        totals_example(),
    )
}

fn dashboard_example() -> Value {
    json!({
        "outlets": [outlet_example()],
        "allOutlets": totals_example(),
        "generatedAt": "2026-12-21T02:00:00.000Z",
    })
}

success_body!(
    pub(in crate::api) OwnerDashboardBody,
    "Body of a successful response that returns the owner dashboard.",
    OwnerDashboard,
    object_result(
        "OwnerDashboard",
        "The sales of today at each outlet and at all of them.",
        dashboard_example()
    )
);

/// The names of the events of `streamOwnerDashboard`.
///
/// - `dashboard`: the data is an `OwnerDashboard`, always the whole body, so a client never merges.
/// - `closing`: the data is a `DashboardStreamClosing`, sent just before the server ends the stream.
#[derive(Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("dashboard"))]
pub(in crate::api) enum OwnerDashboardEventName {
    Dashboard,
    Closing,
}

impl OwnerDashboardEventName {
    fn name(self) -> &'static str {
        match self {
            Self::Dashboard => "dashboard",
            Self::Closing => "closing",
        }
    }
}

/// Why the server ends a stream with a `closing` event.
///
/// - `token_expired`: the access token ran out. Refresh it and connect again.
#[derive(Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("token_expired"))]
pub(in crate::api) enum ClosingReason {
    TokenExpired,
}

/// The data of a `closing` event.
#[derive(Serialize, ToSchema)]
pub(in crate::api) struct DashboardStreamClosing {
    #[schema(inline)]
    reason: ClosingReason,
}

#[derive(FromQueryResult)]
struct Clock {
    generated_at: TimeDateTimeWithTimeZone,
}

#[derive(FromQueryResult)]
struct TokenLeft {
    token_left_ms: i64,
}

#[derive(FromQueryResult)]
struct OutletRow {
    outlet_id: Uuid,
    outlet_name: String,
    business_date: TimeDate,
    #[sea_orm(nested)]
    totals: Totals,
}

// The business date of each outlet is worked out in SQL, with the zone and the cut-off in force
// now, so no date or bound is computed here and the rollup row is found by its key. An outlet
// without a row shows zeros. An archived outlet stays while it has a row, because a till that was
// revoked can still push its backlog, and goes when it has none, so it is not clutter. The name
// orders the list and the id breaks a tie, so two outlets of one name keep their place.
const OUTLETS: &str =
    "select o.id as outlet_id, o.name::text as outlet_name, d.today as business_date,
            coalesce(r.sales_count, 0) as sales_count, coalesce(r.items_amount, 0) as items_amount,
            coalesce(r.discount_amount, 0) as discount_amount,
            coalesce(r.tax_amount, 0) as tax_amount, coalesce(r.total_amount, 0) as total_amount,
            coalesce(r.refund_amount, 0) as refund_amount,
            coalesce(r.refund_tax_amount, 0) as refund_tax_amount,
            coalesce(r.pass_through_amount, 0) as pass_through_amount,
            coalesce(r.costed_amount, 0) as costed_amount,
            coalesce(r.cost_e4, 0)::text as cost_e4
     from outlet o
     cross join lateral (select business_date(now(), o.id) as today) d
     left join daily_sales_rollup r
         on r.tenant_id = o.tenant_id and r.outlet_id = o.id and r.business_date = d.today
     where o.id = any($1) and (o.archived_at is null or r.outlet_id is not null)
     order by lower(o.name), o.id";

// One snapshot, so the clock and the rows agree. The default statement limit of 5 seconds is
// enough: the reads are keyed lookups on a few rows. It needs no `ensure_writable`, because a
// tenant that is read only still sees its sales.
async fn read(database: &Database, session: &Session) -> Result<OwnerDashboard, ApiError> {
    let tx = TenantTx::begin_snapshot(database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let dashboard = figures(&tx, session).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(dashboard)
}

// The first read of a stream: the figures and how long the access token lives. That is judged by
// the clock of the database, as the token itself is, so a phone with a wrong clock cannot make it
// too long, and it is asked once because the expiry does not move.
async fn read_first(
    database: &Database,
    session: &Session,
) -> Result<(OwnerDashboard, Duration), ApiError> {
    let tx = TenantTx::begin_snapshot(database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let dashboard = figures(&tx, session).await?;
    let left = one::<TokenLeft>(
        &tx,
        "select (extract(epoch from ($1::timestamptz - now())) * 1000)::bigint as token_left_ms",
        [session.expires_at.as_str().into()],
    )
    .await?;
    tx.commit().await.map_err(database_error)?;
    // A token that ran out between the sign-in check and this read has nothing left.
    let left = Duration::from_millis(u64::try_from(left.token_left_ms).unwrap_or(0));
    Ok((dashboard, left))
}

async fn one<T: FromQueryResult>(
    tx: &TenantTx,
    sql: &str,
    values: impl IntoIterator<Item = sea_orm::Value>,
) -> Result<T, ApiError> {
    T::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        values,
    ))
    .one(tx)
    .await
    .map_err(database_error)?
    .ok_or_else(|| {
        tracing::error!("a query of the owner dashboard that always has a row returned none");
        ApiError::Internal
    })
}

async fn figures(tx: &TenantTx, session: &Session) -> Result<OwnerDashboard, ApiError> {
    // The clock row exists even when no outlet row does, so it is a query of its own.
    let clock = one::<Clock>(tx, "select now() as generated_at", []).await?;
    let rows = OutletRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        OUTLETS,
        [session.outlet_ids.clone().into()],
    ))
    .all(tx)
    .await
    .map_err(database_error)?;

    let costs = Costs::of(session);
    let all_outlets = SalesTotals::of(&sum_totals(rows.iter().map(|row| &row.totals))?, costs)?;
    let outlets = rows
        .into_iter()
        .map(|row| {
            Ok(OwnerDashboardOutlet {
                outlet_id: row.outlet_id.to_string(),
                outlet_name: row.outlet_name,
                business_date: row.business_date.to_string(),
                totals: SalesTotals::of(&row.totals, costs)?,
            })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(OwnerDashboard {
        outlets,
        all_outlets,
        generated_at: utc_text(clock.generated_at),
    })
}

#[utoipa::path(
    get,
    path = "/owner-dashboard",
    operation_id = "getOwnerDashboard",
    tag = crate::api::OWNER_DASHBOARD_TAG,
    summary = "Get the sales of today at each outlet",
    description = "Returns, for each outlet the user works in, the sales and refunds of its current business date, and the sum over all those outlets. It needs `reports.view` and the owner-app access token as a bearer token, and the session cookie of the back office answers 401 `E-110006`. Each outlet has its own business date, by the cut-off and the time zone it has now, so outlets in other time zones can be on other dates, and `allOutlets` adds them as they are. The totals are those of `getSalesSummaryReport` for that date: refunds are not taken off `totalAmount`, and `refundAmount` is what was paid back on that date, whatever the date of the sale, without the money of a service that came back, which lowers `passThroughAmount`. `costAmount`, `grossProfitAmount` and `uncostedAmount` are null without `costs.view`. An outlet with no sale or refund yet today has zeros. An archived outlet is listed only while it has a sale or a refund on its current business date, because a till that was revoked can still push its backlog. The outlets are sorted by name without regard to letter case, then by id. A sale is in the figures once its push is acknowledged, so a sale on a till that has not synced is missing, and `generatedAt` says when the figures were read. A business date that rolls over, or an outlet that is renamed, shows on the next read, which `streamOwnerDashboard` does not send by itself. It works when the tenant is `read_only`. A statement that takes longer than 5 seconds answers 503 `E-100004`.",
    security(("bearer" = [])),
    responses(
        (status = OK, description = "The sales of today at each outlet.", body = OwnerDashboardBody),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn get_owner_dashboard(
    principal: AppPrincipal,
    State(database): State<Database>,
) -> Result<Json<OwnerDashboardBody>, ApiError> {
    principal.require(Permission::ReportsView)?;
    let dashboard = read(&database, &principal.session).await?;
    Ok(Json(OwnerDashboardBody::new(dashboard, Meta::default())))
}

#[cfg(test)]
mod tests {
    use super::OwnerDashboardEventName;

    // The frame is named by `name` and the schema by serde, so the two must agree.
    #[test]
    fn the_event_names_are_the_ones_the_schema_lists() {
        for name in [
            OwnerDashboardEventName::Dashboard,
            OwnerDashboardEventName::Closing,
        ] {
            let listed = serde_json::to_value(name).unwrap();
            assert_eq!(listed, name.name());
        }
    }
}
