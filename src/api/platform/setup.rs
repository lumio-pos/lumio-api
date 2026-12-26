// The set-up of a member of the Lumio staff (`docs/contract/platform.md`, "Set-up link"). The token of
// the link is the credential of both calls.

use std::net::SocketAddr;

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::HeaderMap,
    response::IntoResponse,
};
use sea_orm::prelude::TimeDateTimeWithTimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    ToSchema,
    openapi::{ObjectBuilder, Schema, Type, schema::ArrayBuilder},
};

use super::ConsoleMissing;
use crate::{
    api::{
        client_key::client_key,
        cookie,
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
    description = "Returns the person of the link and a new secret for the authenticator app. The token is the credential, so the route needs no session, and it comes in the body, so it is in no URL and no log. Every call makes a new secret, and the one before it is worth nothing. So only the page that was opened last can finish, and after a reload the person scans again. Nothing else changes, and nothing is recorded. A token that is malformed, unknown, used, replaced or past its 24 hours answers `E-700002`. The public operations of the console share a budget of 60 requests in 10 minutes per client address, and over it answer 429 `E-100007`.",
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
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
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
    /// The password for `createPlatformSession`. Without one the person signs in with a code by email and the authenticator app. Null counts as absent.
    #[schema(format = Password, min_length = 8, max_length = 128, examples("teh-manis-sore"))]
    password: Option<String>,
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
    summary = "Finish a set-up with a first code of the authenticator app",
    description = "Stores the second factor, ten new recovery codes and the password, when there is one, together, uses the link up and starts a session. The token is the credential, so the route needs no session. The session cookie `__Host-lumio_console` comes in `Set-Cookie`, and `getPlatformSession` returns the session with its `csrfToken`. The token is checked first, then the length of the password, then the code. A wrong code answers `E-700003` and leaves the link as it is, so the person tries again. A code of the secret of an earlier `startPlatformSetup` is a wrong one. The accepted code counts as used, so a sign-in right after it needs the next one. A repeat after a success answers `E-700002`. When the first answer was lost, the person can sign in but never saw the recovery codes, and an Owner sends a new link. The set-up is recorded as `staff.set_up`, which stands for the sign-in too. When too many passwords are being hashed, it answers 429 `E-110009` and the link stays valid. The public operations of the console share a budget of 60 requests in 10 minutes per client address, and over it answer 429 `E-100007`.",
    request_body(
        content = PlatformSetupComplete,
        description = "The token of the link, a code of the authenticator app and, for a person who signs in with one, a password.",
        example = json!({
            "token": "3f9a1c5e7b2d40869e1a7c3b5d8f02a46c9e1b7d3a5f80c2e4b6d9a1c3e5f708",
            "password": "teh-manis-sore",
            "code": "482913",
        }),
    ),
    responses(
        (
            status = OK,
            description = "The set-up is finished, and the person is signed in.",
            body = PlatformSetupResultBody,
            headers(("set-cookie" = String, description = "Sent twice: the session cookie `__Host-lumio_console=<token>; Path=/; Max-Age=28800; Secure; HttpOnly; SameSite=Strict`, whose token is 64 lowercase hex characters, and the cookie of a sign-in under way, cleared: `__Host-lumio_console_sign_in=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict`.")),
        ),
        (status = BAD_REQUEST, response = inline(CompleteSetupInvalid)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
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
) -> Result<impl IntoResponse, ApiError> {
    let token = SetupToken::parse(&body.token).ok_or(ApiError::InvalidSetupLink)?;
    let tx = console.database.begin().await.map_err(database_error)?;
    let link = setup_link::find_live(&tx, &token)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::InvalidSetupLink)?;
    // The one connection of the platform is not held while the password is hashed.
    tx.commit().await.map_err(database_error)?;

    let password = body
        .password
        .map(|password| Password::parse(password).ok_or(ApiError::InvalidPassword))
        .transpose()?;
    let now = step_at(TimeDateTimeWithTimeZone::now_utc().unix_timestamp());
    let secret = console.key.totp_secret(link.staff_id, &link.totp_seed);
    let totp_step = TotpCode::parse(&body.code)
        .and_then(|code| secret.matching_step(&code, now, None))
        .ok_or(ApiError::InvalidSetupCode)?;
    let password_hash = match password {
        Some(password) => Some(
            identity
                .hash_password(password)
                .await
                .map_err(identity_error)?,
        ),
        None => None,
    };
    let recovery_codes = (0..RECOVERY_CODES)
        .map(|_| RecoveryCode::generate())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| identity_error(error.into()))?;

    let access = NewAccess {
        password_hash,
        totp_step,
        recovery_hashes: recovery_codes
            .iter()
            .map(|code| console.key.recovery_hash(link.staff_id, code))
            .collect(),
    };
    let client_address = client_key(peer.ip(), &headers);
    let tx = console.database.begin().await.map_err(database_error)?;
    let session = setup_link::finish(&tx, &token, link, access, client_address)
        .await
        .map_err(identity_error)?
        .ok_or(ApiError::InvalidSetupLink)?;
    tx.commit().await.map_err(database_error)?;
    let result = PlatformSetupResult {
        recovery_codes: recovery_codes.iter().map(RecoveryCode::shown).collect(),
    };
    Ok((
        cookie::start_console_session(&session)?,
        Json(PlatformSetupResultBody::new(result, Meta::default())),
    ))
}

response_examples!(
    CompleteSetupInvalid,
    "The body is not valid JSON or does not match the schema (`E-100005`), the set-up link is malformed, unknown, used, replaced or past its 24 hours (`E-700002`), `password` is there and is not 8 to 128 characters (`E-110002`), or the code does not belong to the latest secret of the link or its 30 seconds are over (`E-700003`). The first field to fail is reported.",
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
