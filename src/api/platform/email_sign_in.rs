// The sign-in to the console with a code by email (`docs/contract/platform.md`, "Email code"): the two
// calls of the first step, and the second step, which works for every first step.

use std::net::SocketAddr;

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, header::SET_COOKIE},
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::Instrument;
use utoipa::ToSchema;

use super::{ConsoleMissing, session::PlatformSessionBody};
use crate::{
    api::{
        auth::InvalidSignInRequest,
        client_key::client_key,
        cookie,
        envelope::{EmptySuccessBody, Meta, object_result, success_body},
        error::{
            ApiError, CrossSiteRequest, DatabaseUnavailable, Internal, PayloadTooLarge,
            RateLimited, database_error, identity_error, response_examples, response_type,
        },
        json::ApiJson,
        subscription::utc_text,
    },
    identity::{Email, IdentityError},
    mail::{Mailer, Message},
    platform::{
        Console, email_code,
        sign_in::{self, SecondStepError},
    },
};

/// Request body of `startPlatformEmailSignIn`.
#[derive(Deserialize, ToSchema)]
pub(super) struct PlatformEmailSignInStart {
    /// The email of the staff member. The server trims it and makes it lowercase.
    #[schema(examples("rina@example.com"))]
    email: String,
}

#[utoipa::path(
    post,
    path = "/platform/auth/sign-in/email/start",
    operation_id = "startPlatformEmailSignIn",
    tag = crate::api::PLATFORM_TAG,
    summary = "Ask for a code by email to sign in to the console",
    description = "Emails a code to a staff member who has access. The code lives 10 minutes and works once, and `confirmPlatformEmailSignIn` takes it. The answer is the same 200 in every case, also for an address that nobody has or that is not valid, so it does not tell who works at Lumio. The email goes out after the answer. Nothing is sent while a code that still works is younger than 5 minutes: that code is in the mailbox and works for at least 5 minutes more. A newer code does not end an older one, and a code that is used ends every other code of the person. A person gets at most 30 of these emails in 24 hours. When the email provider refuses an email or cannot be reached, its code does not work and does not count, and the next email is possible after 1 minute. The public operations of the console share a budget of 60 requests in 10 minutes per client address, and over it answer 429 `E-100007`.",
    request_body(
        content = PlatformEmailSignInStart,
        description = "The address to send the code to.",
        example = json!({"email": "rina@example.com"}),
    ),
    responses(
        (status = OK, description = "The request is taken. It does not tell whether an email goes out.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidSignInRequest)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn start_platform_email_sign_in(
    console: Console,
    State(mailer): State<Mailer>,
    ApiJson(body): ApiJson<PlatformEmailSignInStart>,
) -> Result<Json<EmptySuccessBody>, ApiError> {
    if let Some(email) = Email::parse(&body.email) {
        // In a task of its own: a client that hangs up at the commit would otherwise leave a code
        // that no email holds, and that code would keep the next email away.
        tokio::spawn(send_code(console, mailer, email).in_current_span())
            .await
            .map_err(|error| {
                tracing::error!(%error, "the task that sends a sign-in code failed");
                ApiError::Internal
            })?
            .map_err(identity_error)?;
    }
    Ok(Json(EmptySuccessBody::ok()))
}

async fn send_code(console: Console, mailer: Mailer, email: Email) -> Result<(), IdentityError> {
    let Some(new_code) = email_code::create(&console, &email).await? else {
        return Ok(());
    };
    let message = Message::PlatformSignInCode {
        to: email,
        code: new_code.code,
    };
    mailer.send_or(message, async move {
        if let Err(error) = email_code::mark_unsent(&console.database, new_code.id).await {
            tracing::warn!(%error, "a sign-in code that was not sent still counts");
        }
    });
    Ok(())
}

/// Request body of `confirmPlatformEmailSignIn`.
#[derive(Deserialize, ToSchema)]
pub(super) struct PlatformEmailSignInConfirm {
    /// The email that the code was sent to. The server trims it and makes it lowercase.
    #[schema(examples("rina@example.com"))]
    email: String,
    /// The code of the email. Letter case, spaces and hyphens do not matter, `I` and `L` are read as `1`, and `O` as `0`.
    #[schema(examples("7K2-M9QX-B4T"))]
    code: String,
}

/// What the console needs to show the second step of a sign-in.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformSignInStep {
    /// True when the person has an authenticator app, so `completePlatformSignIn` can take its code or a recovery code.
    #[schema(examples(true))]
    has_authenticator: bool,
    /// True when the person has a passkey. It is always false until the console has passkeys.
    #[schema(examples(false))]
    has_passkey: bool,
    /// When the sign-in ends without its second step: 10 minutes after the first. Nothing extends it.
    #[schema(format = DateTime, examples("2026-12-27T03:10:00.000Z"))]
    expires_at: String,
}

success_body!(
    pub(super) PlatformSignInStepBody,
    "Body of a successful response that returns what the second step of a sign-in can be.",
    PlatformSignInStep,
    object_result(
        PlatformSignInStep::name(),
        "The second step that is missing.",
        json!({
            "hasAuthenticator": true,
            "hasPasskey": false,
            "expiresAt": "2026-12-27T03:10:00.000Z",
        })
    )
);

#[utoipa::path(
    post,
    path = "/platform/auth/sign-in/email",
    operation_id = "confirmPlatformEmailSignIn",
    tag = crate::api::PLATFORM_TAG,
    summary = "Take the first step of a sign-in with the code of the email",
    description = "Checks the code of the email. It starts no session: it sets the cookie `__Host-lumio_console_sign_in`, which is worth only the second step, `completePlatformSignIn`, within 10 minutes. Every call that succeeds makes a new token and ends the sign-in of the cookie that the request carries. The code and every other email code of the person are used up. The code works in any browser. A wrong, used or expired code, an address that nobody has, a person without access and a value that cannot be an email or a code all answer the same `E-700001`. A wrong code counts nothing, ends nothing and is not recorded. The public operations of the console share a budget of 60 requests in 10 minutes per client address, and over it answer 429 `E-100007`.",
    request_body(
        content = PlatformEmailSignInConfirm,
        description = "The address and the code of the email.",
        example = json!({"email": "rina@example.com", "code": "7K2-M9QX-B4T"}),
    ),
    responses(
        (
            status = OK,
            description = "The first step is done.",
            body = PlatformSignInStepBody,
            headers(("set-cookie" = String, description = "The cookie of the sign-in: `__Host-lumio_console_sign_in=<token>; Path=/; Max-Age=600; Secure; HttpOnly; SameSite=Strict`. The token is 64 lowercase hex characters.")),
        ),
        (status = BAD_REQUEST, response = inline(InvalidSignInRequest)),
        (status = UNAUTHORIZED, response = inline(PlatformEmailCodeRefused)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn confirm_platform_email_sign_in(
    console: Console,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PlatformEmailSignInConfirm>,
) -> Result<impl IntoResponse, ApiError> {
    let email = Email::parse(&body.email).ok_or(ApiError::PlatformSignInRefused)?;
    let replaced = cookie::CONSOLE_SIGN_IN.token(&headers);
    let (token, expires_at) = email_code::confirm(&console, &email, &body.code, replaced)
        .await
        .map_err(identity_error)?
        .ok_or(ApiError::PlatformSignInRefused)?;
    let step = PlatformSignInStep {
        // Without one nobody has access, and the code is refused.
        has_authenticator: true,
        has_passkey: false,
        expires_at: utc_text(expires_at),
    };
    Ok((
        [(SET_COOKIE, cookie::CONSOLE_SIGN_IN.set(&token)?)],
        Json(PlatformSignInStepBody::new(step, Meta::default())),
    ))
}

response_type!(
    PlatformEmailCodeRefused,
    ApiError::PlatformSignInRefused,
    "The code is wrong, used or expired, nobody with access has the address, or a value cannot be an email or a code. The causes are not told apart."
);

/// Request body of `completePlatformSignIn`.
#[derive(Deserialize, ToSchema)]
pub(super) struct PlatformSignInComplete {
    /// The 6-digit code of the authenticator app, or a recovery code in its place. Spaces do not matter. In a recovery code neither do letter case and the hyphen, `I` and `L` are read as `1`, and `O` as `0`.
    #[schema(examples("482913"))]
    code: String,
}

#[utoipa::path(
    post,
    path = "/platform/auth/sign-in/second-step",
    operation_id = "completePlatformSignIn",
    tag = crate::api::PLATFORM_TAG,
    summary = "Finish a sign-in with a code of the authenticator app",
    description = "Checks the second step of the person whose first step the cookie `__Host-lumio_console_sign_in` stands for, and starts a session. The body names nobody. The session cookie `__Host-lumio_console` comes in `Set-Cookie`, the cookie of the sign-in is cleared, and the `csrfToken` to send in `x-csrf-token` is in the result. The codes of the 30 seconds before and after the current ones pass too. A code signs in once, and a recovery code is then gone. Without a live sign-in it answers `E-700026`, and the person starts again. A wrong code answers `E-700001` and leaves the sign-in, so the person tries again. It counts as in `createPlatformSession`: five failures lock the account for 15 minutes. While the account is locked even a right code answers `E-700001`, the lock is not extended, and the first step still works. The sign-in is recorded as `staff.sign_in` and a failure as `staff.sign_in_failed`, except while the account is locked. The public operations of the console share a budget of 60 requests in 10 minutes per client address, and over it answer 429 `E-100007`.",
    security(("platformSignIn" = [])),
    request_body(
        content = PlatformSignInComplete,
        description = "The code.",
        example = json!({"code": "482913"}),
    ),
    responses(
        (
            status = OK,
            description = "The session is started.",
            body = PlatformSessionBody,
            headers(("set-cookie" = String, description = "Sent twice: the session cookie `__Host-lumio_console=<token>; Path=/; Max-Age=28800; Secure; HttpOnly; SameSite=Strict`, whose token is 64 lowercase hex characters, and the cookie of the sign-in, cleared: `__Host-lumio_console_sign_in=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict`.")),
        ),
        (status = BAD_REQUEST, response = inline(InvalidSignInRequest)),
        (status = UNAUTHORIZED, response = inline(PlatformSecondStepRefused)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn complete_platform_sign_in(
    console: Console,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PlatformSignInComplete>,
) -> Result<impl IntoResponse, ApiError> {
    let pending = cookie::CONSOLE_SIGN_IN
        .token(&headers)
        .ok_or(ApiError::PlatformSignInNotUnderWay)?;
    let client_address = client_key(peer.ip(), &headers);
    let (token, session) = sign_in::complete(&console, &pending, &body.code, client_address)
        .await
        .map_err(|error| match error {
            SecondStepError::NotUnderWay => ApiError::PlatformSignInNotUnderWay,
            SecondStepError::Database(error) => database_error(error),
            SecondStepError::Identity(error) => identity_error(error),
        })?
        .ok_or(ApiError::PlatformSignInRefused)?;
    Ok((
        cookie::start_console_session(&token)?,
        Json(PlatformSessionBody::new(session.into(), Meta::default())),
    ))
}

response_examples!(
    PlatformSecondStepRefused,
    "No sign-in is under way in this browser: it was never started, was finished or replaced, or is past its 10 minutes (`E-700026`). Or the code is wrong, was used or cannot be a code, or the account is locked (`E-700001`).",
    [
        (
            "notUnderWay",
            "No sign-in is under way in this browser.",
            ApiError::PlatformSignInNotUnderWay
        ),
        (
            "refused",
            "The code is refused.",
            ApiError::PlatformSignInRefused
        ),
    ]
);
