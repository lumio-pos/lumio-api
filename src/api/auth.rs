use std::time::Instant;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, header::SET_COOKIE},
    response::IntoResponse,
};
use serde::Deserialize;
use utoipa::ToSchema;

use super::{
    cookie,
    envelope::EmptySuccessBody,
    error::{
        ApiError, CrossSiteRequest, DatabaseUnavailable, Internal, NotSignedIn, PayloadTooLarge,
        RateLimited, RateLimitedOrBusy, identity_error, response_examples, response_type,
    },
    json::ApiJson,
    principal::{AnyPrincipal, Credential},
    rate_limit::{EmailGroup, RateLimiter},
    session::SessionBody,
    subscription,
};
use crate::{
    db::Database,
    identity::{BusinessName, Email, Identity, Password, RegistrationCode, StartOutcome},
    mail::{Mailer, Message},
    turnstile::Turnstile,
};

/// Request body of `startRegistration`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct RegistrationStart {
    /// The address to register and to send the code to. The server trims it and makes it lowercase. A plain ASCII address: `local@domain`, with dots only between the atoms of the local part and at least two labels in the domain.
    #[schema(min_length = 3, max_length = 254, examples("siti@warungsiti.example"))]
    email: String,
    /// The token of the Cloudflare Turnstile widget on the sign-up page. Required when the server has the challenge on, and ignored when it is off. A token lives 5 minutes and works once, so get a new one for every request.
    #[schema(max_length = 2048, examples("XXXX.DUMMY.TOKEN.XXXX"))]
    turnstile_token: Option<String>,
}

/// Request body of `confirmRegistration`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct RegistrationConfirm {
    /// The address the code was sent to. The server trims it and makes it lowercase. A plain ASCII address: `local@domain`, with dots only between the atoms of the local part and at least two labels in the domain.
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
    description = "Stores a hash of a new 6-digit code for the address and emails the code, which lives 10 minutes. A repeat less than 2 minutes after the last code keeps that code and sends nothing, and a later repeat before the confirm replaces the code. When the address already has an account, no code is sent and the address is emailed a notice to sign in or reset its password instead, at most once in 2 minutes. The answer is the same in every case, so it does not tell which addresses have an account. After 100 wrong codes for one address in 24 hours, further starts for it send nothing and answer the same. An address gets at most 3 codes or notices an hour: the starts after that answer the same 200 and send nothing. A start that makes no new code or notice, or that fails, is not counted. A client address gets at most 20 requests an hour on this route and `confirmRegistration` together, and the next ones answer 429 `E-100007`. The emails go out after the answer. It stores no password. The server may have a Cloudflare Turnstile challenge on. It then refuses a request whose `turnstileToken` is missing, not valid, expired or used with 400 `E-110017` and does nothing else: get a new token from the widget and send the request again. A token lives 5 minutes and works once. When the server cannot check a token because Cloudflare does not answer, it accepts the request.",
    request_body(
        content = RegistrationStart,
        description = "The address to register.",
        example = json!({"email": "siti@warungsiti.example"}),
    ),
    responses(
        (status = OK, description = "The request is accepted. An email goes out if the address needs one.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidSignUpRequest)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn start_registration(
    State(identity): State<Identity>,
    State(mailer): State<Mailer>,
    State(limiter): State<RateLimiter>,
    State(turnstile): State<Option<Turnstile>>,
    ApiJson(body): ApiJson<RegistrationStart>,
) -> Result<Json<EmptySuccessBody>, ApiError> {
    let email = Email::parse(&body.email).ok_or(ApiError::InvalidEmail)?;
    // Before the budget of the address, so a caller with no token cannot spend it, and before the
    // database, so a refusal says nothing about the address.
    if let Some(turnstile) = turnstile
        && !turnstile.admits(body.turnstile_token.as_deref()).await
    {
        return Err(ApiError::InvalidTurnstileToken);
    }
    // Over its budget an address gets the answer of an accepted start, with no database call and no
    // mail, so the budget does not show which addresses have an account.
    if !limiter.email_within_budget(EmailGroup::Start, &email, Instant::now()) {
        return Ok(Json(EmptySuccessBody::ok()));
    }
    let outcome = identity.start_registration(&email).await;
    // Otherwise a person who taps again before the first mail arrives has no code left to ask for.
    if matches!(outcome, Err(_) | Ok(StartOutcome::Dropped)) {
        limiter.give_back_email(EmailGroup::Start, &email);
    }
    let message = match outcome.map_err(identity_error)? {
        StartOutcome::CodeStored(code) => Message::RegistrationCode { to: email, code },
        StartOutcome::AccountExists => Message::AccountExists { to: email },
        StartOutcome::Dropped => return Ok(Json(EmptySuccessBody::ok())),
    };
    // Sent in its own task, so the mail does not slow the answer or show which case it was.
    mailer.send(message);
    Ok(Json(EmptySuccessBody::ok()))
}

#[utoipa::path(
    post,
    path = "/auth/verify-email",
    operation_id = "confirmRegistration",
    tag = super::AUTH_TAG,
    summary = "Confirm a sign-up code and create the business",
    description = "Checks the code first and hashes the password only when the code is right. On the right code it creates, in one transaction, the tenant named after `businessName`, its three roles Owner, Manager and Cashier, an owner profile named after the business and holding the Owner role, and the account linked to that profile. It does not sign the user in. A wrong code is counted for the address, and the count survives a new code: after the fifth wrong code, or when the code has expired, the sign-up is deleted and the user starts again. An address with no pending sign-up gets the same `E-110004` as a wrong code. When too many passwords are being hashed, it answers 429 `E-110009` and the code stays valid. It shares the budget of 20 requests an hour per client address with `startRegistration`, and over it answers 429 `E-100007`.",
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
        (status = TOO_MANY_REQUESTS, response = RateLimitedOrBusy),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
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
    description = "Checks the email and password and starts a session. The session cookie `__Host-lumio_session` comes in `Set-Cookie`, and the `csrfToken` to send in `x-csrf-token` is in the result. Every sign-in makes a new token. A wrong email, a wrong password, a locked account, a deactivated staff profile and a body that cannot be a valid email or password all answer the same `E-110005`, so the answer does not tell which emails have an account. Each of the first four costs one password check. A client address gets at most 60 sign-in requests in 10 minutes, and the next ones answer 429 `E-100007`. Five wrong passwords lock the account for 15 minutes. While it is locked even the right password fails, and the lock is not extended. A tenant in `read_only` can sign in. The result holds the subscription state of the tenant as `subscriptionStatus`. The session ends 30 minutes after the latest request, and 12 hours after sign-in whatever happens.",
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
        (status = TOO_MANY_REQUESTS, response = RateLimitedOrBusy),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_session(
    State(identity): State<Identity>,
    State(database): State<Database>,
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
    let subscription_status = subscription::load(&database, session.tenant_id).await?;
    Ok((
        [(SET_COOKIE, cookie::BACK_OFFICE.set(&token)?)],
        Json(SessionBody::new(session, subscription_status)),
    ))
}

#[utoipa::path(
    get,
    path = "/auth/get-session",
    operation_id = "getSession",
    tag = super::AUTH_TAG,
    summary = "Get the signed-in user",
    description = "Returns the user of the session cookie or of the bearer token with the role, the permissions and the outlets of the staff profile, read again on every request, and the subscription state of the tenant. Like any request with a session cookie, it moves `idleExpiresAt` to 30 minutes ahead, written at most once a minute. With a bearer token `csrfToken` is null and both expiry fields are the end of the access token. A request with both a cookie and a bearer token is refused.",
    security(("session" = []), ("bearer" = [])),
    responses(
        (status = OK, description = "The signed-in user.", body = SessionBody),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_session(
    State(database): State<Database>,
    principal: AnyPrincipal,
) -> Result<Json<SessionBody>, ApiError> {
    let subscription_status = subscription::load(&database, principal.session.tenant_id).await?;
    Ok(Json(SessionBody::new(
        principal.session,
        subscription_status,
    )))
}

#[utoipa::path(
    post,
    path = "/auth/sign-out",
    operation_id = "deleteSession",
    tag = super::AUTH_TAG,
    summary = "Sign out of the back office or the owner app",
    description = "Ends the session of the cookie on the server and clears the cookie with `Max-Age=0`. The next request with that cookie answers `E-110006`. With a bearer token it ends the whole token family instead: the access token, the refresh token and every token issued from them, which then answer `E-110006` and `E-110012`, and it sets no cookie. Other sessions of the account stay. An expired access token answers 401 `E-110006` and ends nothing, so the app refreshes first and then signs out. A tenant in `read_only` can sign out.",
    security(("session" = [], "csrf" = []), ("bearer" = [])),
    responses(
        (
            status = OK,
            description = "The session is ended.",
            body = EmptySuccessBody,
            headers(("set-cookie" = String, description = "Only for a cookie session. The cookie, cleared: `__Host-lumio_session=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict`.")),
            example = EmptySuccessBody::ok,
        ),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn delete_session(
    State(identity): State<Identity>,
    principal: AnyPrincipal,
) -> Result<impl IntoResponse, ApiError> {
    let mut headers = HeaderMap::new();
    match &principal.credential {
        Credential::Cookie(token) => {
            identity
                .delete_session(token)
                .await
                .map_err(identity_error)?;
            headers.insert(SET_COOKIE, cookie::BACK_OFFICE.clear()?);
        }
        Credential::Bearer(token) => identity
            .delete_app_session(token)
            .await
            .map_err(identity_error)?,
    }
    Ok((headers, Json(EmptySuccessBody::ok())))
}

response_type!(pub(super) InvalidStartRequest, ApiError::InvalidEmail, "The body is not valid JSON or does not match the schema (`E-100005`), or `email` is not a plain ASCII address of 3 to 254 characters (`E-110001`).");

response_examples!(
    InvalidSignUpRequest,
    "The body is not valid JSON or does not match the schema (`E-100005`), `email` is not a plain ASCII address of 3 to 254 characters (`E-110001`), or the challenge is on and `turnstileToken` does not pass it (`E-110017`).",
    [
        ("email", "The address is not valid", ApiError::InvalidEmail),
        (
            "turnstileToken",
            "The challenge is not passed",
            ApiError::InvalidTurnstileToken
        ),
    ]
);

response_type!(
    InvalidConfirmRequest,
    ApiError::InvalidCode,
    "The body is not valid JSON or does not match the schema (`E-100005`), `email` is not a plain ASCII address (`E-110001`), `password` is not 8 to 128 characters (`E-110002`), `businessName` is not an acceptable name (`E-110003`), or the code is wrong, expired, tried too often or not pending for the address (`E-110004`). The first field to fail is reported."
);

response_type!(
    pub(super) InvalidSignInRequest,
    ApiError::InvalidBody,
    "The body is not valid JSON or does not match the schema (`E-100005`)."
);

response_type!(
    pub(super) SignInRefused,
    ApiError::WrongCredentials,
    "The email or the password is wrong, the account is locked or its staff profile is deactivated, or the email or the password cannot be valid. The causes are not told apart."
);
