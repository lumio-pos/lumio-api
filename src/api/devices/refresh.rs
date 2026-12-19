// `refreshDeviceToken` (`docs/contract/devices.md`, "refreshDeviceToken"). The refresh token and a
// proof signed with the key of the device are the credential. The proof is checked before the
// token is touched, so an attacker holding a stolen token and no key cannot spend it, cannot revoke
// the family of the device and cannot make a reuse look real.

use axum::{Json, extract::State, response::Response};
use serde::Deserialize;
use utoipa::ToSchema;

use super::{DeviceTokens, tokens_example};
use crate::{
    api::{
        envelope::{Meta, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, PayloadTooLarge, RateLimited, identity_error,
            response_examples, response_type,
        },
        fields::body_uuid,
        json::ApiJson,
    },
    identity::{DeviceRefresh, DeviceRefreshToken, Identity, verify_refresh_proof},
};

const PROOF_MAX: usize = 1024;

/// Request body of `refreshDeviceToken`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DeviceTokenRefresh {
    /// The device the refresh token was issued to.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    device_id: String,
    /// The refresh token that `enrolDevice` or the last refresh gave.
    #[schema(
        pattern = "^[0-9a-f]{64}$",
        examples("a1c3e5f70b2d4a6c8e0f1a3b5d7c9e2f4a6b8d0c1e3f5a799d1f3a5c7e2b4086")
    )]
    refresh_token: String,
    /// A compact JWS of at most 1024 characters, signed with the key of the device. The header is `{"alg":"ES256","typ":"JWT"}` and nothing else, and the payload is `{"deviceId": <deviceId>, "refreshTokenId": <the refreshTokenId of the same tokens as refreshToken>, "iat": <seconds>}` and nothing else. The signature has the format of `enrolDevice`.
    #[schema(
        max_length = 1024,
        examples(
            "eyJhbGciOiJFUzI1NiIsInR5cCI6IkpXVCJ9.eyJkZXZpY2VJZCI6IjAxOTZhM2YwLTdiM2MtN2QyZS05YzFhLTVlNGY2YTdiOGQxMCIsInJlZnJlc2hUb2tlbklkIjoiMDE5NmEzZjAtN2IzYy03ZDJlLTljMWEtNWU0ZjZhN2I4ZDIwIiwiaWF0IjoxNzk3MDY4NDAwfQ.c2lnbmF0dXJl"
        )
    )]
    proof: String,
}

success_body!(
    pub(in crate::api) DeviceTokensBody,
    "Body of a successful response that returns the tokens of a device.",
    DeviceTokens,
    object_result(
        DeviceTokens::name(),
        "The new tokens.",
        tokens_example()
    )
);

response_examples!(
    RefreshDeviceInvalid,
    "The body is not valid JSON or does not match the schema (`E-100005`).",
    [("invalidBody", "The body is refused.", ApiError::InvalidBody)]
);

response_type!(
    DeviceProofRefused,
    ApiError::InvalidDeviceProof,
    "The refresh token is malformed, unknown, expired, reused or of another device, or the proof does not verify with the key of the device. The causes are not told apart. A reuse with a valid proof has revoked the whole family. A proof that fails changes nothing."
);

response_type!(
    DeviceRevokedOnRefresh,
    ApiError::DeviceRevoked,
    "The device is revoked and its push window is over: the 7 days after the revoke have passed or its queue is drained. It cannot refresh any more."
);

#[utoipa::path(
    post,
    path = "/devices/refresh",
    operation_id = "refreshDeviceToken",
    tag = crate::api::DEVICES_TAG,
    summary = "Swap a refresh token for a new pair of device tokens",
    description = "The refresh token in the body and a proof signed with the key of the device are the credential, and no cookie or bearer token is sent. A refresh token works once: it returns a new pair of the same family and ends every access token the family had before. A second use within 60 seconds returns one more pair, once only, so a response lost on the way does not end the session. A third use, or a use after the 60 seconds, is a reuse: it revokes the family, answers `E-170004` and the revocation is kept. The proof is checked first, and a refresh token that is unknown or of another device, or a proof that does not verify, answers `E-170004` and changes nothing. A reuse is only seen after a valid proof, so a stolen token without the key cannot end the session of its device. The device of a refresh token must be the `deviceId` of the body. A revoked device refreshes with tokens that are good for `pushOperations` only, until its queue is drained or 7 days after the revoke. After that it gets 403 `E-170005`. A client address gets at most 300 requests in 10 minutes on this route, and the next ones answer 429 `E-100007`. A tenant in `read_only` can refresh.",
    request_body(
        content = DeviceTokenRefresh,
        description = "The device, its refresh token and the proof.",
        example = json!({
            "deviceId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10",
            "refreshToken": "a1c3e5f70b2d4a6c8e0f1a3b5d7c9e2f4a6b8d0c1e3f5a799d1f3a5c7e2b4086",
            "proof": include_str!("../../../tests/fixtures/device_keys/device_a.refresh_proof.txt").trim_end(),
        }),
    ),
    responses(
        (status = OK, description = "The new pair of tokens.", body = DeviceTokensBody),
        (status = BAD_REQUEST, response = inline(RefreshDeviceInvalid)),
        (status = UNAUTHORIZED, response = inline(DeviceProofRefused)),
        (status = FORBIDDEN, response = inline(DeviceRevokedOnRefresh)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn refresh_device_token(
    State(identity): State<Identity>,
    body: Result<ApiJson<DeviceTokenRefresh>, Response>,
) -> Result<Json<DeviceTokensBody>, Response> {
    let ApiJson(body) = body?;
    let device_id = body_uuid(&body.device_id, "deviceId")?;
    let token =
        DeviceRefreshToken::parse(&body.refresh_token).ok_or(ApiError::InvalidDeviceProof)?;
    let known = identity
        .find_device_refresh(&token)
        .await
        .map_err(identity_error)?
        .filter(|known| known.device_id == device_id)
        .ok_or(ApiError::InvalidDeviceProof)?;
    if body.proof.len() > PROOF_MAX
        || !verify_refresh_proof(
            &body.proof,
            &known.public_key,
            device_id,
            known.refresh_token_id,
        )
    {
        return Err(ApiError::InvalidDeviceProof.into());
    }
    match identity
        .refresh_device(&token, device_id)
        .await
        .map_err(identity_error)?
    {
        DeviceRefresh::Refreshed(tokens) => {
            Ok(Json(DeviceTokensBody::new(tokens.into(), Meta::default())))
        }
        DeviceRefresh::Refused => Err(ApiError::InvalidDeviceProof.into()),
        DeviceRefresh::Revoked => Err(ApiError::DeviceRevoked.into()),
    }
}
