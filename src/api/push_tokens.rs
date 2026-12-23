// `registerPushToken` and `deletePushToken` (`docs/contract/reports-owner-app.md`). The owner app
// keeps one FCM token for each sign-in session. The sender is a background job
// (`crate::jobs`), so these routes only keep the token. Only the owner app calls them, so they take
// the bearer token and refuse the cookie of the back office. They need no permission beyond the
// session, and they are allowed in a tenant in `read_only` because they change no business data.

use axum::{Json, extract::State, response::Response};
use sea_orm::{ConnectionTrait, DbBackend, Statement, prelude::TimeDateTimeWithTimeZone};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use super::{
    envelope::{EmptySuccessBody, Meta, object_result, success_body},
    error::{
        ApiError, CrossSiteRequest, DatabaseUnavailable, Internal, InvalidBodyRequest, NotSignedIn,
        PayloadTooLarge, database_error, invalid_field,
    },
    json::ApiJson,
    principal::AppPrincipal,
    subscription::utc_text,
};
use crate::db::{Database, TenantTx};

const TOKEN_MAX: usize = 4096;

/// Request body of `registerPushToken`.
#[derive(Deserialize, ToSchema)]
pub(super) struct PushTokenRequest {
    /// The FCM registration token of this install of the app, as FCM gave it: 1 to 4096 printable
    /// ASCII characters with no space. The server keeps it as the app sends it.
    #[schema(
        min_length = 1,
        max_length = 4096,
        pattern = "^[!-~]{1,4096}$",
        examples(
            "fE3kQ9xJTt2m8Zp1vL0aWb:APA91bHq7sDnY4cR2uVfK6eXoG1iMjN5tB8wZyPz3hLqA0rCdE9gSkUv"
        )
    )]
    token: String,
}

/// The token the server stored.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PushTokenRegistration {
    /// When the server stored the token.
    #[schema(format = DateTime, examples("2026-12-21T02:00:00.000Z"))]
    registered_at: String,
}

success_body!(
    pub(super) PushTokenRegistrationBody,
    "Body of a successful response that returns the registration of a push token.",
    PushTokenRegistration,
    object_result(
        "PushTokenRegistration",
        "The time the token was stored.",
        json!({"registeredAt": "2026-12-21T02:00:00.000Z"})
    )
);

#[utoipa::path(
    put,
    path = "/push-tokens/current",
    operation_id = "registerPushToken",
    tag = super::PUSH_TOKENS_TAG,
    summary = "Register the push token of the owner app",
    description = "Stores the FCM token of the sign-in session of the caller, so the server can send push alerts to this install. It is idempotent: the call replaces the token that the session stored, so a new token from FCM needs no delete first. The app calls it after sign-in, at every start of the app while signed in, and whenever FCM gives a new token. A token that another session of the tenant stored, such as a phone that signed in again, moves to this session. There is one token per session and no switch per outlet. The server sends a high-priority data message that holds only `PushAlertPayload`, so the app loads the data after a tap. The kinds are described in `PushAlertType`. A person gets an alert only when the profile is active, works in the outlet of the event and holds the permission of the screen the tap opens: `shifts.view` for `shift_closed`, `stock.view` for `low_stock` and `devices.view` for `device_silent`. The permission and the outlets are read when the event happens. The alert arrives within a few minutes of the event, and a phone that was offline gets one message of each kind at most. A message that could not be sent for 24 hours is dropped. The server drops the token when the session ends or when FCM says the token is no longer valid. A session also ends when its refresh token expires, 30 days after the last refresh and at most 90 days after the sign-in, so an app that only receives alerts refreshes its session in the background and asks the user to sign in before `refreshExpiresAt`. A shift that a manager closes with `forceCloseShift` sends no alert. It needs no permission beyond the session, it works in a tenant in `read_only`, a cookie session gets 401 `E-110006`, and the write is not recorded in the audit log.",
    request_body(
        content = PushTokenRequest,
        description = "The FCM token of this install.",
        example = json!({"token": "fE3kQ9xJTt2m8Zp1vL0aWb:APA91bHq7sDnY4cR2uVfK6eXoG1iMjN5tB8wZyPz3hLqA0rCdE9gSkUv"}),
    ),
    security(("bearer" = [])),
    responses(
        (status = OK, description = "The token is stored.", body = PushTokenRegistrationBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn register_push_token(
    principal: AppPrincipal,
    State(database): State<Database>,
    body: Result<ApiJson<PushTokenRequest>, Response>,
) -> Result<Json<PushTokenRegistrationBody>, Response> {
    let ApiJson(body) = body?;
    // FCM tokens and installation ids are `[A-Za-z0-9_:-]`. Anything else would fail at FCM on
    // every alert, and a NUL character is refused by the database.
    if !(1..=TOKEN_MAX).contains(&body.token.len())
        || !body.token.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(invalid_field(
            "token",
            format!("`token` is 1 to {TOKEN_MAX} printable ASCII characters with no space."),
        ));
    }

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    // One install has one token, so a token that another session of the tenant holds is that
    // install's older sign-in. The md5 matches the index, and the comparison of the token rules out
    // a collision.
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "delete from push_token
         where tenant_id = $1 and md5(token) = md5($2::text) and token = $2 and family_id <> $3",
        [
            tx.tenant_id().into(),
            body.token.clone().into(),
            principal.family_id.into(),
        ],
    ))
    .await
    .map_err(database_error)?;
    let registered_at: TimeDateTimeWithTimeZone = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "insert into push_token (tenant_id, family_id, staff_id, token)
             values ($1, $2, $3, $4)
             on conflict (tenant_id, family_id)
             do update set token = excluded.token, staff_id = excluded.staff_id,
                           registered_at = now()
             returning registered_at",
            [
                tx.tenant_id().into(),
                principal.family_id.into(),
                principal.session.staff_id.into(),
                body.token.into(),
            ],
        ))
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!("a push token upsert returned no row");
            ApiError::Internal
        })?
        .try_get("", "registered_at")
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(PushTokenRegistrationBody::new(
        PushTokenRegistration {
            registered_at: utc_text(registered_at),
        },
        Meta::default(),
    )))
}

#[utoipa::path(
    delete,
    path = "/push-tokens/current",
    operation_id = "deletePushToken",
    tag = super::PUSH_TOKENS_TAG,
    summary = "Delete the push token of the owner app",
    description = "Deletes the FCM token that the sign-in session of the caller stored, with the alerts that were waiting for it. The app calls it when the user signs out. It is idempotent: it answers 200 also when the session has no token. It needs no permission beyond the session, and it works in a tenant in `read_only`. A session of the cookie of the back office gets 401 `E-110006`. The write is not recorded in the audit log.",
    security(("bearer" = [])),
    responses(
        (status = OK, description = "The session has no token any more.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn delete_push_token(
    principal: AppPrincipal,
    State(database): State<Database>,
) -> Result<Json<EmptySuccessBody>, Response> {
    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "delete from push_token where tenant_id = $1 and family_id = $2",
        [tx.tenant_id().into(), principal.family_id.into()],
    ))
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}
