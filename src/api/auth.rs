use axum::{Json, extract::State, http::header::SET_COOKIE, response::IntoResponse};
use sea_orm::DbErr;
use serde::Deserialize;
use utoipa::{
    ToResponse, ToSchema,
    openapi::{RefOr, Response},
};

use super::{
    cookie,
    envelope::EmptySuccessBody,
    error::{
        ApiError, CrossSiteRequest, DatabaseUnavailable, NotSignedIn, PayloadTooLarge,
        error_response,
    },
    json::ApiJson,
    principal::Principal,
    session::SessionBody,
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
    /// The address to register and to send the code to. The server trims it and makes it lowercase. ASCII only.
    #[schema(min_length = 3, max_length = 254, examples("siti@warungsiti.example"))]
    email: String,
}

/// Request body of `confirmRegistration`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct RegistrationConfirm {
    /// The address the code was sent to. The server trims it and makes it lowercase. ASCII only.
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

/// Request body of `createSession`.
#[derive(Deserialize, ToSchema)]
pub(super) struct SessionCreate {
    /// The address of the account. The server trims it and makes it lowercase.
    #[schema(examples("siti@warungsiti.example"))]
    email: String,
    /// The password of the account.
    #[schema(format = Password, examples("kopi-tubruk-pagi"))]
    password: String,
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
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn start_registration(
    State(identity): State<Identity>,
    State(mailer): State<Mailer>,
    ApiJson(body): ApiJson<RegistrationStart>,
) -> Result<Json<EmptySuccessBody>, ApiError> {
    let email = Email::parse(&body.email).ok_or(ApiError::InvalidEmail)?;
    let outcome = identity
        .start_registration(&email)
        .await
        .map_err(identity_error)?;
    let message = match outcome {
        StartOutcome::CodeStored => Message::RegistrationCode,
        StartOutcome::AccountExists => Message::AccountExists,
        StartOutcome::Dropped => return Ok(Json(EmptySuccessBody::ok())),
    };
    // After the answer, so the mail does not slow it down or show which case it was.
    tokio::spawn(async move { mailer.send(message).await });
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
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn confirm_registration(
    State(identity): State<Identity>,
    ApiJson(body): ApiJson<RegistrationConfirm>,
) -> Result<Json<EmptySuccessBody>, ApiError> {
    let email = Email::parse(&body.email).ok_or(ApiError::InvalidEmail)?;
    let password = Password::parse(body.password).ok_or(ApiError::InvalidPassword)?;
    let business_name =
        BusinessName::parse(body.business_name).ok_or(ApiError::InvalidBusinessName)?;
    // A code that is not 6 digits cannot be right, and guessing it is not an attempt to count.
    let code = RegistrationCode::parse(&body.code).ok_or(ApiError::InvalidCode)?;
    identity
        .confirm_registration(&email, &code, password, &business_name)
        .await
        .map_err(identity_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}

#[utoipa::path(
    post,
    path = "/auth/sign-in/email",
    operation_id = "createSession",
    tag = super::AUTH_TAG,
    summary = "Sign in to the back office",
    description = "Checks the email and password and starts a session. The session cookie `__Host-lumio_session` comes in `Set-Cookie`, and the `csrfToken` to send in `x-csrf-token` is in the result. Every sign-in makes a new token. A wrong email, a wrong password, a locked account, a deactivated staff profile and a body that cannot be a valid email or password all answer the same `E-110005`, so the answer does not tell which emails have an account, and each costs one password check. Five wrong passwords lock the account for 15 minutes. While it is locked even the right password fails, and the lock is not extended. A tenant in `read_only` can sign in. The session ends 30 minutes after the latest request, and 12 hours after sign-in whatever happens.",
    request_body(
        content = SessionCreate,
        description = "The email and the password.",
        example = json!({"email": "siti@warungsiti.example", "password": "kopi-tubruk-pagi"}),
    ),
    responses(
        (
            status = OK,
            description = "The session is started.",
            body = SessionBody,
            headers(("set-cookie" = String, description = "The session cookie: `__Host-lumio_session=<token>; Path=/; Max-Age=43200; Secure; HttpOnly; SameSite=Strict`. The token is 64 lowercase hex characters.")),
        ),
        (status = BAD_REQUEST, response = inline(InvalidSignInRequest)),
        (status = UNAUTHORIZED, response = inline(SignInRefused)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = inline(SignInBusy)),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_session(
    State(identity): State<Identity>,
    ApiJson(body): ApiJson<SessionCreate>,
) -> Result<impl IntoResponse, ApiError> {
    // An address or a password that cannot be valid cannot match an account, so it is refused like
    // a wrong one, without the cost of a check.
    let (Some(email), Some(password)) = (Email::parse(&body.email), Password::parse(body.password))
    else {
        return Err(ApiError::WrongCredentials);
    };
    let token = identity
        .sign_in(&email, password)
        .await
        .map_err(identity_error)?
        .ok_or(ApiError::WrongCredentials)?;
    let session = identity
        .session(&token)
        .await
        .map_err(identity_error)?
        .ok_or(ApiError::WrongCredentials)?;
    Ok((
        [(SET_COOKIE, cookie::set(&token)?)],
        Json(SessionBody::from(session)),
    ))
}

#[utoipa::path(
    get,
    path = "/auth/get-session",
    operation_id = "getSession",
    tag = super::AUTH_TAG,
    summary = "Get the signed-in user",
    description = "Returns the user of the session cookie with the role, the permissions and the outlets of the staff profile, read again on every request. Like any request with a session, it moves `idleExpiresAt` to 30 minutes ahead, written at most once a minute.",
    security(("session" = [])),
    responses(
        (status = OK, description = "The signed-in user.", body = SessionBody),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_session(principal: Principal) -> Json<SessionBody> {
    Json(SessionBody::from(principal.session))
}

#[utoipa::path(
    post,
    path = "/auth/sign-out",
    operation_id = "deleteSession",
    tag = super::AUTH_TAG,
    summary = "Sign out of the back office",
    description = "Ends the session of the cookie on the server and clears the cookie with `Max-Age=0`. The next request with that cookie answers `E-110006`. Other sessions of the account stay. A tenant in `read_only` can sign out.",
    security(("session" = [], "csrf" = [])),
    responses(
        (
            status = OK,
            description = "The session is ended.",
            body = EmptySuccessBody,
            headers(("set-cookie" = String, description = "The cookie, cleared: `__Host-lumio_session=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict`.")),
            example = EmptySuccessBody::ok,
        ),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn delete_session(
    State(identity): State<Identity>,
    principal: Principal,
) -> Result<impl IntoResponse, ApiError> {
    identity
        .delete_session(&principal.token)
        .await
        .map_err(identity_error)?;
    Ok((
        [(SET_COOKIE, cookie::clear())],
        Json(EmptySuccessBody::ok()),
    ))
}

pub(super) fn identity_error(error: IdentityError) -> ApiError {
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
            "The body is not valid JSON or does not match the schema (`E-100005`), or `email` is not one ASCII address of 3 to 254 characters (`E-110001`).",
        );
        ("InvalidStartRequest", RefOr::T(response.build()))
    }
}

struct InvalidConfirmRequest;

impl<'r> ToResponse<'r> for InvalidConfirmRequest {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::InvalidCode,
            "The body is not valid JSON or does not match the schema (`E-100005`), `email` is not one ASCII address (`E-110001`), `password` is not 8 to 128 characters (`E-110002`), `businessName` is not an acceptable name (`E-110003`), or the code is wrong, expired, tried too often or not pending for the address (`E-110004`). The first field to fail is reported.",
        );
        ("InvalidConfirmRequest", RefOr::T(response.build()))
    }
}

struct InvalidSignInRequest;

impl<'r> ToResponse<'r> for InvalidSignInRequest {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::InvalidBody,
            "The body is not valid JSON or does not match the schema (`E-100005`).",
        );
        ("InvalidSignInRequest", RefOr::T(response.build()))
    }
}

struct SignInRefused;

impl<'r> ToResponse<'r> for SignInRefused {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::WrongCredentials,
            "The email or the password is wrong, the account is locked or its staff profile is deactivated, or the email or the password cannot be valid. The causes are not told apart.",
        );
        ("SignInRefused", RefOr::T(response.build()))
    }
}

struct SignInBusy;

impl<'r> ToResponse<'r> for SignInBusy {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::TooManyPasswordChecks,
            "Two passwords are already being checked. Nothing was counted. Retry in a few seconds.",
        );
        ("SignInBusy", RefOr::T(response.build()))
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
