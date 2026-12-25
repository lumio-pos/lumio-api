// Suspending a shop and ending the suspension (`docs/contract/platform.md`). What a suspension means
// for the shop is in `docs/contract/billing.md`, "Extension and suspension". The functions that this
// calls are in migrations/20261225000005_suspend_tenant.sql. They write the entry of the log.

use axum::{Json, extract::Path, response::Response};
use sea_orm::{ConnectionTrait, DbErr, Statement, Value, prelude::Uuid};
use serde::Deserialize;
use utoipa::ToSchema;

use super::{
    principal::PlatformPrincipal,
    tenants::{PlatformTenantDetailBody, PlatformTenantMissing, read_detail},
};
use crate::{
    api::{
        envelope::Meta,
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidBodyOrPathRequest, NotSignedIn,
            PayloadTooLarge, database_error, response_examples, response_type, sqlstate,
        },
        fields::{display_text, not_an_instant, path_uuid},
        json::ApiJson,
        sync::instant::is_utc_instant,
    },
    platform::Console,
};

const REASON_MAX: usize = 200;

/// Request body of `suspendPlatformTenant`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformTenantSuspend {
    /// Why. Every member of the Lumio staff reads it in the detail of the shop, and the shop never does. 1 to 200 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 200, examples("Transfer was reversed"))]
    reason: String,
}

/// Request body of `unsuspendPlatformTenant`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformTenantUnsuspend {
    /// The start of the suspension that was shown to the person who confirms, compared in milliseconds.
    #[schema(format = DateTime, examples("2027-01-10T09:00:00.000Z"))]
    suspended_at: String,
    /// Why. It is in the log only. 1 to 200 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 200, examples("Paid in full"))]
    reason: String,
}

response_examples!(
    OwnerWriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), or a staff member who is not an Owner (`E-110011`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "notOwner",
            "The staff member is not an Owner.",
            ApiError::PermissionDenied
        ),
    ]
);

response_type!(
    AlreadySuspended,
    ApiError::TenantSuspended,
    "The shop is suspended already (`E-700023`). Nothing changed."
);

response_type!(
    NotSuspended,
    ApiError::TenantNotSuspended,
    "The shop is not suspended, or its suspension did not start at `suspendedAt` (`E-700024`). Nothing changed."
);

// Runs one of the two functions, which answers with one word.
async fn outcome(
    tx: &impl ConnectionTrait,
    sql: &str,
    values: impl IntoIterator<Item = Value>,
) -> Result<String, DbErr> {
    tx.query_one_raw(Statement::from_sql_and_values(
        tx.get_database_backend(),
        sql,
        values,
    ))
    .await?
    .ok_or_else(|| DbErr::RecordNotFound("outcome".to_owned()))?
    .try_get("", "outcome")
}

fn refusal(outcome: &str) -> ApiError {
    match outcome {
        "not_found" => ApiError::PlatformTenantNotFound,
        "already_suspended" => ApiError::TenantSuspended,
        "not_suspended" => ApiError::TenantNotSuspended,
        _ => {
            tracing::error!(outcome, "unknown outcome of a suspension");
            ApiError::Internal
        }
    }
}

#[utoipa::path(
    post,
    path = "/platform/tenants/{tenantId}/suspend",
    operation_id = "suspendPlatformTenant",
    tag = crate::api::PLATFORM_TAG,
    summary = "Suspend a shop",
    description = "Stops a shop until `unsuspendPlatformTenant`. It needs the Owner role. A shop can be suspended in every state. From then on the shop gets the state `read_only`, whatever its dates give, and `suspendedAt`, but not the reason. Its tills hear of it at their next pull or push, and what they push later is stored. The dates of the shop do not change, its invoices are issued and paid as before, and a payment does not end the suspension. The data of the shop is not deleted while it is suspended. A shop that does not exist or is deleted answers 404 `E-700011`, and one that is suspended already 409 `E-700023`: the console then reads the shop again, because the first answer may have been lost. The write is recorded in the log as `tenant.suspend`, with the reason.",
    params(("tenantId" = String, Path, format = "uuid", description = "The shop.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e")),
    request_body(
        content = PlatformTenantSuspend,
        description = "Why the shop is suspended.",
        example = json!({"reason": "Transfer was reversed"}),
    ),
    security(("platformSession" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The shop, now suspended.", body = PlatformTenantDetailBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(OwnerWriteRefused)),
        (status = NOT_FOUND, response = inline(PlatformTenantMissing)),
        (status = CONFLICT, response = inline(AlreadySuspended)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn suspend_platform_tenant(
    principal: PlatformPrincipal,
    console: Console,
    Path(tenant_id): Path<String>,
    body: Result<ApiJson<PlatformTenantSuspend>, Response>,
) -> Result<Json<PlatformTenantDetailBody>, Response> {
    principal.require_owner()?;
    let tenant_id: Uuid = path_uuid(&tenant_id, "tenantId")?;
    let ApiJson(body) = body?;
    let reason = display_text(body.reason, "reason", REASON_MAX)?;

    let tx = principal.begin_owner_write(&console.database).await?;
    let actor = principal.actor();
    let outcome = outcome(
        &tx,
        "select operator_suspend_tenant($1, $2, $3, $4) as outcome",
        [
            tenant_id.into(),
            reason.into(),
            actor.name.into(),
            actor.staff_id.into(),
        ],
    )
    .await
    .map_err(database_error)?;
    if outcome != "suspended" {
        return Err(refusal(&outcome).into());
    }
    let tenant = read_detail(&tx, tenant_id).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(PlatformTenantDetailBody::new(tenant, Meta::default())))
}

#[utoipa::path(
    post,
    path = "/platform/tenants/{tenantId}/unsuspend",
    operation_id = "unsuspendPlatformTenant",
    tag = crate::api::PLATFORM_TAG,
    summary = "End the suspension of a shop",
    description = "Ends the suspension that started at `suspendedAt`. It needs the Owner role. The shop is then in the state that its dates give at that moment and gets no time back, so when they give `read_only` it still cannot sell until it pays. The data of the shop is not deleted in the 30 days after. A shop that does not exist or is deleted answers 404 `E-700011`. One that is not suspended, or whose suspension started at another time, answers 409 `E-700024`, so an old dialog never ends a newer suspension: the console then reads the shop again. The write is recorded in the log as `tenant.unsuspend`, with the reason.",
    params(("tenantId" = String, Path, format = "uuid", description = "The shop.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e")),
    request_body(
        content = PlatformTenantUnsuspend,
        description = "Which suspension ends, and why.",
        example = json!({"suspendedAt": "2027-01-10T09:00:00.000Z", "reason": "Paid in full"}),
    ),
    security(("platformSession" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The shop, not suspended any more.", body = PlatformTenantDetailBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(OwnerWriteRefused)),
        (status = NOT_FOUND, response = inline(PlatformTenantMissing)),
        (status = CONFLICT, response = inline(NotSuspended)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn unsuspend_platform_tenant(
    principal: PlatformPrincipal,
    console: Console,
    Path(tenant_id): Path<String>,
    body: Result<ApiJson<PlatformTenantUnsuspend>, Response>,
) -> Result<Json<PlatformTenantDetailBody>, Response> {
    principal.require_owner()?;
    let tenant_id: Uuid = path_uuid(&tenant_id, "tenantId")?;
    let ApiJson(body) = body?;
    if !is_utc_instant(&body.suspended_at) {
        return Err(not_an_instant("suspendedAt"));
    }
    let reason = display_text(body.reason, "reason", REASON_MAX)?;

    let tx = principal.begin_owner_write(&console.database).await?;
    let actor = principal.actor();
    let outcome = outcome(
        &tx,
        "select operator_unsuspend_tenant($1, $2::text::timestamptz, $3, $4, $5) as outcome",
        [
            tenant_id.into(),
            body.suspended_at.into(),
            reason.into(),
            actor.name.into(),
            actor.staff_id.into(),
        ],
    )
    .await
    .map_err(|error| match sqlstate(&error) {
        // Class 22 is a data exception: a date that does not exist.
        Some(state) if state.starts_with("22") => not_an_instant("suspendedAt"),
        _ => database_error(error).into(),
    })?;
    if outcome != "ended" {
        return Err(refusal(&outcome).into());
    }
    let tenant = read_detail(&tx, tenant_id).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(PlatformTenantDetailBody::new(tenant, Meta::default())))
}
