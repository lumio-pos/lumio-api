use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use sea_orm::{ActiveEnum, ConnectionTrait, DbBackend, Statement};
use serde::Deserialize;
use utoipa::ToSchema;

use super::{StaffMissing, guard, scope};
use crate::{
    api::{
        envelope::EmptySuccessBody,
        error::{
            ApiError, DatabaseUnavailable, Internal, NotSignedIn, PayloadTooLarge,
            RateLimitedOrBusy, database_error, identity_error, response_examples,
        },
        fields::path_uuid,
        json::ApiJson,
        principal::StaffPrincipal,
        read_only::ensure_writable,
        sync::change::{Reach, stamp_staff},
    },
    audit::Changes,
    db::{Database, entity::staff::LockState},
    identity::{Identity, Pin, PinError},
    permission::Permission,
};

/// Request body of `setStaffPin`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StaffPinSet {
    /// The new PIN: exactly 6 digits, `0` to `9`, and not an easy one. Only a salted verifier of it is stored, and it is never logged or returned.
    #[schema(pattern = "^[0-9]{6}$", examples("482916"))]
    pin: String,
}

response_examples!(
    SetStaffPinInvalid,
    "The body is not valid JSON, does not match the schema, or the PIN is not exactly 6 digits (`E-160002`) or too easy (`E-160003`), or a path parameter is malformed (`E-100008`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "invalidPin",
            "The PIN is not exactly 6 digits.",
            ApiError::InvalidPin
        ),
        ("pinTooEasy", "The PIN is too easy.", ApiError::PinTooEasy),
    ]
);

response_examples!(
    SetStaffPinRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user or a staff member of a cashier device who lacks the permission the operation needs (`E-110011`), a tenant whose subscription is read-only (`E-100010`), or a profile whose role holds a permission the caller lacks (`E-130005`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "permission",
            "The user or the staff member lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "readOnly",
            "The tenant is read-only.",
            ApiError::TenantReadOnly
        ),
        (
            "exceedsOwn",
            "The role of the profile holds a permission the caller lacks.",
            ApiError::RoleExceedsOwnPermissions
        ),
    ],
    staff_on_till
);

fn pin_error(error: PinError) -> ApiError {
    match error {
        PinError::NotSixDigits => ApiError::InvalidPin,
        PinError::TooEasy => ApiError::PinTooEasy,
    }
}

#[utoipa::path(
    put,
    path = "/staff/{staffId}/pin",
    operation_id = "setStaffPin",
    tag = crate::api::STAFF_TAG,
    summary = "Set the PIN of a staff profile",
    description = "Sets the PIN of a profile, or replaces it, and releases the hard lock of the profile, so it is also the way to release one. It also clears the timed lock and the count of wrong PINs that a refund on a cashier device counted. A till takes the new PIN only after its next pull, and ten wrong PINs in a row on a till that has not pulled lock the profile again. The call needs `staff.manage`. The PIN is exactly 6 digits and not an easy one, else 400 `E-160002` or `E-160003` on `pin`, and the answer never says which easy rule matched. The PIN is not written to a log or an audit entry. A profile that the user cannot see answers 404 `E-160001`. A profile whose role holds a permission the user lacks answers 403 `E-130005`. A tenant in `read_only` gets 403 `E-100010`. It works on a deactivated profile, and the same PIN as before is accepted. A profile that ever had a PIN set cannot be deleted. A cashier device calls it for its staff member, in its own outlet only. The write is recorded as `staff.pin_set`, with `isPinSet` and `lockState` only. Too many PIN sets from one address answer 429 `E-100007`, and too many hashes at once answer 429 `E-110009`: nothing is written, retry later.",
    params(
        ("staffId" = String, Path, format = "uuid", description = "The staff profile.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1"),
        StaffPrincipal,
    ),
    request_body(
        content = StaffPinSet,
        description = "The new PIN.",
        example = json!({"pin": "482916"}),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = OK, description = "The PIN is set and the lock is released.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(SetStaffPinInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(SetStaffPinRefused)),
        (status = NOT_FOUND, response = inline(StaffMissing)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimitedOrBusy),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn set_staff_pin(
    principal: StaffPrincipal,
    State(database): State<Database>,
    State(identity): State<Identity>,
    Path(staff_id): Path<String>,
    body: Result<ApiJson<StaffPinSet>, Response>,
) -> Result<Json<EmptySuccessBody>, Response> {
    principal.require(Permission::StaffManage)?;
    let ApiJson(body) = body?;
    let staff_id = path_uuid(&staff_id, "staffId")?;
    let pin = Pin::parse(&body.pin).map_err(pin_error)?;

    // The hash runs before the transaction, so it holds neither the profile row nor a connection of
    // the small pool.
    let verifier = identity.pin_verifier(pin).await.map_err(identity_error)?;

    let (tx, person) = principal
        .begin_access_write(&database, Permission::StaffManage, Some(staff_id))
        .await?;
    ensure_writable(&tx).await?;
    let target = scope::load(&tx, &person, staff_id).await?;
    guard::ensure_within_rights(&person, &target.role)?;
    // Raw SQL: the entity has no `pin_verifier` (see `db/entity.rs`).
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "update staff
         set pin_verifier = $1, pin_set_at = now(), lock_state = 'none', locked_at = null,
             failed_pin_count = 0, pin_locked_until = null
         where tenant_id = $2 and id = $3",
        [verifier.into(), tx.tenant_id().into(), staff_id.into()],
    ))
    .await
    .map_err(database_error)?;
    let mut changes = Changes::default();
    changes.record("isPinSet", target.row.pin_set_at.is_some(), true);
    changes.record(
        "lockState",
        target.row.lock_state.to_value(),
        LockState::None.to_value(),
    );
    changes
        .write(&tx, person.actor(), "staff.pin_set", "staff", staff_id)
        .await
        .map_err(database_error)?;
    // The PIN verifier and the lock state are in the pulled profile. A profile that is
    // deactivated is pulled nowhere, so this then stamps nothing.
    let reach = Reach::of(&target.row, &target.outlet_ids);
    stamp_staff(&tx, staff_id, &reach, &reach)
        .await
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}
