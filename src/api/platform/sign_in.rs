use std::net::SocketAddr;

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::HeaderMap,
    response::IntoResponse,
};
use serde::Deserialize;
use utoipa::ToSchema;

use super::{ConsoleMissing, session::PlatformSessionBody};
use crate::{
    api::{
        auth::InvalidSignInRequest,
        client_key::client_key,
        cookie,
        envelope::Meta,
        error::{
            ApiError, CrossSiteRequest, DatabaseUnavailable, Internal, PayloadTooLarge,
            RateLimitedOrBusy, identity_error, response_type,
        },
        json::ApiJson,
    },
    identity::{Email, Identity, Password},
    platform::{
        Console,
        sign_in::{self, Attempt},
    },
};

/// Request body of `createPlatformSession`.
#[derive(Deserialize, ToSchema)]
pub(super) struct PlatformSessionCreate {
    /// The email of the staff member. The server trims it and makes it lowercase.
    #[schema(examples("rina@example.com"))]
    email: String,
    /// The password of the staff member.
    #[schema(format = Password, examples("teh-manis-sore"))]
    password: String,
    /// The 6-digit code of the authenticator app, or a recovery code in its place. Spaces do not matter. In a recovery code neither do letter case and the hyphen, `I` and `L` are read as `1`, and `O` as `0`.
    #[schema(examples("482913"))]
    code: String,
}

#[utoipa::path(
    post,
    path = "/platform/auth/sign-in",
    operation_id = "createPlatformSession",
    tag = crate::api::PLATFORM_TAG,
    summary = "Sign in to the console of Lumio staff",
    description = "Checks the email, the password and the second factor in one request and starts a session. The session cookie `__Host-lumio_console` comes in `Set-Cookie`, and the `csrfToken` to send in `x-csrf-token` is in the result. Every sign-in makes a new token, and it clears the cookie of a sign-in with an email code that is under way. The codes of the 30 seconds before and after the current ones pass too. A code signs in once: it and every older code are refused after it, and a recovery code is gone. With a wrong password a recovery code is not used up. An unknown email, a wrong password, a wrong or used code, a locked account, a set-up that is not finished, a person who has no password and a value that cannot be an email, a password or a code all answer the same `E-700001`, so the answer does not tell which part was wrong. Five failures with either the password or the code right lock the account for 15 minutes. A failure with both wrong is not counted, so the email alone locks nobody out. While the account is locked even the right password and code fail, the lock is not extended, and a session that is running goes on. A complete sign-in, the end of a lock and a new set-up link start the count again. A sign-in is recorded as `staff.sign_in` and a failure as `staff.sign_in_failed`. No entry is written for an email that nobody has, an account that is locked, not set up or without a password, a password outside 8 to 128 characters, and more than five failures with both wrong in 15 minutes. The session ends 30 minutes after the latest request, and 8 hours after sign-in whatever happens. When too many passwords are being hashed, it answers 429 `E-110009`. The public operations of the console share a budget of 60 requests in 10 minutes per client address, and over it answer 429 `E-100007`.",
    request_body(
        content = PlatformSessionCreate,
        description = "The email, the password and a code.",
        example = json!({
            "email": "rina@example.com",
            "password": "teh-manis-sore",
            "code": "482913",
        }),
    ),
    responses(
        (
            status = OK,
            description = "The session is started.",
            body = PlatformSessionBody,
            headers(("set-cookie" = String, description = "Sent twice: the session cookie `__Host-lumio_console=<token>; Path=/; Max-Age=28800; Secure; HttpOnly; SameSite=Strict`, whose token is 64 lowercase hex characters, and the cookie of a sign-in under way, cleared: `__Host-lumio_console_sign_in=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict`.")),
        ),
        (status = BAD_REQUEST, response = inline(InvalidSignInRequest)),
        (status = UNAUTHORIZED, response = inline(PlatformSignInRefused)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimitedOrBusy),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_platform_session(
    State(identity): State<Identity>,
    console: Console,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PlatformSessionCreate>,
) -> Result<impl IntoResponse, ApiError> {
    // An address or a password that cannot be valid cannot match an account, so it is refused like
    // a wrong one, without the cost of a check.
    let (Some(email), Some(password)) = (Email::parse(&body.email), Password::parse(body.password))
    else {
        return Err(ApiError::PlatformSignInRefused);
    };
    let attempt = Attempt {
        email,
        password,
        code: body.code,
        client_address: client_key(peer.ip(), &headers),
    };
    let (token, session) = sign_in::sign_in(&console, &identity, attempt)
        .await
        .map_err(identity_error)?
        .ok_or(ApiError::PlatformSignInRefused)?;
    Ok((
        cookie::start_console_session(&token)?,
        Json(PlatformSessionBody::new(session.into(), Meta::default())),
    ))
}

response_type!(
    PlatformSignInRefused,
    ApiError::PlatformSignInRefused,
    "The email, the password or the code is wrong or cannot be valid, the code was used, the account is locked, its set-up is not finished, or it has no password. The causes are not told apart."
);
