use axum::{Json, http::header::SET_COOKIE, response::IntoResponse};
use serde::Serialize;
use serde_json::{Value, json};
use utoipa::{ToSchema, openapi::Schema};

use super::{ConsoleMissing, principal::PlatformPrincipal};
use crate::{
    api::{
        cookie,
        envelope::{EmptySuccessBody, Meta, array_result, object_result, success_body},
        error::{
            ApiError, CrossSiteRequest, DatabaseUnavailable, Internal, NotSignedIn, database_error,
        },
        subscription::utc_text,
    },
    platform::{
        Console, audit,
        permission::{self, PlatformPermission},
        session,
    },
};

/// The role of a member of the Lumio staff.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformRoleRef {
    /// Role id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d02")
    )]
    pub(super) id: String,
    /// The name of the role.
    #[schema(min_length = 1, max_length = 60, examples("Finance"))]
    pub(super) name: String,
    /// True for the built-in Owner role. The console shows the staff and role pages when it is true.
    #[schema(examples(false))]
    pub(super) is_owner: bool,
}

pub(super) fn role_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d02",
        "name": "Finance",
        "isOwner": false,
    })
}

/// The signed-in member of the Lumio staff.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformSession {
    /// The staff member.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    staff_id: String,
    /// The name of the staff member, as the log shows it.
    #[schema(min_length = 1, max_length = 100, examples("Rina"))]
    name: String,
    /// The email the staff member signs in with, lowercase.
    #[schema(examples("rina@example.com"))]
    email: String,
    #[schema(schema_with = role)]
    role: PlatformRoleRef,
    #[schema(schema_with = permissions)]
    permissions: Vec<&'static str>,
    /// The value to send in the `x-csrf-token` header of every POST, PATCH and DELETE request. It belongs to this session only.
    #[schema(
        min_length = 64,
        max_length = 64,
        pattern = "^[0-9a-f]{64}$",
        examples("3f2a9c4e8b1d7f605a2c9e4b8d1f7a3c6e0b5d9f2a4c8e1b7d3f6a0c5e9b2d48")
    )]
    csrf_token: String,
    /// When the session ends if no request comes. It moves to 30 minutes after the latest request, is written at most once a minute and never passes `expiresAt`.
    #[schema(format = DateTime, examples("2026-12-24T03:30:00.000Z"))]
    idle_expires_at: String,
    /// When the session ends whatever happens: 8 hours after sign-in.
    #[schema(format = DateTime, examples("2026-12-24T11:00:00.000Z"))]
    expires_at: String,
}

fn role() -> Schema {
    object_result(
        PlatformRoleRef::name(),
        "The role of the staff member, as it is now.",
        role_example(),
    )
}

fn permissions() -> Schema {
    array_result(
        <PlatformPermission as ToSchema>::name(),
        "Every permission of the role. The Owner role lists all of them.",
        json!(["invoices.view", "invoices.mark-paid"]),
    )
}

success_body!(
    pub(super) PlatformSessionBody,
    "Body of a successful response that returns the signed-in member of the Lumio staff.",
    PlatformSession,
    object_result(
        PlatformSession::name(),
        "The signed-in staff member.",
        json!({
            "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
            "name": "Rina",
            "email": "rina@example.com",
            "role": role_example(),
            "permissions": ["invoices.view", "invoices.mark-paid"],
            "csrfToken": "3f2a9c4e8b1d7f605a2c9e4b8d1f7a3c6e0b5d9f2a4c8e1b7d3f6a0c5e9b2d48",
            "idleExpiresAt": "2026-12-24T03:30:00.000Z",
            "expiresAt": "2026-12-24T11:00:00.000Z",
        })
    )
);

impl From<session::PlatformSession> for PlatformSession {
    fn from(session: session::PlatformSession) -> Self {
        Self {
            staff_id: session.id.to_string(),
            name: session.name,
            email: session.email,
            role: PlatformRoleRef {
                id: session.role_id.to_string(),
                name: session.role_name,
                is_owner: session.is_owner,
            },
            permissions: permission::held(session.is_owner, &session.permissions),
            csrf_token: session.csrf_token,
            idle_expires_at: utc_text(session.idle_expires_at),
            expires_at: utc_text(session.expires_at),
        }
    }
}

#[utoipa::path(
    get,
    path = "/platform/auth/get-session",
    operation_id = "getPlatformSession",
    tag = crate::api::PLATFORM_TAG,
    summary = "Get the signed-in member of the Lumio staff",
    description = "Returns the staff member of the console cookie with the role and its permissions, read again on every request. Like any request with that cookie, it moves `idleExpiresAt` to 30 minutes ahead, written at most once a minute. No credential of a tenant is read here, so a request that carries one and no console cookie answers 401 `E-110006`.",
    security(("platformSession" = [])),
    responses(
        (status = OK, description = "The signed-in staff member.", body = PlatformSessionBody),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_platform_session(
    principal: PlatformPrincipal,
) -> Json<PlatformSessionBody> {
    Json(PlatformSessionBody::new(
        principal.session.into(),
        Meta::default(),
    ))
}

#[utoipa::path(
    post,
    path = "/platform/auth/sign-out",
    operation_id = "deletePlatformSession",
    tag = crate::api::PLATFORM_TAG,
    summary = "Sign out of the console",
    description = "Ends the session of the console cookie on the server and clears the cookie with `Max-Age=0`. The next request with that cookie answers `E-110006`. Another session of the same person, such as one in a second browser, stays. The log records it as `staff.sign_out`.",
    security(("platformSession" = [], "csrf" = [])),
    responses(
        (
            status = OK,
            description = "The session is ended.",
            body = EmptySuccessBody,
            headers(("set-cookie" = String, description = "The cookie, cleared: `__Host-lumio_console=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict`.")),
            example = EmptySuccessBody::ok,
        ),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn delete_platform_session(
    console: Console,
    principal: PlatformPrincipal,
) -> Result<impl IntoResponse, ApiError> {
    let tx = console.database.begin().await.map_err(database_error)?;
    let ended = session::delete(&tx, &principal.token)
        .await
        .map_err(database_error)?;
    // Another request can have ended it since the principal was read. Then this one changes
    // nothing, so it records nothing.
    if ended {
        audit::record(&tx, principal.actor(), "staff.sign_out", None)
            .await
            .map_err(database_error)?;
    }
    tx.commit().await.map_err(database_error)?;
    Ok((
        [(SET_COOKIE, cookie::CONSOLE.clear()?)],
        Json(EmptySuccessBody::ok()),
    ))
}
