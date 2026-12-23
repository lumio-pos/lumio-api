// The set-up of a member of the Lumio staff (`docs/contract/platform.md`, "Set-up link"). The token of
// the link is the credential of both calls.

use std::net::SocketAddr;

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::HeaderMap,
};
use sea_orm::prelude::TimeDateTimeWithTimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    ToSchema,
    openapi::{ObjectBuilder, Schema, Type, schema::ArrayBuilder},
};

use crate::{
    api::{
        client_key::client_key,
        envelope::{Meta, object_result, success_body},
        error::{
            ApiError, CrossSiteRequest, DatabaseUnavailable, Internal, PayloadTooLarge,
            RateLimited, RateLimitedOrBusy, database_error, identity_error, response_examples,
        },
        json::ApiJson,
        subscription::utc_text,
    },
    identity::{Identity, IdentityError, Password, SetupToken},
    platform::{
        Console,
        audit::{self, Actor},
        recovery::RecoveryCode,
        setup_link::{self, NewAccess, SetupLinkError},
        totp::{TotpCode, step_at},
    },
};

const RECOVERY_CODES: usize = 10;

/// Request body of `startPlatformSetup`.
#[derive(Deserialize, ToSchema)]
pub(super) struct PlatformSetupStart {
    /// The token of the set-up link: 64 lowercase hex characters.
    #[schema(
        pattern = "^[0-9a-f]{64}$",
        examples("3f9a1c5e7b2d40869e1a7c3b5d8f02a46c9e1b7d3a5f80c2e4b6d9a1c3e5f708")
    )]
    token: String,
}

/// What the page of a set-up link shows.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformSetup {
    /// The name of the staff member, as the Owner entered it.
    #[schema(min_length = 1, max_length = 100, examples("Rina"))]
    name: String,
    /// The email to sign in with, lowercase.
    #[schema(examples("rina@example.com"))]
    email: String,
    /// The secret of the second factor in Base32, for the authenticator app. Each call of `startPlatformSetup` makes a new one.
    #[schema(
        min_length = 32,
        max_length = 32,
        pattern = "^[A-Z2-7]{32}$",
        examples("MGOK2N4KSUI5SV7OIODDF64ZAHZ32B6L")
    )]
    secret: String,
    /// When the link ends.
    #[schema(format = DateTime, examples("2026-12-25T03:00:00.000Z"))]
    expires_at: String,
}

success_body!(
    pub(super) PlatformSetupBody,
    "Body of a successful response that returns what the page of a set-up link shows.",
    PlatformSetup,
    object_result(
        PlatformSetup::name(),
        "The person of the link and the secret for the authenticator app.",
        json!({
            "name": "Rina",
            "email": "rina@example.com",
            "secret": "MGOK2N4KSUI5SV7OIODDF64ZAHZ32B6L",
            "expiresAt": "2026-12-25T03:00:00.000Z",
        })
    )
);

#[utoipa::path(
    post,
    path = "/platform/auth/setup/start",
    operation_id = "startPlatformSetup",
    tag = crate::api::PLATFORM_TAG,
    summary = "Open a set-up link",
    description = "Returns the person of the link and a new secret for the authenticator app. The token is the credential, so the route needs no session, and it comes in the body, so it is in no URL and no log. Every call makes a new secret, and the one before it is worth nothing. So only the page that was opened last can finish, and after a reload the person scans again. Nothing else changes, and nothing is recorded. A token that is malformed, unknown, used, replaced or past its 24 hours answers `E-700002`. It shares the budget of 20 requests in 10 minutes per client address with `createPlatformSession` and `completePlatformSetup`, and over it answers 429 `E-100007`.",
    request_body(
        content = PlatformSetupStart,
        description = "The token of the link.",
        example = json!({
            "token": "3f9a1c5e7b2d40869e1a7c3b5d8f02a46c9e1b7d3a5f80c2e4b6d9a1c3e5f708",
        }),
    ),
    responses(
        (status = OK, description = "The link can be used, and the secret is new.", body = PlatformSetupBody),
        (status = BAD_REQUEST, response = inline(StartSetupInvalid)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn start_platform_setup(
    console: Console,
    ApiJson(body): ApiJson<PlatformSetupStart>,
) -> Result<Json<PlatformSetupBody>, ApiError> {
    let token = SetupToken::parse(&body.token).ok_or(ApiError::InvalidSetupLink)?;
    let tx = console.database.begin().await.map_err(database_error)?;
    let started = setup_link::start(&tx, &token)
        .await
        .map_err(setup_link_error)?
        .ok_or(ApiError::InvalidSetupLink)?;
    tx.commit().await.map_err(database_error)?;
    let secret = console
        .key
        .totp_secret(started.staff_id, &started.totp_seed);
    Ok(Json(PlatformSetupBody::new(
        PlatformSetup {
            name: started.name,
            email: started.email,
            secret: secret.base32(),
            expires_at: utc_text(started.expires_at),
        },
        Meta::default(),
    )))
}

fn setup_link_error(error: SetupLinkError) -> ApiError {
    identity_error(match error {
        SetupLinkError::Random(error) => IdentityError::Random(error),
        SetupLinkError::Database(error) => IdentityError::Database(error),
    })
}

response_examples!(
    StartSetupInvalid,
    "The body is not valid JSON or does not match the schema (`E-100005`), or the set-up link is malformed, unknown, used, replaced or past its 24 hours (`E-700002`).",
    [
        (
            "invalidSetupLink",
            "The link cannot be used.",
            ApiError::InvalidSetupLink
        ),
        (
            "invalidBody",
            "The body does not match the schema.",
            ApiError::InvalidBody
        ),
    ]
);

/// Request body of `completePlatformSetup`.
#[derive(Deserialize, ToSchema)]
pub(super) struct PlatformSetupComplete {
    /// The token of the set-up link: 64 lowercase hex characters.
    #[schema(
        pattern = "^[0-9a-f]{64}$",
        examples("3f9a1c5e7b2d40869e1a7c3b5d8f02a46c9e1b7d3a5f80c2e4b6d9a1c3e5f708")
    )]
    token: String,
    /// The password to sign in with from now on.
    #[schema(format = Password, min_length = 8, max_length = 128, examples("teh-manis-sore"))]
    password: String,
    /// The 6 digits that the authenticator app shows for the latest `secret` of this link. Spaces do not matter.
    #[schema(examples("482913"))]
    code: String,
}

/// The recovery codes of a finished set-up.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformSetupResult {
    #[schema(schema_with = recovery_codes)]
    recovery_codes: Vec<String>,
}

fn recovery_codes_example() -> Value {
    json!([
        "K3M9X-2QRTB",
        "7W0PD-V5HN8",
        "RB64T-JCS1Y",
        "2ZQFE-9MKA7",
        "HX8VN-03WGD",
        "5TYJC-P6R4B",
        "QN1KS-8EZ2M",
        "DG7HA-XV0F9",
        "4CWPT-B3YQ5",
        "M6RSJ-1NK8H",
    ])
}

fn recovery_codes() -> Schema {
    ArrayBuilder::new()
        .items(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .pattern(Some("^[0-9A-HJKMNP-TV-Z]{5}-[0-9A-HJKMNP-TV-Z]{5}$"))
                .description(Some("One recovery code."))
                .examples(["K3M9X-2QRTB"]),
        )
        .min_items(Some(RECOVERY_CODES))
        .max_items(Some(RECOVERY_CODES))
        .description(Some(
            "Ten codes that each stand in for the authenticator app once. They are shown here and never again, because only their hashes are stored.",
        ))
        .examples([recovery_codes_example()])
        .into()
}

success_body!(
    pub(super) PlatformSetupResultBody,
    "Body of a successful response that returns the recovery codes of a finished set-up.",
    PlatformSetupResult,
    object_result(
        PlatformSetupResult::name(),
        "The recovery codes, for the person to keep.",
        json!({"recoveryCodes": recovery_codes_example()})
    )
);

#[utoipa::path(
    post,
    path = "/platform/auth/setup",
    operation_id = "completePlatformSetup",
    tag = crate::api::PLATFORM_TAG,
    summary = "Finish a set-up with a password and a first code",
    description = "Stores the password, the second factor and ten new recovery codes together and uses the link up. The token is the credential, so the route needs no session, and it signs nobody in: the person calls `createPlatformSession`. The token is checked first, then the length of the password, then the code. A wrong code leaves the link as it is, so the person tries again. A code of the secret of an earlier `startPlatformSetup` is a wrong one. The accepted code counts as used, so the first sign-in needs the next one. A repeat after a success answers `E-700002`. When the first answer was lost, the person can sign in but never saw the recovery codes, and an Owner sends a new link. The set-up is recorded as `staff.set_up`. When too many passwords are being hashed, it answers 429 `E-110009` and the link stays valid. It shares the budget of 20 requests in 10 minutes per client address with `createPlatformSession` and `startPlatformSetup`, and over it answers 429 `E-100007`.",
    request_body(
        content = PlatformSetupComplete,
        description = "The token of the link, the new password and a code of the authenticator app.",
        example = json!({
            "token": "3f9a1c5e7b2d40869e1a7c3b5d8f02a46c9e1b7d3a5f80c2e4b6d9a1c3e5f708",
            "password": "teh-manis-sore",
            "code": "482913",
        }),
    ),
    responses(
        (status = OK, description = "The set-up is finished, and the person can sign in.", body = PlatformSetupResultBody),
        (status = BAD_REQUEST, response = inline(CompleteSetupInvalid)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimitedOrBusy),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn complete_platform_setup(
    State(identity): State<Identity>,
    console: Console,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PlatformSetupComplete>,
) -> Result<Json<PlatformSetupResultBody>, ApiError> {
    let token = SetupToken::parse(&body.token).ok_or(ApiError::InvalidSetupLink)?;
    let tx = console.database.begin().await.map_err(database_error)?;
    let link = setup_link::find_live(&tx, &token)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::InvalidSetupLink)?;
    // The one connection of the platform is not held while the password is hashed.
    tx.commit().await.map_err(database_error)?;

    let password = Password::parse(body.password).ok_or(ApiError::InvalidPassword)?;
    let now = step_at(TimeDateTimeWithTimeZone::now_utc().unix_timestamp());
    let secret = console.key.totp_secret(link.staff_id, &link.totp_seed);
    let totp_step = TotpCode::parse(&body.code)
        .and_then(|code| secret.matching_step(&code, now, None))
        .ok_or(ApiError::InvalidSetupCode)?;
    let password_hash = identity
        .hash_password(password)
        .await
        .map_err(identity_error)?;
    let recovery_codes = (0..RECOVERY_CODES)
        .map(|_| RecoveryCode::generate())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| identity_error(error.into()))?;

    let staff_id = link.staff_id;
    let access = NewAccess {
        password_hash,
        totp_step,
        recovery_hashes: recovery_codes
            .iter()
            .map(|code| console.key.recovery_hash(staff_id, code))
            .collect(),
    };
    let tx = console.database.begin().await.map_err(database_error)?;
    let name = setup_link::finish(&tx, &token, link, access)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::InvalidSetupLink)?;
    audit::record(
        &tx,
        Actor {
            name: &name,
            staff_id: Some(staff_id),
        },
        "staff.set_up",
        Some(json!({"clientAddress": client_key(peer.ip(), &headers)})),
    )
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(PlatformSetupResultBody::new(
        PlatformSetupResult {
            recovery_codes: recovery_codes.iter().map(RecoveryCode::shown).collect(),
        },
        Meta::default(),
    )))
}

response_examples!(
    CompleteSetupInvalid,
    "The body is not valid JSON or does not match the schema (`E-100005`), the set-up link is malformed, unknown, used, replaced or past its 24 hours (`E-700002`), `password` is not 8 to 128 characters (`E-110002`), or the code does not belong to the latest secret of the link or its 30 seconds are over (`E-700003`). The first field to fail is reported.",
    [
        (
            "invalidSetupLink",
            "The link cannot be used.",
            ApiError::InvalidSetupLink
        ),
        (
            "invalidPassword",
            "The password is too short or too long.",
            ApiError::InvalidPassword
        ),
        (
            "invalidSetupCode",
            "The code is not of the latest secret.",
            ApiError::InvalidSetupCode
        ),
        (
            "invalidBody",
            "The body does not match the schema.",
            ApiError::InvalidBody
        ),
    ]
);
