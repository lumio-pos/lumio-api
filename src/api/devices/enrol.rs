// `enrolDevice` (`docs/contract/devices.md`, "enrolDevice"). The code in the body is the only
// credential, and it names the tenant, the outlet and, for a device that enrols again, the device.
// Nothing of the three comes from the body.

use axum::{Json, extract::State, http::StatusCode, response::Response};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QuerySelect, Set,
    prelude::{Expr, TimeDateTimeWithTimeZone, Uuid},
    sea_query::LockType,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{ToSchema, openapi::Schema};

use super::{Device, DeviceTokens, device_example, letter, tokens_example};
use crate::{
    api::{
        envelope::{Meta, object_result, success_body},
        error::{
            ApiError, CrossSiteRequest, DatabaseUnavailable, Internal, PayloadTooLarge,
            RateLimited, database_error, identity_error, response_examples,
        },
        fields::body_uuid,
        json::ApiJson,
    },
    audit::{self, Actor},
    db::{
        Database, TenantTx,
        entity::{device, device_enrolment, device_enrolment_code, outlet},
    },
    identity::{
        DevicePublicKey, EnrolmentTarget, Identity, issue_device_credentials,
        verify_enrolment_proof,
    },
};

// A typed code is 10 characters, 11 with the hyphen, and a few more for spaces.
const CODE_MAX: usize = 32;

/// Request body of `enrolDevice`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DeviceEnrol {
    /// The enrolment code, as typed. 1 to 32 characters. A code of another shape, or one that is wrong, expired, used or ended, answers `E-170002`.
    #[schema(min_length = 1, max_length = 32, examples("7K2M-9QXB4T"))]
    code: String,
    /// The EC P-256 public key of the till as an X.509 SubjectPublicKeyInfo in DER, in standard base64: 91 bytes, which are the fixed 26-byte prefix `3059301306072a8648ce3d020106082a8648ce3d030107034200` and the 65-byte uncompressed point `04`, X and Y. It is what Android `PublicKey.getEncoded()` returns. The point must lie on the curve.
    #[schema(
        min_length = 124,
        max_length = 124,
        examples(
            "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEJGRtSw3tEhQ9dKJ/wT5VPdlgnrx0qTfNHF9+j1cheoqL8FKQrthKs29kxEgA/O2ErtMwu6i19ur/4j8JuXjkWw=="
        )
    )]
    public_key: String,
    /// The id the till held before. A till that holds unsent operations always sends it, and needs a code made for that device. Required when the code was made for a device, and then it must be that device. With a code for a new device, the id of a device of the tenant that is not revoked answers `E-170002`, and any other id is ignored.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    device_id: Option<String>,
    /// A compact JWS of at most 1024 characters, signed with the new key. The header is `{"alg":"ES256","typ":"JWT"}` and nothing else, and the payload is `{"code": <the code as typed>, "iat": <seconds>}` and nothing else. The signature is ECDSA on P-256 with SHA-256 over `base64url(header)`, a dot and `base64url(payload)`, written as the 64 bytes `r` and `s` in base64url without padding.
    #[schema(
        max_length = 1024,
        examples(
            "eyJhbGciOiJFUzI1NiIsInR5cCI6IkpXVCJ9.eyJjb2RlIjoiN0syTS05UVhCNFQiLCJpYXQiOjE3OTcwNjg0MDB9.84RyyiNi_Khr7s2mN8POwzCrSWmTO3DIJ7hEX7i55pkOFJOwroUmxrViDBxPCsGLfbCgqIvJQAzs2WJxlC4SYA"
        )
    )]
    proof: String,
}

/// A device that was enrolled, with its credential.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DeviceEnrolment {
    #[schema(schema_with = device_schema)]
    device: Device,
    /// Name of the outlet, for the till screen. The rest of the outlet comes with the first pull.
    #[schema(min_length = 1, max_length = 100, examples("Kedai Pusat"))]
    outlet_name: String,
    /// The epoch of this enrolment: a UUID in text, which the till treats as opaque. It sends the value in every sync request and in `createdEpoch` of every operation it queues.
    #[schema(
        min_length = 1,
        max_length = 64,
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d40")
    )]
    device_epoch: String,
    #[schema(schema_with = tokens_schema)]
    tokens: DeviceTokens,
}

fn device_schema() -> Schema {
    object_result(
        Device::name(),
        "The device, with the letter it got.",
        device_example(),
    )
}

fn tokens_schema() -> Schema {
    object_result(
        DeviceTokens::name(),
        "The credential of the device. Shown once: the tokens are in no other response.",
        tokens_example(),
    )
}

success_body!(
    pub(in crate::api) DeviceEnrolmentBody,
    "Body of a successful response that returns an enrolled device.",
    DeviceEnrolment,
    object_result(
        DeviceEnrolment::name(),
        "The enrolled device and its credential.",
        json!({
            "device": device_example(),
            "outletName": "Kedai Pusat",
            "deviceEpoch": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d40",
            "tokens": tokens_example(),
        })
    )
);

response_examples!(
    EnrolDeviceInvalid,
    "The body is not valid JSON or does not match the schema (`E-100005`), the code is not a live code of this device (`E-170002`, which names `code`), or the key is not an EC P-256 key in the format of `publicKey` or the proof does not verify with it (`E-170003`, which names `publicKey`). The first check to fail is reported, in that order.",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidCode",
            "The code is wrong, expired, used or ended.",
            ApiError::InvalidEnrolmentCode
        ),
        (
            "invalidKey",
            "The key or the proof is refused.",
            ApiError::InvalidPublicKey
        ),
    ]
);

response_examples!(
    EnrolDeviceConflict,
    "All 26 device letters of the outlet are taken by devices that are not revoked (`E-170006`), or the outlet is archived (`E-180004`). The code is not spent.",
    [
        (
            "lettersUsed",
            "All 26 device letters of the outlet are in use.",
            ApiError::DeviceLettersUsed
        ),
        (
            "outletArchived",
            "The outlet is archived.",
            ApiError::OutletArchived
        ),
    ]
);

// The checks that run before the transaction, in the order of the contract. The code check is a
// call of its own, so a wrong secret is counted whatever follows.
struct Checked {
    target: EnrolmentTarget,
    key: DevicePublicKey,
    body_device: Option<Uuid>,
}

async fn check(identity: &Identity, body: &DeviceEnrol) -> Result<Checked, Response> {
    let body_device = body
        .device_id
        .as_deref()
        .map(|id| body_uuid(id, "deviceId"))
        .transpose()?;
    // A code that is too long to be one is looked up as the empty one: the same work, no match.
    let typed = if body.code.len() <= CODE_MAX {
        &body.code
    } else {
        ""
    };
    let target = identity
        .check_enrolment_code(typed)
        .await
        .map_err(identity_error)?
        .ok_or(ApiError::InvalidEnrolmentCode)?;
    // The code is right, so this is not a guess and it is not counted.
    if target.device_id.is_some_and(|id| body_device != Some(id)) {
        return Err(ApiError::InvalidEnrolmentCode.into());
    }
    let key = DevicePublicKey::parse(&body.public_key).ok_or(ApiError::InvalidPublicKey)?;
    if !verify_enrolment_proof(&body.proof, &key, &body.code) {
        return Err(ApiError::InvalidPublicKey.into());
    }
    Ok(Checked {
        target,
        key,
        body_device,
    })
}

#[utoipa::path(
    post,
    path = "/devices/enrol",
    operation_id = "enrolDevice",
    tag = crate::api::DEVICES_TAG,
    summary = "Enrol a till with an enrolment code",
    description = "Enrols the till that holds the code, in the outlet of the code, and returns its credential. It needs no sign-in: the code is the credential, and the tenant, the outlet and the device come from it, never from the body. The checks run in this order and the first failure answers: the shape of the body (`E-100005`), the code (`E-170002`), the key (`E-170003`), then the letter and the outlet. An unknown handle, a wrong secret, an expired, used or ended code, a code of the wrong shape and a code whose device was revoked after it was made all answer `E-170002` with the same text. Each wrong secret for a live code adds 1 to its count, and the fifth ends the code, whatever else the request carried. A code that names a device needs the same `deviceId` in the body, else `E-170002`, which is not counted. A code for a new device with the `deviceId` of a device of the tenant that is not revoked answers `E-170002` too, checked after the outlet and not counted, and stays usable, because that till needs a code made for its device. The proof is verified with `publicKey`, and a failure is `E-170003`. The code is spent only when the enrolment succeeds: `E-170003`, `E-170006` and `E-180004` leave it usable. Of two enrolments with one code at the same time, one succeeds. There is no replay: when the answer is lost, a repeat answers `E-170002` and the enrolment stays, so the manager makes a new code. For a till that enrols again, the code names the same `deviceId` and nobody revokes the till, because its unsent operations would be lost. For a new till, the manager revokes the unused one, which otherwise keeps the day close incomplete. A new device gets the first letter that no device ever had in the outlet, or, when all 26 were used, one that no device in use holds, the name `Till` and the letter, and a new epoch. A device that enrols again gets a new key and a new epoch in the outlet of the code, keeps its name and loses its old tokens at once. In the same outlet it keeps its letter. In another outlet it takes one as a new device does, and when it comes back to an outlet it gets the letter it had there, unless another device had that letter too. The history of its earlier enrolments is kept. The write is recorded as `device.enrol` or `device.reenrol`, by the device. A client address gets at most 20 requests an hour on this route, and the next ones answer 429 `E-100007`. A tenant in `read_only` can enrol.",
    request_body(
        content = DeviceEnrol,
        description = "The code, the public key of the till and the proof.",
        example = json!({
            "code": "7K2M-9QXB4T",
            "publicKey": "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEJGRtSw3tEhQ9dKJ/wT5VPdlgnrx0qTfNHF9+j1cheoqL8FKQrthKs29kxEgA/O2ErtMwu6i19ur/4j8JuXjkWw==",
            "proof": "eyJhbGciOiJFUzI1NiIsInR5cCI6IkpXVCJ9.eyJjb2RlIjoiN0syTS05UVhCNFQiLCJpYXQiOjE3OTcwNjg0MDB9.84RyyiNi_Khr7s2mN8POwzCrSWmTO3DIJ7hEX7i55pkOFJOwroUmxrViDBxPCsGLfbCgqIvJQAzs2WJxlC4SYA",
        }),
    ),
    responses(
        (status = CREATED, description = "The till is enrolled.", body = DeviceEnrolmentBody),
        (status = BAD_REQUEST, response = inline(EnrolDeviceInvalid)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = CONFLICT, response = inline(EnrolDeviceConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn enrol_device(
    State(database): State<Database>,
    State(identity): State<Identity>,
    body: Result<ApiJson<DeviceEnrol>, Response>,
) -> Result<(StatusCode, Json<DeviceEnrolmentBody>), Response> {
    let ApiJson(body) = body?;
    let Checked {
        target,
        key,
        body_device,
    } = check(&identity, &body).await?;
    let now = TimeDateTimeWithTimeZone::now_utc();

    let tx = TenantTx::begin(&database, target.tenant_id)
        .await
        .map_err(database_error)?;
    // `FOR SHARE` conflicts with the `FOR NO KEY UPDATE` of `archiveOutlet`, so a device cannot
    // slip into an outlet that is being archived.
    let outlet = outlet::Entity::find_by_id((tx.tenant_id(), target.outlet_id))
        .lock(LockType::Share)
        .one(&tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!(outlet_id = %target.outlet_id, "an enrolment code names no outlet");
            ApiError::Internal
        })?;
    if outlet.archived_at.is_some() {
        return Err(ApiError::OutletArchived.into());
    }
    // The device before the code, the order `createEnrolmentCode` takes them in.
    let earlier = match target.device_id {
        Some(id) => Some(
            device::Entity::find_by_id((tx.tenant_id(), id))
                .lock(LockType::NoKeyUpdate)
                .one(&tx)
                .await
                .map_err(database_error)?
                .filter(|row| row.revoked_at.is_none())
                .ok_or(ApiError::InvalidEnrolmentCode)?,
        ),
        None => {
            // The till of a live device may hold operations of its epoch, which only that device
            // can book.
            if let Some(id) = body_device
                && device::Entity::find_by_id((tx.tenant_id(), id))
                    .filter(device::Column::RevokedAt.is_null())
                    .one(&tx)
                    .await
                    .map_err(database_error)?
                    .is_some()
            {
                return Err(ApiError::InvalidEnrolmentCode.into());
            }
            None
        }
    };
    // The update waits for a concurrent enrolment with the same code and then finds it spent, so
    // exactly one of them succeeds. Everything below rolls the spend back when it fails.
    let spent = device_enrolment_code::Entity::update_many()
        .col_expr(device_enrolment_code::Column::UsedAt, Expr::value(now))
        .filter(device_enrolment_code::Column::Id.eq(target.code_id))
        .filter(device_enrolment_code::Column::UsedAt.is_null())
        .filter(device_enrolment_code::Column::EndedAt.is_null())
        .filter(device_enrolment_code::Column::ExpiresAt.gt(now))
        .filter(device_enrolment_code::Column::Attempts.lt(5))
        .exec(&tx)
        .await
        .map_err(database_error)?
        .rows_affected;
    if spent == 0 {
        return Err(ApiError::InvalidEnrolmentCode.into());
    }

    let (row, action, before) = match earlier {
        None => {
            let letter = letter::take(&tx, target.outlet_id, None).await?;
            let row = device::ActiveModel {
                tenant_id: Set(tx.tenant_id()),
                outlet_id: Set(target.outlet_id),
                name: Set(format!("Till {letter}")),
                public_key: Set(key.as_der().to_vec()),
                device_letter: Set(letter),
                ..Default::default()
            }
            .insert(&tx)
            .await
            .map_err(database_error)?;
            (row, "device.enrol", None)
        }
        Some(earlier) => {
            let letter = if earlier.outlet_id == target.outlet_id {
                earlier.device_letter.clone()
            } else {
                letter::take(&tx, target.outlet_id, Some(earlier.id)).await?
            };
            let row = device::Entity::update_many()
                .col_expr(device::Column::OutletId, Expr::value(target.outlet_id))
                .col_expr(device::Column::PublicKey, Expr::value(key.as_der().to_vec()))
                .col_expr(device::Column::Epoch, Expr::cust("uuidv7()"))
                .col_expr(device::Column::EnrolledAt, Expr::current_timestamp())
                .col_expr(device::Column::LastContactAt, Expr::current_timestamp())
                .col_expr(device::Column::DeviceLetter, Expr::value(letter))
                .filter(device::Column::Id.eq(earlier.id))
                .exec_with_returning(&tx)
                .await
                .map_err(database_error)?
                .into_iter()
                .next()
                .ok_or_else(|| {
                    tracing::error!(device_id = %earlier.id, "a device that was locked is not there after its update");
                    ApiError::Internal
                })?;
            let before = json!({
                "outletId": earlier.outlet_id.to_string(),
                "deviceLetter": earlier.device_letter,
            });
            (row, "device.reenrol", Some(before))
        }
    };

    device_enrolment::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        device_id: Set(row.id),
        epoch: Set(row.epoch),
        outlet_id: Set(target.outlet_id),
        public_key: Set(row.public_key.clone()),
        ..Default::default()
    }
    .insert(&tx)
    .await
    .map_err(database_error)?;
    let tokens = issue_device_credentials(&tx, row.id, row.epoch)
        .await
        .map_err(identity_error)?;
    audit::record(
        &tx,
        Actor::Device(row.id),
        action,
        "device",
        row.id,
        before,
        Some(json!({
            "outletId": target.outlet_id.to_string(),
            "deviceLetter": row.device_letter,
        })),
    )
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;

    let epoch = row.epoch;
    let result = DeviceEnrolment {
        device: Device::new(row, now),
        outlet_name: outlet.name,
        device_epoch: epoch.to_string(),
        tokens: tokens.into(),
    };
    Ok((
        StatusCode::CREATED,
        Json(DeviceEnrolmentBody::new(result, Meta::default())),
    ))
}
