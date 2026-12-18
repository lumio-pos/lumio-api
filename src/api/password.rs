use axum::{Json, extract::State};
use serde::Deserialize;
use utoipa::{
    ToResponse, ToSchema,
    openapi::{RefOr, Response},
};

use super::{
    envelope::EmptySuccessBody,
    error::{
        ApiError, CrossSiteRequest, DatabaseUnavailable, FieldError, NotSignedIn, PayloadTooLarge,
        error_response, identity_error,
    },
    json::ApiJson,
    principal::Principal,
};
use crate::{
    identity::{Email, Identity, Password, ResetToken},
    mail::{Mailer, Message},
};

/// Request body of `requestPasswordReset`.
#[derive(Deserialize, ToSchema)]
pub(super) struct PasswordResetRequest {
    /// The address of the account. The server trims it and makes it lowercase. ASCII only.
    #[schema(min_length = 3, max_length = 254, examples("siti@warungsiti.example"))]
    email: String,
}

/// Request body of `confirmPasswordReset`.
#[derive(Deserialize, ToSchema)]
pub(super) struct PasswordResetConfirm {
    /// The token of the reset link: 64 lowercase hex characters.
    #[schema(
        pattern = "^[0-9a-f]{64}$",
        examples("3f9a1c5e7b2d40869e1a7c3b5d8f02a46c9e1b7d3a5f80c2e4b6d9a1c3e5f708")
    )]
    token: String,
    /// The new password of the account.
    #[schema(format = Password, min_length = 8, max_length = 128, examples("teh-manis-sore"))]
    password: String,
}

/// Request body of `changePassword`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PasswordChange {
    /// The password the account has now.
    #[schema(format = Password, min_length = 8, max_length = 128, examples("kopi-tubruk-pagi"))]
    current_password: String,
    /// The password to set.
    #[schema(format = Password, min_length = 8, max_length = 128, examples("teh-manis-sore"))]
    new_password: String,
}

#[utoipa::path(
    post,
    path = "/auth/request-password-reset",
    operation_id = "requestPasswordReset",
    tag = super::AUTH_TAG,
    summary = "Ask for a password reset link by email",
    description = "When the address has an account, stores a single-use token that lives 30 minutes, drops the unused tokens of that account and emails a link built from the configured web origin, never from the `Host` header. The email goes out after the answer. The answer is the same for an address without an account, an account that is locked and an account that cannot sign in, so it does not tell which addresses have an account.",
    request_body(
        content = PasswordResetRequest,
        description = "The address of the account.",
        example = json!({"email": "siti@warungsiti.example"}),
    ),
    responses(
        (status = OK, description = "The request is accepted. A link goes out if the address has an account.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidResetRequest)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn request_password_reset(
    State(identity): State<Identity>,
    State(mailer): State<Mailer>,
    ApiJson(body): ApiJson<PasswordResetRequest>,
) -> Result<Json<EmptySuccessBody>, ApiError> {
    let email = Email::parse(&body.email).ok_or(ApiError::InvalidEmail)?;
    let has_account = identity
        .request_password_reset(&email)
        .await
        .map_err(identity_error)?;
    if has_account {
        // After the answer, so the mail does not slow it down or show which case it was.
        tokio::spawn(async move { mailer.send(Message::PasswordReset).await });
    }
    Ok(Json(EmptySuccessBody::ok()))
}

#[utoipa::path(
    post,
    path = "/auth/reset-password",
    operation_id = "confirmPasswordReset",
    tag = super::AUTH_TAG,
    summary = "Set a new password with a reset link",
    description = "Checks the token of the link first and hashes the password only when the token could still work. It then sets the password, lifts a lock and the count of wrong passwords, marks the token used and ends every session of the account. It signs nobody in: the person calls `createSession`. A token that is malformed, unknown, used or expired answers `E-110008`. When too many passwords are being hashed, it answers 429 and the token stays valid.",
    request_body(
        content = PasswordResetConfirm,
        description = "The token of the link and the new password.",
        example = json!({
            "token": "3f9a1c5e7b2d40869e1a7c3b5d8f02a46c9e1b7d3a5f80c2e4b6d9a1c3e5f708",
            "password": "teh-manis-sore",
        }),
    ),
    responses(
        (status = OK, description = "The password is set and every session of the account is ended.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidResetConfirm)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = inline(ResetBusy)),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn confirm_password_reset(
    State(identity): State<Identity>,
    ApiJson(body): ApiJson<PasswordResetConfirm>,
) -> Result<Json<EmptySuccessBody>, ApiError> {
    let token = ResetToken::parse(&body.token).ok_or(ApiError::InvalidResetToken)?;
    let password = Password::parse(body.password).ok_or(ApiError::InvalidPassword)?;
    identity
        .reset_password(&token, password)
        .await
        .map_err(identity_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}

#[utoipa::path(
    post,
    path = "/auth/change-password",
    operation_id = "changePassword",
    tag = super::AUTH_TAG,
    summary = "Change the password of the signed-in user",
    description = "Checks the current password and sets the new one, hashing the new one only when the current one is right. A wrong current password answers 400 `E-110010`, not 401, because a 401 would send the client back to sign in. It counts toward the same lock of five tries as sign-in, and a locked account answers `E-110010` too. On success every other session of the account ends and the calling session stays. A tenant in `read_only` can change the password.",
    security(("session" = [], "csrf" = [])),
    request_body(
        content = PasswordChange,
        description = "The current password and the new one.",
        example = json!({"currentPassword": "kopi-tubruk-pagi", "newPassword": "teh-manis-sore"}),
    ),
    responses(
        (status = OK, description = "The password is set and the other sessions of the account are ended.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidPasswordChange)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = inline(ChangeBusy)),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn change_password(
    principal: Principal,
    State(identity): State<Identity>,
    ApiJson(body): ApiJson<PasswordChange>,
) -> Result<Json<EmptySuccessBody>, FieldError> {
    let new = Password::parse(body.new_password)
        .ok_or_else(|| ApiError::InvalidPassword.in_field("newPassword"))?;
    // A current password that cannot be valid cannot match, so it is refused like a wrong one,
    // without the cost of a check and without a count.
    let current = Password::parse(body.current_password).ok_or(ApiError::InvalidCurrentPassword)?;
    identity
        .change_password(&principal.session, &principal.token, current, new)
        .await
        .map_err(identity_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}

struct InvalidResetRequest;

impl<'r> ToResponse<'r> for InvalidResetRequest {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::InvalidEmail,
            "The body is not valid JSON or does not match the schema (`E-100005`), or `email` is not one ASCII address of 3 to 254 characters (`E-110001`).",
        );
        ("InvalidResetRequest", RefOr::T(response.build()))
    }
}

struct InvalidResetConfirm;

impl<'r> ToResponse<'r> for InvalidResetConfirm {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::InvalidResetToken,
            "The body is not valid JSON or does not match the schema (`E-100005`), `token` is malformed, unknown, used or expired (`E-110008`), or `password` is not 8 to 128 characters (`E-110002`). The first field to fail is reported.",
        );
        ("InvalidResetConfirm", RefOr::T(response.build()))
    }
}

struct ResetBusy;

impl<'r> ToResponse<'r> for ResetBusy {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::TooManyPasswordChecks,
            "Two passwords are already being hashed. The token was not used. Retry in a few seconds.",
        );
        ("ResetBusy", RefOr::T(response.build()))
    }
}

struct InvalidPasswordChange;

impl<'r> ToResponse<'r> for InvalidPasswordChange {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::InvalidCurrentPassword,
            "The body is not valid JSON or does not match the schema (`E-100005`), `newPassword` is not 8 to 128 characters (`E-110002`), or the current password is wrong, cannot be valid or the account is locked (`E-110010`). The first field to fail is reported.",
        );
        ("InvalidPasswordChange", RefOr::T(response.build()))
    }
}

struct ChangeBusy;

impl<'r> ToResponse<'r> for ChangeBusy {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::TooManyPasswordChecks,
            "Two passwords are already being checked or hashed. Nothing was counted and the password is unchanged. Retry in a few seconds.",
        );
        ("ChangeBusy", RefOr::T(response.build()))
    }
}
