// `createEnrolmentCode` (`docs/contract/devices.md`, "createEnrolmentCode"). The code is shown once,
// in the response of the create, and is in no log and no audit entry.

use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, QueryFilter, QuerySelect, Statement,
    prelude::{Expr, TimeDateTimeWithTimeZone, Uuid},
    sea_query::{LockType, SimpleExpr},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use super::letter;
use crate::{
    api::{
        envelope::{Meta, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidBodyOrPathRequest, NotSignedIn,
            PayloadTooLarge, database_error, identity_error, response_examples,
        },
        fields::{body_uuid, path_uuid},
        json::ApiJson,
        principal::Principal,
        read_only::ensure_writable,
        subscription::utc_text,
    },
    audit::{self, Actor},
    db::{
        Database, TenantTx,
        entity::{device, device_enrolment_code, outlet, staff},
    },
    identity::{EnrolmentCode as NewCode, claim_enrolment_handle},
    permission::Permission,
};

const VALID_FOR: Duration = Duration::from_secs(10 * 60);
// 4 characters make 2^20 handles, and at most a few codes are live at a time, so a second try is
// already rare.
const HANDLE_TRIES: usize = 5;

/// Request body of `createEnrolmentCode`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct EnrolmentCodeCreate {
    /// The device to enrol again: new key, new epoch, in the outlet of the path. It must be a device of the tenant that is not revoked. Absent means a new device.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    device_id: Option<String>,
}

/// The code a manager reads out to a till. It is returned once, by `createEnrolmentCode`, and no other operation shows it.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct EnrolmentCode {
    /// Id of the code record, for the audit log. Not the code.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d30")
    )]
    id: String,
    /// The code to type on the till: 10 characters of Crockford base32 in upper case. The till also accepts it with a hyphen after the fourth character. The server keeps no copy of it.
    #[schema(
        min_length = 10,
        max_length = 10,
        pattern = "^[0-9A-HJKMNP-TV-Z]{10}$",
        examples("7K2M9QXB4T")
    )]
    code: String,
    /// The outlet it enrols to.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// The device it enrols again. Null for a new device.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    device_id: Option<String>,
    /// When the code stops working: 10 minutes after it was made.
    #[schema(format = DateTime, examples("2026-12-20T09:10:00.000Z"))]
    expires_at: String,
}

fn code_example() -> serde_json::Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d30",
        "code": "7K2M9QXB4T",
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "deviceId": null,
        "expiresAt": "2026-12-20T09:10:00.000Z",
    })
}

success_body!(
    pub(in crate::api) EnrolmentCodeBody,
    "Body of a successful response that returns a new enrolment code.",
    EnrolmentCode,
    object_result(
        EnrolmentCode::name(),
        "The enrolment code. It is shown in this response only.",
        code_example()
    )
);

response_examples!(
    CreateEnrolmentCodeRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks `devices.manage` (`E-110011`), an outlet outside the outlets the user works in (`E-180002`), the device of the code is revoked (`E-170005`), or a tenant whose subscription is read-only and a code for a new device (`E-100010`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "outOfScope",
            "The outlet is outside the user's outlets.",
            ApiError::OutletOutOfScope
        ),
        (
            "deviceRevoked",
            "The device is revoked.",
            ApiError::DeviceRevoked
        ),
        (
            "readOnly",
            "The tenant is read-only and the code is for a new device.",
            ApiError::TenantReadOnly
        ),
    ]
);

response_examples!(
    CreateEnrolmentCodeMissing,
    "The outlet does not exist or belongs to another tenant (`E-180001`), or the device does not exist, belongs to another tenant, or is in an outlet the user does not work in (`E-170001`).",
    [
        (
            "outletMissing",
            "The outlet is not found.",
            ApiError::OutletNotFound
        ),
        (
            "deviceMissing",
            "The device is not found.",
            ApiError::DeviceNotFound
        ),
    ]
);

response_examples!(
    CreateEnrolmentCodeConflict,
    "The outlet is archived (`E-180004`), or the code would need a new letter and all 26 letters of the outlet are taken by devices that are not revoked (`E-170006`).",
    [
        (
            "outletArchived",
            "The outlet is archived.",
            ApiError::OutletArchived
        ),
        (
            "lettersUsed",
            "All 26 device letters of the outlet are in use.",
            ApiError::DeviceLettersUsed
        ),
    ]
);

// A handle that no live code holds, claimed until the end of the transaction.
async fn unclaimed_code(tx: &TenantTx, now: TimeDateTimeWithTimeZone) -> Result<NewCode, ApiError> {
    for _ in 0..HANDLE_TRIES {
        let code = NewCode::generate().map_err(|error| identity_error(error.into()))?;
        if claim_enrolment_handle(tx, code.handle(), now)
            .await
            .map_err(database_error)?
        {
            return Ok(code);
        }
    }
    tracing::error!("no free enrolment handle after {HANDLE_TRIES} tries");
    Err(ApiError::Internal)
}

// Ends the codes that match `which` and are live at `now`, so none of them enrols a till.
async fn end_codes(
    tx: &TenantTx,
    which: SimpleExpr,
    now: TimeDateTimeWithTimeZone,
) -> Result<(), ApiError> {
    device_enrolment_code::Entity::update_many()
        .col_expr(device_enrolment_code::Column::EndedAt, Expr::value(now))
        .filter(which)
        .filter(device_enrolment_code::Column::UsedAt.is_null())
        .filter(device_enrolment_code::Column::EndedAt.is_null())
        .filter(device_enrolment_code::Column::ExpiresAt.gt(now))
        .exec(tx)
        .await
        .map_err(database_error)?;
    Ok(())
}

/// Ends the live codes of a device.
pub(in crate::api) async fn end_codes_of_device(
    tx: &TenantTx,
    device_id: Uuid,
    now: TimeDateTimeWithTimeZone,
) -> Result<(), ApiError> {
    end_codes(
        tx,
        device_enrolment_code::Column::DeviceId.eq(device_id),
        now,
    )
    .await
}

/// Ends the live codes a staff member made.
pub(in crate::api) async fn end_codes_made_by(
    tx: &TenantTx,
    staff_id: Uuid,
    now: TimeDateTimeWithTimeZone,
) -> Result<(), ApiError> {
    end_codes(
        tx,
        device_enrolment_code::Column::CreatedBy.eq(staff_id),
        now,
    )
    .await
}

#[utoipa::path(
    post,
    path = "/outlets/{outletId}/enrolment-codes",
    operation_id = "createEnrolmentCode",
    tag = crate::api::DEVICES_TAG,
    summary = "Make an enrolment code for an outlet",
    description = "Makes the code that enrols a till to the outlet, and shows it once, in this response. It needs `devices.manage`, and the outlet must be one the user works in. The code is 10 characters of Crockford base32, valid 10 minutes, usable once, and ended by 5 wrong secrets. Only a hash is stored, and the code is in no log and no audit entry. There is no replay: each call makes a new code, and an older live code of the outlet stays valid. With `deviceId` the code enrols that device again, and a new code for a device ends every earlier live code of the same device. The device must be one of the tenant in an outlet the user works in, else 404 `E-170001`, and not revoked, else 403 `E-170005`. A code for a new device, or for a device that moves to another outlet, needs a free device letter in the outlet, else 409 `E-170006`. An archived outlet answers 409 `E-180004`. A tenant in `read_only` gets 403 `E-100010` for a code for a new device, and can make a code for a device that exists. The write is recorded as `enrolment_code.create`, with the outlet, the device and the expiry only.",
    params(("outletId" = String, Path, format = "uuid", description = "The outlet the code enrols to.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")),
    request_body(
        content = EnrolmentCodeCreate,
        description = "The device to enrol again, or nothing for a new device.",
        example = json!({}),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = CREATED, description = "The code is made.", body = EnrolmentCodeBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(CreateEnrolmentCodeRefused)),
        (status = NOT_FOUND, response = inline(CreateEnrolmentCodeMissing)),
        (status = CONFLICT, response = inline(CreateEnrolmentCodeConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn create_enrolment_code(
    principal: Principal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    body: Result<ApiJson<EnrolmentCodeCreate>, Response>,
) -> Result<(StatusCode, Json<EnrolmentCodeBody>), Response> {
    principal.require(Permission::DevicesManage)?;
    let ApiJson(body) = body?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let device_id = body
        .device_id
        .as_deref()
        .map(|id| body_uuid(id, "deviceId"))
        .transpose()?;
    let session = &principal.session;
    let works_in =
        |outlet_id: &Uuid| session.has_all_outlets || session.outlet_ids.contains(outlet_id);

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    // `FOR SHARE` waits for the `FOR NO KEY UPDATE` of `deactivateStaff`, which the foreign key
    // on `created_by` (`FOR KEY SHARE`) does not, so no live code outlives a deactivation.
    let maker = staff::Entity::find_by_id((tx.tenant_id(), session.staff_id))
        .lock(LockType::Share)
        .one(&tx)
        .await
        .map_err(database_error)?;
    if maker.is_none_or(|row| row.deactivated_at.is_some()) {
        return Err(ApiError::NotSignedIn.into());
    }
    // A device that exists may be enrolled again, whatever the subscription, so a till of a lapsed
    // tenant can still sell what it has queued.
    if device_id.is_none() {
        ensure_writable(&tx).await?;
    }
    if !works_in(&outlet_id) {
        return Err(ApiError::OutletOutOfScope.into());
    }
    // `FOR SHARE` conflicts with the `FOR NO KEY UPDATE` of `archiveOutlet`, so a code cannot be
    // made while an archive is in flight.
    let outlet = outlet::Entity::find_by_id((tx.tenant_id(), outlet_id))
        .lock(LockType::Share)
        .one(&tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::OutletNotFound)?;
    if outlet.archived_at.is_some() {
        return Err(ApiError::OutletArchived.into());
    }

    // Locked, so two codes for one device end each other's predecessors one after the other.
    let device = match device_id {
        Some(id) => Some(
            device::Entity::find_by_id((tx.tenant_id(), id))
                .lock(LockType::NoKeyUpdate)
                .one(&tx)
                .await
                .map_err(database_error)?
                .filter(|row| works_in(&row.outlet_id))
                .ok_or(ApiError::DeviceNotFound)?,
        ),
        None => None,
    };
    if device.as_ref().is_some_and(|row| row.revoked_at.is_some()) {
        return Err(ApiError::DeviceRevoked.into());
    }
    // The enrolment takes the letter under a lock, so this only refuses early.
    let needs_letter = device.as_ref().is_none_or(|row| row.outlet_id != outlet_id);
    if needs_letter && letter::first_free(&tx, outlet_id).await?.is_none() {
        return Err(ApiError::DeviceLettersUsed.into());
    }

    let now = TimeDateTimeWithTimeZone::now_utc();
    let expires_at = now + VALID_FOR;
    if let Some(device_id) = device_id {
        end_codes_of_device(&tx, device_id, now).await?;
    }
    let code = unclaimed_code(&tx, now).await?;
    let code_id: Uuid = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "insert into device_enrolment_code
                 (tenant_id, outlet_id, device_id, handle, secret_hash, expires_at, created_by)
             values ($1, $2, $3, $4, $5, $6, $7)
             returning id",
            [
                tx.tenant_id().into(),
                outlet_id.into(),
                device_id.into(),
                code.handle().into(),
                code.hash().into(),
                expires_at.into(),
                session.staff_id.into(),
            ],
        ))
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!("an enrolment code that was inserted returned no row");
            ApiError::Internal
        })?
        .try_get("", "id")
        .map_err(database_error)?;
    audit::record(
        &tx,
        Actor::Staff(session.staff_id),
        "enrolment_code.create",
        "enrolment_code",
        code_id,
        None,
        Some(json!({
            "outletId": outlet_id.to_string(),
            "deviceId": device_id.map(|id| id.to_string()),
            "expiresAt": utc_text(expires_at),
        })),
    )
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;

    let result = EnrolmentCode {
        id: code_id.to_string(),
        code: code.as_str().to_owned(),
        outlet_id: outlet_id.to_string(),
        device_id: device_id.map(|id| id.to_string()),
        expires_at: utc_text(expires_at),
    };
    Ok((
        StatusCode::CREATED,
        Json(EnrolmentCodeBody::new(result, Meta::default())),
    ))
}
