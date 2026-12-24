use axum::{Json, extract::State, response::Response};
use sea_orm::{
    ActiveModelTrait, EntityTrait, IntoActiveModel, QuerySelect, Set, sea_query::LockType,
};
use serde::Deserialize;
use serde_json::json;
use utoipa::ToSchema;

use super::{
    envelope::{Meta, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidBodyRequest, NotSignedIn, PayloadTooLarge,
        TenantSettingWriteRefused, database_error,
    },
    fields::display_text,
    json::ApiJson,
    principal::{AnyPrincipal, Principal},
    read_only::ensure_writable,
    subscription::utc_text,
};
use crate::{
    audit::{Actor, Changes},
    db::{Database, TenantTx, entity::tenant},
    permission::Permission,
};

const NAME_MAX: usize = 100;

/// The business that holds the subscription.
#[derive(serde::Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Tenant {
    /// Tenant id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e")
    )]
    id: String,
    /// Business name. Set at sign-up from `businessName`.
    #[schema(min_length = 1, max_length = 100, examples("Warung Bu Siti"))]
    name: String,
    /// When the tenant was created.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    created_at: String,
    /// When the tenant last changed.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    updated_at: String,
}

fn tenant_example() -> serde_json::Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e",
        "name": "Warung Bu Siti",
        "createdAt": "2026-12-19T09:00:00.000Z",
        "updatedAt": "2026-12-19T09:00:00.000Z",
    })
}

success_body!(
    pub(super) TenantBody,
    "Body of a successful response that returns the tenant.",
    Tenant,
    object_result(Tenant::name(), "The tenant of the signed-in user.", tenant_example())
);

/// Request body of `updateTenant`.
#[derive(Deserialize, ToSchema)]
pub(super) struct TenantUpdate {
    /// The new business name. 1 to 100 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 100, examples("Warung Siti Jaya"))]
    name: String,
}

impl From<tenant::Model> for Tenant {
    fn from(row: tenant::Model) -> Self {
        Self {
            id: row.id.to_string(),
            name: row.name,
            created_at: utc_text(row.created_at),
            updated_at: utc_text(row.updated_at),
        }
    }
}

// The tenant of a live session always has its row, so none is a bug.
async fn load(tx: &TenantTx, lock: bool) -> Result<tenant::Model, ApiError> {
    let mut select = tenant::Entity::find_by_id(tx.tenant_id());
    if lock {
        select = select.lock(LockType::NoKeyUpdate);
    }
    select
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!(tenant_id = %tx.tenant_id(), "the tenant of a session has no row");
            ApiError::Internal
        })
}

#[utoipa::path(
    get,
    path = "/tenant",
    operation_id = "getTenant",
    tag = super::TENANT_TAG,
    summary = "Get the tenant",
    description = "Returns the business of the signed-in user. It needs no permission beyond a live session.",
    security(("session" = []), ("bearer" = [])),
    responses(
        (status = OK, description = "The tenant.", body = TenantBody),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_tenant(
    principal: AnyPrincipal,
    State(database): State<Database>,
) -> Result<Json<TenantBody>, ApiError> {
    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    let row = load(&tx, false).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(TenantBody::new(row.into(), Meta::default())))
}

#[utoipa::path(
    patch,
    path = "/tenant",
    operation_id = "updateTenant",
    tag = super::TENANT_TAG,
    summary = "Rename the tenant",
    description = "Changes the business name. It needs `outlets.manage`, and a user who works in some outlets only gets 403 `E-180002`, because the name applies in every outlet. A tenant in `read_only` gets 403 `E-100010`. A name equal to the current one changes nothing and records no audit entry. Issued invoices keep the name they were issued with. The write is recorded as `tenant.update`.",
    request_body(
        content = TenantUpdate,
        description = "The new name.",
        example = json!({"name": "Warung Siti Jaya"}),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The tenant after the change.", body = TenantBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(TenantSettingWriteRefused)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_tenant(
    principal: Principal,
    State(database): State<Database>,
    body: Result<ApiJson<TenantUpdate>, Response>,
) -> Result<Json<TenantBody>, Response> {
    principal.require(Permission::OutletsManage)?;
    principal.require_all_outlets()?;
    let ApiJson(body) = body?;
    let name = display_text(body.name, "name", NAME_MAX)?;

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let row = load(&tx, true).await?;
    let row = if row.name == name {
        row
    } else {
        let mut changes = Changes::default();
        changes.record("name", row.name.clone(), name.clone());
        let mut active = row.into_active_model();
        active.name = Set(name);
        let updated = active.update(&tx).await.map_err(database_error)?;
        changes
            .write(
                &tx,
                Actor::Staff(principal.session.staff_id),
                "tenant.update",
                "tenant",
                tx.tenant_id(),
            )
            .await
            .map_err(database_error)?;
        updated
    };
    tx.commit().await.map_err(database_error)?;
    Ok(Json(TenantBody::new(row.into(), Meta::default())))
}
