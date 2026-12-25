// The shops and their state (`docs/contract/platform.md`). The functions that this calls are in
// migrations/20261224700006_read_platform_tenants.sql, 20261226000003_suspend_tenant.sql and
// 20261226000005_extend_tenant.sql. Every member of the Lumio staff reads both answers, whatever the
// role, so neither may hold an invoice, an amount or a sale.

use axum::{Json, extract::Path, response::Response};
use sea_orm::{
    ConnectionTrait, DbBackend, FromQueryResult, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema, openapi::Schema};

use super::{ConsoleMissing, principal::PlatformPrincipal};
use crate::{
    api::{
        billing::{self, Subscription},
        envelope::{Meta, array_result, nullable_result, object_result, success_body},
        error::{
            ApiError, CrossSiteRequest, DatabaseUnavailable, Internal, InvalidQueryRequest,
            NotSignedIn, database_error, response_examples,
        },
        fields::{path_uuid, text_param},
        items::contains_pattern,
        paging::{Paging, Sort},
        query::ApiQuery,
        subscription::{self, SubscriptionStatus, utc_text},
    },
    db::entity::subscription::Model as SubscriptionRow,
    platform::Console,
};

/// A shop as the list of the console shows it.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformTenant {
    /// Tenant id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e")
    )]
    id: String,
    /// The name of the shop.
    #[schema(min_length = 1, max_length = 100, examples("Warung Bu Siti"))]
    name: String,
    /// When the shop signed up.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    created_at: String,
    #[schema(schema_with = subscription_status)]
    subscription_status: SubscriptionStatus,
    /// How many outlets of the shop are not archived.
    #[schema(minimum = 0, examples(2))]
    active_outlet_count: i64,
}

fn subscription_status() -> Schema {
    object_result(
        SubscriptionStatus::name(),
        "The subscription state of the shop now. It is what `getSubscriptionStatus` returns to the shop, unless the shop is suspended: then the shop gets `read_only`, and `state`, `stateEndsAt` and `changedAt` here are those that its dates give.",
        subscription::example(),
    )
}

fn tenant_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e",
        "name": "Warung Bu Siti",
        "createdAt": "2026-12-19T09:00:00.000Z",
        "subscriptionStatus": subscription::example(),
        "activeOutletCount": 2,
    })
}

/// An outlet of a shop, as Lumio staff see it.
#[derive(FromQueryResult, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformTenantOutlet {
    /// Outlet id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    id: String,
    /// The name of the outlet.
    #[schema(min_length = 1, max_length = 100, examples("Cabang Sudirman"))]
    name: String,
    /// False when the outlet is archived.
    #[schema(examples(true))]
    is_active: bool,
}

/// An owner of a shop, whom Lumio staff contact.
#[derive(FromQueryResult, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformTenantOwner {
    /// The name on the staff profile of the owner.
    #[schema(min_length = 1, max_length = 100, examples("Siti"))]
    name: String,
    /// The email the owner signs in to the back office with, lowercase.
    #[schema(min_length = 3, max_length = 254, examples("siti@example.com"))]
    email: String,
}

/// How a trial or a grace period of a shop was extended, and by whom.
#[derive(FromQueryResult, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformTenantExtension {
    /// How many days were added.
    #[schema(minimum = 1, examples(7))]
    days: i32,
    /// When it was extended.
    #[schema(format = DateTime, examples("2027-01-20T09:00:00.000Z"))]
    at: String,
    /// The name of the member of the Lumio staff at that time.
    #[schema(min_length = 1, max_length = 100, examples("Rina"))]
    actor_name: String,
}

/// Why a shop is suspended, and by whom.
#[derive(FromQueryResult, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformTenantSuspension {
    /// When the suspension started.
    #[schema(format = DateTime, examples("2027-01-10T09:00:00.000Z"))]
    at: String,
    /// The name of the member of the Lumio staff at that time.
    #[schema(min_length = 1, max_length = 100, examples("Rina"))]
    actor_name: String,
    /// Why, in the words of that person. The shop never gets it.
    #[schema(min_length = 1, max_length = 200, examples("Transfer was reversed"))]
    reason: String,
}

/// A shop with what Lumio staff need to answer it.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformTenantDetail {
    /// Tenant id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e")
    )]
    id: String,
    /// The name of the shop.
    #[schema(min_length = 1, max_length = 100, examples("Warung Bu Siti"))]
    name: String,
    /// When the shop signed up.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    created_at: String,
    #[schema(schema_with = subscription)]
    subscription: Subscription,
    #[schema(schema_with = outlets)]
    outlets: Vec<PlatformTenantOutlet>,
    #[schema(schema_with = owners)]
    owners: Vec<PlatformTenantOwner>,
    #[schema(required = true, schema_with = last_extension)]
    last_extension: Option<PlatformTenantExtension>,
    /// An extended grace period has to end before this instant, so that the shop can still pay its invoice. Null unless the dates of the shop give `grace`.
    #[schema(required = true, format = DateTime, examples("2027-02-18T09:00:00.000Z"))]
    grace_ends_before: Option<String>,
    #[schema(required = true, schema_with = suspension)]
    suspension: Option<PlatformTenantSuspension>,
}

fn subscription() -> Schema {
    object_result(
        Subscription::name(),
        "The subscription of the shop now, as `getSubscription` returns it to the shop, with one difference: while the shop is suspended, `status` and `graceEndsAt` are those that its dates give. It holds no amount.",
        billing::subscription_example(),
    )
}

fn outlets() -> Schema {
    array_result(
        PlatformTenantOutlet::name(),
        "The outlets of the shop: the active ones first, then the archived ones, each by name.",
        outlets_example(),
    )
}

fn outlets_example() -> Value {
    json!([
        {"id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0", "name": "Cabang Sudirman", "isActive": true},
        {"id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca1", "name": "Pusat", "isActive": true},
    ])
}

fn owners() -> Schema {
    array_result(
        PlatformTenantOwner::name(),
        "Whom to contact: the active staff profiles with the Owner role of the shop and a back-office account, by name.",
        owners_example(),
    )
}

fn owners_example() -> Value {
    json!([{"name": "Siti", "email": "siti@example.com"}])
}

fn last_extension() -> Schema {
    nullable_result(
        PlatformTenantExtension::name(),
        "The latest extension of a trial or a grace period. Null when the shop was never extended.",
        Value::Null,
    )
}

fn suspension() -> Schema {
    nullable_result(
        PlatformTenantSuspension::name(),
        "The suspension that runs now. Null while the shop is not suspended.",
        Value::Null,
    )
}

success_body!(
    pub(super) PlatformTenantListBody,
    "Body of a successful response that returns shops.",
    Vec<PlatformTenant>,
    array_result(
        PlatformTenant::name(),
        "The shops.",
        json!([tenant_example()])
    )
);

success_body!(
    pub(super) PlatformTenantDetailBody,
    "Body of a successful response that returns one shop.",
    PlatformTenantDetail,
    object_result(
        PlatformTenantDetail::name(),
        "The shop.",
        json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e",
            "name": "Warung Bu Siti",
            "createdAt": "2026-12-19T09:00:00.000Z",
            "subscription": billing::subscription_example(),
            "outlets": outlets_example(),
            "owners": owners_example(),
            "lastExtension": null,
            "graceEndsBefore": null,
            "suspension": null,
        })
    )
);

/// The state of a shop as the list filters by it: the one that the dates of the shop give, or `suspended`, whatever the dates give.
#[derive(Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum PlatformTenantState {
    Trial,
    Active,
    Grace,
    ReadOnly,
    Suspended,
}

impl PlatformTenantState {
    // The text that `subscription_state` in the database gives.
    fn name(self) -> &'static str {
        match self {
            Self::Trial => "trial",
            Self::Active => "active",
            Self::Grace => "grace",
            Self::ReadOnly => "read_only",
            Self::Suspended => "suspended",
        }
    }
}

/// Query of `listPlatformTenants`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformTenantListQuery {
    /// Only the shops with this text in their name or in the number of one of their invoices, in any letter case. `%` and `_` mean themselves. An empty text is no filter.
    #[param(example = "siti")]
    search: Option<String>,
    /// Only the shops in this state now. A suspended shop is in `suspended` alone. Absent lists every shop.
    #[param(inline, example = "grace")]
    state: Option<PlatformTenantState>,
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many shops a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `name` or `createdAt`, with `-` in front for descending order. Default `name`. Shops with the same value come in the order of `id`.
    #[param(example = "name")]
    sort: Option<String>,
}

response_examples!(
    pub(super) PlatformTenantMissing,
    "The shop does not exist, or is deleted (`E-700011`), or the request is not on the host of the console, or the console is off (`E-100002`).",
    [
        (
            "tenant",
            "The shop does not exist.",
            ApiError::PlatformTenantNotFound
        ),
        (
            "console",
            "The request is not on the host of the console.",
            ApiError::NotFound
        ),
    ]
);

// A row of `operator_tenants`.
#[derive(FromQueryResult)]
struct TenantRow {
    name: String,
    created_at: TimeDateTimeWithTimeZone,
    #[sea_orm(nested(prefix = "subscription_"))]
    subscription: SubscriptionRow,
    grace_ends_before: Option<TimeDateTimeWithTimeZone>,
}

// The shops that the pattern `$1` matches, in the state `$2`. `operator_tenants` does not count the
// outlets, because it makes a row for every match, to count and to order them. Here they are counted
// for the shops up to the end of the page, the ones that `offset` skips included.
const LISTED: &str = "select *,
        (select count(*) from operator_tenant_outlets(subscription_tenant_id) where is_active)
            as active_outlets
     from operator_tenants(null, $1, $2)";

// A row of `LISTED`.
#[derive(FromQueryResult)]
struct ListedRow {
    #[sea_orm(nested)]
    tenant: TenantRow,
    active_outlets: i64,
}

impl From<ListedRow> for PlatformTenant {
    fn from(row: ListedRow) -> Self {
        let tenant = row.tenant;
        Self {
            id: tenant.subscription.tenant_id.to_string(),
            name: tenant.name,
            created_at: utc_text(tenant.created_at),
            subscription_status: subscription::status_for_console(
                &tenant.subscription,
                TimeDateTimeWithTimeZone::now_utc(),
            ),
            active_outlet_count: row.active_outlets,
        }
    }
}

// A statement with the id of the shop as its one value.
fn of_tenant(sql: &str, tenant_id: Uuid) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, [tenant_id.into()])
}

/// The shop with everything of the detail, as the transaction sees it.
pub(super) async fn read_detail(
    tx: &impl ConnectionTrait,
    tenant_id: Uuid,
) -> Result<PlatformTenantDetail, ApiError> {
    let tenant = TenantRow::find_by_statement(of_tenant(
        "select * from operator_tenants($1, null)",
        tenant_id,
    ))
    .one(tx)
    .await
    .map_err(database_error)?
    .ok_or(ApiError::PlatformTenantNotFound)?;
    let outlets = PlatformTenantOutlet::find_by_statement(of_tenant(
        "select id::text, name, is_active from operator_tenant_outlets($1)
         order by is_active desc, lower(name), id",
        tenant_id,
    ))
    .all(tx)
    .await
    .map_err(database_error)?;
    let owners = PlatformTenantOwner::find_by_statement(of_tenant(
        "select * from operator_tenant_owners($1) order by lower(name), email",
        tenant_id,
    ))
    .all(tx)
    .await
    .map_err(database_error)?;
    let last_extension = PlatformTenantExtension::find_by_statement(of_tenant(
        "select * from operator_tenant_extension($1)",
        tenant_id,
    ))
    .one(tx)
    .await
    .map_err(database_error)?;
    let suspension = PlatformTenantSuspension::find_by_statement(of_tenant(
        "select * from operator_tenant_suspension($1)",
        tenant_id,
    ))
    .one(tx)
    .await
    .map_err(database_error)?;

    let active = outlets.iter().filter(|outlet| outlet.is_active).count();
    let status =
        subscription::status_for_console(&tenant.subscription, TimeDateTimeWithTimeZone::now_utc());
    let grace_ends_before = status
        .grace_ends_at()
        .and(tenant.grace_ends_before)
        .map(utc_text);
    Ok(PlatformTenantDetail {
        id: tenant_id.to_string(),
        name: tenant.name,
        created_at: utc_text(tenant.created_at),
        subscription: billing::subscription_of(tenant.subscription, status, active as u64)?,
        outlets,
        owners,
        last_extension,
        grace_ends_before,
        suspension,
    })
}

#[utoipa::path(
    get,
    path = "/platform/tenants",
    operation_id = "listPlatformTenants",
    tag = crate::api::PLATFORM_TAG,
    summary = "List the shops",
    description = "Returns one page of the shops, by name unless `sort` says otherwise. The filters combine with and. Every signed-in staff member may call it, and search by an invoice number too, because a row holds no invoice and no amount. A deleted shop is not listed.",
    params(PlatformTenantListQuery),
    security(("platformSession" = [])),
    responses(
        (status = OK, description = "A page of shops.", body = PlatformTenantListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_platform_tenants(
    _: PlatformPrincipal,
    console: Console,
    query: Result<ApiQuery<PlatformTenantListQuery>, Response>,
) -> Result<Json<PlatformTenantListBody>, Response> {
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let sort = Sort::parse(query.sort.as_deref())?;
    let pattern = text_param(query.search.as_deref(), "search")?
        .filter(|text| !text.is_empty())
        .map(contains_pattern);

    let tx = console
        .database
        .begin_snapshot()
        .await
        .map_err(database_error)?;
    let (rows, total) = paging
        .fetch_sql::<ListedRow>(
            &tx,
            LISTED,
            &sort.order_by("subscription_tenant_id"),
            vec![
                pattern.into(),
                query.state.map(PlatformTenantState::name).into(),
            ],
        )
        .await?;
    tx.commit().await.map_err(database_error)?;
    let tenants = rows.into_iter().map(PlatformTenant::from).collect();
    Ok(Json(PlatformTenantListBody::new(
        tenants,
        paging.meta(total),
    )))
}

#[utoipa::path(
    get,
    path = "/platform/tenants/{tenantId}",
    operation_id = "getPlatformTenant",
    tag = crate::api::PLATFORM_TAG,
    summary = "Get a shop",
    description = "Returns one shop with its subscription, its outlets and whom to contact. Every signed-in staff member may call it, and the answer has the same fields for every role. It holds no invoice and no sales figure: `listPlatformInvoices` with `tenantId` lists the invoices of the shop and needs `invoices.view`. A shop that does not exist or is deleted answers 404 `E-700011`.",
    params(("tenantId" = String, Path, format = "uuid", description = "The shop.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e")),
    security(("platformSession" = [])),
    responses(
        (status = OK, description = "The shop.", body = PlatformTenantDetailBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = NOT_FOUND, response = inline(PlatformTenantMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_platform_tenant(
    _: PlatformPrincipal,
    console: Console,
    Path(tenant_id): Path<String>,
) -> Result<Json<PlatformTenantDetailBody>, Response> {
    let tenant_id = path_uuid(&tenant_id, "tenantId")?;

    let tx = console
        .database
        .begin_snapshot()
        .await
        .map_err(database_error)?;
    let tenant = read_detail(&tx, tenant_id).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(PlatformTenantDetailBody::new(tenant, Meta::default())))
}
