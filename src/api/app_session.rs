use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use utoipa::{
    ToSchema,
    openapi::{Ref, Schema, Type, schema::AllOfBuilder},
};

use super::{
    auth::{InvalidSignInRequest, SignInRefused},
    envelope::{Meta, meta, no_errors, success_true},
    error::{
        ApiError, CrossSiteRequest, DatabaseUnavailable, ErrorDetail, Internal, PayloadTooLarge,
        RateLimited, RateLimitedOrBusy, identity_error, response_type,
    },
    json::ApiJson,
};
use crate::identity::{self, AppRefreshToken, Email, Identity, Password};

/// Request body of `createAppSession`.
#[derive(Deserialize, ToSchema)]
pub(super) struct AppSessionCreate {
    /// The address of the account. The server trims it and makes it lowercase.
    #[schema(examples("siti@warungsiti.example"))]
    email: String,
    /// The password of the account.
    #[schema(format = Password, examples("kopi-tubruk-pagi"))]
    password: String,
}

/// Request body of `refreshAppSession`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct AppSessionRefresh {
    /// The refresh token the last sign-in or refresh gave.
    #[schema(
        pattern = "^[0-9a-f]{64}$",
        examples("9d1f3a5c7e2b4086a1c3e5f70b2d4a6c8e0f1a3b5d7c9e2f4a6b8d0c1e3f5a79")
    )]
    refresh_token: String,
}

/// The tokens of the owner app.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct AppTokens {
    /// Sent as the bearer token in the `Authorization` header.
    #[schema(
        min_length = 64,
        max_length = 64,
        pattern = "^[0-9a-f]{64}$",
        examples("4b7e1a9c3d5f2086e1a3c5d7f9b2e4a60c8d1f3a5b7e9c2d4f6a8b0c1e3d5f72")
    )]
    access_token: String,
    /// When the access token ends: 15 minutes after it was issued.
    #[schema(format = DateTime, examples("2026-12-19T09:15:00.000Z"))]
    access_expires_at: String,
    /// Sent to `refreshAppSession`. It works once, and a pair issued from it comes with a new one.
    #[schema(
        min_length = 64,
        max_length = 64,
        pattern = "^[0-9a-f]{64}$",
        examples("9d1f3a5c7e2b4086a1c3e5f70b2d4a6c8e0f1a3b5d7c9e2f4a6b8d0c1e3f5a79")
    )]
    refresh_token: String,
    /// When the refresh token ends: 30 days after it was issued, and never more than 90 days after the sign-in of its family.
    #[schema(format = DateTime, examples("2027-01-18T09:00:00.000Z"))]
    refresh_expires_at: String,
}

/// Body of a successful response that returns the tokens of the owner app.
#[derive(Serialize, ToSchema)]
pub(super) struct AppTokensBody {
    #[schema(schema_with = success_true)]
    success: bool,
    /// Explanation in English for developers. Not meant to be shown to end users.
    #[schema(min_length = 1, examples("OK."))]
    message: &'static str,
    #[schema(schema_with = meta)]
    meta: Meta,
    #[schema(schema_with = no_errors)]
    errors: [ErrorDetail; 0],
    #[schema(schema_with = result)]
    result: AppTokens,
}

impl From<identity::AppTokens> for AppTokensBody {
    fn from(tokens: identity::AppTokens) -> Self {
        Self {
            success: true,
            message: "OK.",
            meta: Meta::default(),
            errors: [],
            result: AppTokens {
                access_token: tokens.access_token.as_str().to_owned(),
                access_expires_at: tokens.access_expires_at,
                refresh_token: tokens.refresh_token.as_str().to_owned(),
                refresh_expires_at: tokens.refresh_expires_at,
            },
        }
    }
}

fn result() -> Schema {
    AllOfBuilder::new()
        .item(Ref::from_schema_name(AppTokens::name()))
        .schema_type(Type::Object)
        .description(Some("The new tokens."))
        .examples([serde_json::json!({
            "accessToken": "4b7e1a9c3d5f2086e1a3c5d7f9b2e4a60c8d1f3a5b7e9c2d4f6a8b0c1e3d5f72",
            "accessExpiresAt": "2026-12-19T09:15:00.000Z",
            "refreshToken": "9d1f3a5c7e2b4086a1c3e5f70b2d4a6c8e0f1a3b5d7c9e2f4a6b8d0c1e3f5a79",
            "refreshExpiresAt": "2027-01-18T09:00:00.000Z",
        })])
        .into()
}

#[utoipa::path(
    post,
    path = "/auth/app/sign-in",
    operation_id = "createAppSession",
    tag = super::AUTH_TAG,
    summary = "Sign in to the owner app",
    description = "Checks the email and password as `createSession` does and starts a token family: an access token that lives 15 minutes and a refresh token that lives 30 days. Both are 64 lowercase hex characters, and the server keeps only their hashes. The answer is the same `E-110005` for a wrong email, a wrong password, a locked account and a deactivated staff profile, and a wrong password counts toward the same lock of five tries as `createSession`. It needs no permission beyond an active staff profile. It shares the budget of 60 requests in 10 minutes per client address with `createSession`, and over it answers 429 `E-100007`. A tenant in `read_only` can sign in.",
    request_body(
        content = AppSessionCreate,
        description = "The email and the password.",
        example = json!({"email": "siti@warungsiti.example", "password": "kopi-tubruk-pagi"}),
    ),
    responses(
        (status = OK, description = "The family is started.", body = AppTokensBody),
        (status = BAD_REQUEST, response = inline(InvalidSignInRequest)),
        (status = UNAUTHORIZED, response = inline(SignInRefused)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimitedOrBusy),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_app_session(
    State(identity): State<Identity>,
    ApiJson(body): ApiJson<AppSessionCreate>,
) -> Result<Json<AppTokensBody>, ApiError> {
    // An address or a password that cannot be valid cannot match an account, so it is refused like
    // a wrong one, without the cost of a check.
    let (Some(email), Some(password)) = (Email::parse(&body.email), Password::parse(body.password))
    else {
        return Err(ApiError::WrongCredentials);
    };
    let tokens = identity
        .sign_in_app(&email, password)
        .await
        .map_err(identity_error)?
        .ok_or(ApiError::WrongCredentials)?;
    Ok(Json(AppTokensBody::from(tokens)))
}

#[utoipa::path(
    post,
    path = "/auth/refresh-token",
    operation_id = "refreshAppSession",
    tag = super::AUTH_TAG,
    summary = "Swap a refresh token for a new pair of tokens",
    description = "The refresh token in the body is the credential. A refresh token works once: it returns a new pair of the same family and ends every access token the family had before. A second use of the same refresh token within 60 seconds of the first returns one more pair, once only, so a response lost on the way does not end the session. The pair issued then does not start a new grace for the old token. It spends the pair of the first use, so a later use of that refresh token is a reuse. Send one refresh at a time. A third use, or a use after the 60 seconds, is a reuse: it revokes every token of the family, access tokens included, answers `E-110012` and the revocation is kept. An unknown, malformed or expired refresh token, and one whose staff profile is gone, answers `E-110012` too. A client address gets at most 300 requests in 10 minutes on this route, and the next ones answer 429 `E-100007`.",
    request_body(
        content = AppSessionRefresh,
        description = "The refresh token.",
        example = json!({"refreshToken": "9d1f3a5c7e2b4086a1c3e5f70b2d4a6c8e0f1a3b5d7c9e2f4a6b8d0c1e3f5a79"}),
    ),
    responses(
        (status = OK, description = "The new pair of tokens.", body = AppTokensBody),
        (status = BAD_REQUEST, response = inline(InvalidRefreshRequest)),
        (status = UNAUTHORIZED, response = inline(RefreshTokenRefused)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn refresh_app_session(
    State(identity): State<Identity>,
    ApiJson(body): ApiJson<AppSessionRefresh>,
) -> Result<Json<AppTokensBody>, ApiError> {
    let token = AppRefreshToken::parse(&body.refresh_token).ok_or(ApiError::InvalidRefreshToken)?;
    let tokens = identity
        .refresh_app_session(&token)
        .await
        .map_err(identity_error)?;
    Ok(Json(AppTokensBody::from(tokens)))
}

response_type!(
    InvalidRefreshRequest,
    ApiError::InvalidBody,
    "The body is not valid JSON or does not match the schema (`E-100005`)."
);

response_type!(
    RefreshTokenRefused,
    ApiError::InvalidRefreshToken,
    "The refresh token is malformed, unknown, expired or reused, or its staff profile is gone. A reuse has revoked the whole family. The causes are not told apart."
);
