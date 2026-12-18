use axum::{Json, extract::State};
use sea_orm::DbErr;
use serde::Deserialize;
use utoipa::{
    ToResponse, ToSchema,
    openapi::{RefOr, Response},
};

use super::{
    envelope::EmptySuccessBody,
    error::{ApiError, CrossSiteRequest, PayloadTooLarge, error_response},
    json::ApiJson,
};
use crate::{
    identity::{
        BusinessName, Email, HashError, Identity, IdentityError, Password, RegistrationCode,
        StartOutcome,
    },
    mail::{Mailer, Message},
};

/// Request body of `startRegistration`.
#[derive(Deserialize, ToSchema)]
pub(super) struct RegistrationStart {
    /// The address to register and to send the code to. The server trims it and makes it lowercase.
    #[schema(min_length = 3, max_length = 254, examples("siti@warungsiti.example"))]
    email: String,
}

/// Request body of `confirmRegistration`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct RegistrationConfirm {
    /// The address the code was sent to. The server trims it and makes it lowercase.
    #[schema(min_length = 3, max_length = 254, examples("siti@warungsiti.example"))]
    email: String,
    /// The 6 digits that were sent to the address.
    #[schema(pattern = "^[0-9]{6}$", examples("482913"))]
    code: String,
    /// The password of the new account. It is hashed only when the code is right.
    #[schema(format = Password, min_length = 8, max_length = 128, examples("kopi-tubruk-pagi"))]
    password: String,
    /// The name of the new business, which also names its owner profile. No blank at either end and no control character.
    #[schema(min_length = 1, max_length = 100, examples("Warung Bu Siti"))]
    business_name: String,
}

#[utoipa::path(
    post,
    path = "/auth/sign-up/email",
    operation_id = "startRegistration",
    tag = super::AUTH_TAG,
    summary = "Ask for a sign-up code by email",
    description = "Stores a hash of a new 6-digit code for the address and emails the code, which lives 10 minutes. A repeat before the confirm replaces the code. When the address already has an account, no code is sent and the address is emailed a notice to sign in or reset its password instead. The answer is the same in both cases, so it does not tell which addresses have an account. After 100 wrong codes for one address in 24 hours, further starts for it send nothing and answer the same. The emails go out after the answer. It stores no password.",
    request_body(
        content = RegistrationStart,
        description = "The address to register.",
        example = json!({"email": "siti@warungsiti.example"}),
    ),
    responses(
        (status = OK, description = "The request is accepted. An email goes out if the address needs one.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidStartRequest)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = SERVICE_UNAVAILABLE, response = inline(DatabaseUnavailable)),
    ),
)]
pub(super) async fn start_registration(
    State(identity): State<Identity>,
    State(mailer): State<Mailer>,
    ApiJson(body): ApiJson<RegistrationStart>,
) -> Result<Json<EmptySuccessBody>, ApiError> {
    let email = Email::parse(&body.email).map_err(|_| ApiError::InvalidEmail)?;
    let outcome = identity
        .start_registration(&email)
        .await
        .map_err(identity_error)?;
    let message = match outcome {
        StartOutcome::CodeStored(code) => Some(Message::RegistrationCode { to: email, code }),
        StartOutcome::AccountExists => Some(Message::AccountExists { to: email }),
        StartOutcome::Dropped => None,
    };
    if let Some(message) = message {
        // After the answer, so the mail does not slow it down or show which case it was.
        tokio::spawn(async move { mailer.send(message).await });
    }
    Ok(Json(EmptySuccessBody::ok()))
}

#[utoipa::path(
    post,
    path = "/auth/verify-email",
    operation_id = "confirmRegistration",
    tag = super::AUTH_TAG,
    summary = "Confirm a sign-up code and create the business",
    description = "Checks the code first and hashes the password only when the code is right. On the right code it creates, in one transaction, the tenant named after `businessName`, its three roles Owner, Manager and Cashier, an owner profile named after the business and holding the Owner role, and the account linked to that profile. It does not sign the user in. A wrong code is counted for the address, and the count survives a new code: after the fifth wrong code, or when the code has expired, the sign-up is deleted and the user starts again. An address with no pending sign-up gets the same `E-110004` as a wrong code. When too many passwords are being hashed, it answers 429 and the code stays valid.",
    request_body(
        content = RegistrationConfirm,
        description = "The code, the new password and the business name.",
        example = json!({
            "email": "siti@warungsiti.example",
            "code": "482913",
            "password": "kopi-tubruk-pagi",
            "businessName": "Warung Bu Siti",
        }),
    ),
    responses(
        (status = OK, description = "The business and its owner account are created.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidConfirmRequest)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = inline(TooManyPasswordChecks)),
        (status = SERVICE_UNAVAILABLE, response = inline(DatabaseUnavailable)),
    ),
)]
pub(super) async fn confirm_registration(
    State(identity): State<Identity>,
    ApiJson(body): ApiJson<RegistrationConfirm>,
) -> Result<Json<EmptySuccessBody>, ApiError> {
    let email = Email::parse(&body.email).map_err(|_| ApiError::InvalidEmail)?;
    let password = Password::parse(body.password).map_err(|_| ApiError::InvalidPassword)?;
    let business_name =
        BusinessName::parse(body.business_name).map_err(|_| ApiError::InvalidBusinessName)?;
    // A code that is not 6 digits cannot be right, and guessing it is not an attempt to count.
    let code = RegistrationCode::parse(&body.code).map_err(|_| ApiError::InvalidCode)?;
    identity
        .confirm_registration(&email, &code, password, &business_name)
        .await
        .map_err(identity_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}

fn identity_error(error: IdentityError) -> ApiError {
    match error {
        IdentityError::WrongCode => ApiError::InvalidCode,
        IdentityError::Hash(HashError::Busy) => ApiError::TooManyPasswordChecks,
        IdentityError::Database(DbErr::ConnectionAcquire(_) | DbErr::Conn(_)) => {
            tracing::warn!(%error, "database unavailable for an identity operation");
            ApiError::DatabaseUnavailable
        }
        error => {
            tracing::error!(%error, "identity operation failed");
            ApiError::Internal
        }
    }
}

struct InvalidStartRequest;

impl<'r> ToResponse<'r> for InvalidStartRequest {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::InvalidEmail,
            "The body is not valid JSON or does not match the schema (`E-100005`), or `email` is not one address of 3 to 254 characters (`E-110001`).",
        );
        ("InvalidStartRequest", RefOr::T(response.build()))
    }
}

struct InvalidConfirmRequest;

impl<'r> ToResponse<'r> for InvalidConfirmRequest {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::InvalidCode,
            "The body is not valid JSON or does not match the schema (`E-100005`), `email` is not one address (`E-110001`), `password` is not 8 to 128 characters (`E-110002`), `businessName` is not an acceptable name (`E-110003`), or the code is wrong, expired, tried too often or not pending for the address (`E-110004`). The first field to fail is reported.",
        );
        ("InvalidConfirmRequest", RefOr::T(response.build()))
    }
}

struct TooManyPasswordChecks;

impl<'r> ToResponse<'r> for TooManyPasswordChecks {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::TooManyPasswordChecks,
            "Two passwords are already being hashed. The code was not used. Retry in a few seconds.",
        );
        ("TooManyPasswordChecks", RefOr::T(response.build()))
    }
}

struct DatabaseUnavailable;

impl<'r> ToResponse<'r> for DatabaseUnavailable {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::DatabaseUnavailable,
            "PostgreSQL could not be reached or no pooled connection was free in time.",
        );
        ("DatabaseUnavailable", RefOr::T(response.build()))
    }
}
