// Extending the trial or the grace period of a shop (`docs/contract/platform.md`). What moves with the
// end is in `docs/contract/billing.md`, "Extension and suspension". The function that this calls is in
// migrations/20261226000005_extend_tenant.sql. It makes the checks and writes the entry of the log.

use axum::{Json, extract::Path, response::Response};
use sea_orm::prelude::Uuid;
use serde::Deserialize;
use utoipa::ToSchema;

use super::{
    principal::PlatformPrincipal,
    suspension::{REASON_MAX, instant_error, outcome},
    tenants::{PlatformTenantDetailBody, PlatformTenantMissing, read_detail},
};
use crate::{
    api::{
        envelope::Meta,
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidBodyOrPathRequest, NotSignedIn,
            PayloadTooLarge, database_error, invalid_field, response_examples,
        },
        fields::{display_text, not_an_instant, path_uuid},
        json::ApiJson,
        sync::instant::is_utc_instant,
    },
    platform::{Console, permission::PlatformPermission},
};

/// Request body of `extendPlatformTenant`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformTenantExtend {
    /// How many days of 24 hours to add to the end.
    #[schema(minimum = 1, maximum = 365, examples(7))]
    days: i32,
    /// The `stateEndsAt` that was shown to the person who confirms, compared in milliseconds.
    #[schema(format = DateTime, examples("2027-01-25T09:00:00.000Z"))]
    state_ends_at: String,
    /// Why. It is in the log only. 1 to 200 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 200, examples("Transfer is on its way"))]
    reason: String,
}

response_examples!(
    ExtendRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a staff member whose role lacks a permission the operation needs (`E-110011`), a shop that was extended before (`E-700021`), or more days than a role may give (`E-700022`). The Owner role gets neither of the last two.",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "permission",
            "The role lacks a permission.",
            ApiError::PermissionDenied
        ),
        (
            "extendedBefore",
            "The shop was extended before.",
            ApiError::TenantExtendedBefore
        ),
        (
            "tooManyDays",
            "More days than a role may give.",
            ApiError::TenantExtensionTooLong
        ),
    ]
);

response_examples!(
    ExtendConflict,
    "The shop is suspended (`E-700023`), it has nothing to extend (`E-700019`), its trial or its grace period does not end at `stateEndsAt` (`E-700020`), or its grace period would end too late (`E-700025`). Nothing changed.",
    [
        (
            "suspended",
            "The shop is suspended.",
            ApiError::TenantSuspended
        ),
        (
            "nothingToExtend",
            "Neither an unpaid trial nor a grace period runs.",
            ApiError::TenantNothingToExtend
        ),
        (
            "endChanged",
            "The end is another one now.",
            ApiError::TenantStateEndChanged
        ),
        (
            "graceTooLong",
            "The new end is not before `graceEndsBefore`.",
            ApiError::TenantGraceTooLong
        ),
    ]
);

fn check(outcome: &str) -> Result<(), ApiError> {
    Err(match outcome {
        "extended" => return Ok(()),
        "not_found" => ApiError::PlatformTenantNotFound,
        "suspended" => ApiError::TenantSuspended,
        "nothing_to_extend" => ApiError::TenantNothingToExtend,
        "end_changed" => ApiError::TenantStateEndChanged,
        "extended_before" => ApiError::TenantExtendedBefore,
        "too_many_days" => ApiError::TenantExtensionTooLong,
        "past_payment" => ApiError::TenantGraceTooLong,
        _ => {
            tracing::error!(outcome, "unknown outcome of an extension");
            ApiError::Internal
        }
    })
}

#[utoipa::path(
    post,
    path = "/platform/tenants/{tenantId}/extend",
    operation_id = "extendPlatformTenant",
    tag = crate::api::PLATFORM_TAG,
    summary = "Extend the trial or the grace period of a shop",
    description = "Moves the end of the unpaid trial or of the grace period that runs now by `days` days of 24 hours. It needs `invoices.view` and `tenants.extend`. A longer trial moves the period and the due date of the open invoice with it, and its number and its amount stay. A longer grace period changes no invoice: a shop that pays in it pays from the start of the grace. A role with the permission extends a shop once, by up to 30 days on a trial or 14 on a grace period, and any earlier extension of the shop counts. The Owner role extends again and by more days. The checks run in this order, and an extension that fails one of them changes nothing: a shop that does not exist or is deleted answers 404 `E-700011`, a suspended one 409 `E-700023`, one with neither an unpaid trial nor a grace period 409 `E-700019`, another end than `stateEndsAt` 409 `E-700020`, a shop that was extended before 403 `E-700021`, more days than the role may give 403 `E-700022`, and a grace period that would not end before `graceEndsBefore` 409 `E-700025`. A repeat after a lost answer is `E-700020`: the console then reads the shop again. The write is recorded in the log as `tenant.extend`, with the state, the days, the new end and the reason.",
    params(("tenantId" = String, Path, format = "uuid", description = "The shop.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e")),
    request_body(
        content = PlatformTenantExtend,
        description = "How long, and why.",
        example = json!({"days": 7, "stateEndsAt": "2027-01-25T09:00:00.000Z", "reason": "Transfer is on its way"}),
    ),
    security(("platformSession" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The shop with the new end.", body = PlatformTenantDetailBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ExtendRefused)),
        (status = NOT_FOUND, response = inline(PlatformTenantMissing)),
        (status = CONFLICT, response = inline(ExtendConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn extend_platform_tenant(
    principal: PlatformPrincipal,
    console: Console,
    Path(tenant_id): Path<String>,
    body: Result<ApiJson<PlatformTenantExtend>, Response>,
) -> Result<Json<PlatformTenantDetailBody>, Response> {
    let permissions = [
        PlatformPermission::InvoicesView,
        PlatformPermission::TenantsExtend,
    ];
    for permission in permissions {
        principal.require(permission)?;
    }
    let tenant_id: Uuid = path_uuid(&tenant_id, "tenantId")?;
    let ApiJson(body) = body?;
    if !(1..=365).contains(&body.days) {
        return Err(invalid_field("days", "`days` is from 1 to 365.".to_owned()));
    }
    if !is_utc_instant(&body.state_ends_at) {
        return Err(not_an_instant("stateEndsAt"));
    }
    let reason = display_text(body.reason, "reason", REASON_MAX)?;

    let (tx, is_owner) = principal
        .begin_write(&console.database, &permissions)
        .await?;
    let actor = principal.actor();
    let outcome = outcome(
        &tx,
        "select operator_extend_tenant($1, $2, $3::text::timestamptz, $4, $5, $6, $7) as outcome",
        [
            tenant_id.into(),
            body.days.into(),
            body.state_ends_at.into(),
            is_owner.into(),
            reason.into(),
            actor.name.into(),
            actor.staff_id.into(),
        ],
    )
    .await
    .map_err(|error| instant_error(error, "stateEndsAt"))?;
    check(&outcome)?;
    let tenant = read_detail(&tx, tenant_id).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(PlatformTenantDetailBody::new(tenant, Meta::default())))
}
