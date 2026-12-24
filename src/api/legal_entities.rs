use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{ActiveModelTrait, EntityTrait, IntoActiveModel, Set};
use serde::Deserialize;
use serde_json::json;
use utoipa::{IntoParams, ToSchema};

use super::{
    create::{self, Created},
    envelope::{Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, IdConflictRefused, Internal, InvalidBodyOrPathRequest,
        InvalidBodyRequest, InvalidQueryRequest, NotSignedIn, PayloadTooLarge, PermissionRefused,
        TenantSettingWriteRefused, database_error, response_type,
    },
    fields::{body_uuid, display_text, path_uuid},
    json::ApiJson,
    paging::{Paging, Sort},
    principal::{AnyPrincipal, Principal},
    query::ApiQuery,
    read_only::ensure_writable,
    subscription::utc_text,
};
use crate::{
    audit::{self, Actor, Changes},
    db::{Database, TenantTx, entity::legal_entity},
    permission::Permission,
};

const NAME_MAX: usize = 200;

/// A named record that outlets point at, such as the company that holds their licences.
#[derive(serde::Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct LegalEntity {
    /// Legal entity id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca2")
    )]
    id: String,
    /// Registered name. Not unique.
    #[schema(min_length = 1, max_length = 200, examples("PT Kopi Nusantara"))]
    name: String,
    /// When the legal entity was created.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    created_at: String,
    /// When the legal entity last changed.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    updated_at: String,
}

fn legal_entity_example() -> serde_json::Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca2",
        "name": "PT Kopi Nusantara",
        "createdAt": "2026-12-19T09:00:00.000Z",
        "updatedAt": "2026-12-19T09:00:00.000Z",
    })
}

success_body!(
    pub(super) LegalEntityBody,
    "Body of a successful response that returns one legal entity.",
    LegalEntity,
    object_result(LegalEntity::name(), "The legal entity.", legal_entity_example())
);

success_body!(
    pub(super) LegalEntityListBody,
    "Body of a successful response that returns a page of legal entities.",
    Vec<LegalEntity>,
    array_result(
        LegalEntity::name(),
        "The legal entities of the page.",
        json!([legal_entity_example()])
    )
);

/// Request body of `createLegalEntity`.
#[derive(Deserialize, ToSchema)]
pub(super) struct LegalEntityCreate {
    /// Id of the new legal entity, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca2")
    )]
    id: String,
    /// Registered name. 1 to 200 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 200, examples("PT Kopi Nusantara"))]
    name: String,
}

/// Request body of `updateLegalEntity`.
#[derive(Deserialize, ToSchema)]
pub(super) struct LegalEntityUpdate {
    /// The new registered name, with the rules of `name` in `createLegalEntity`.
    #[schema(min_length = 1, max_length = 200, examples("PT Kopi Nusantara Raya"))]
    name: String,
}

/// Query of `listLegalEntities`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct LegalEntityListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many legal entities a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `name` or `createdAt`, with `-` in front for descending order. Default `name`. Legal entities with the same value come in the order of `id`.
    #[param(example = "name")]
    sort: Option<String>,
}

response_type!(
    LegalEntityMissing,
    ApiError::LegalEntityNotFound,
    "The legal entity does not exist, or belongs to another tenant (`E-180005`)."
);

impl From<legal_entity::Model> for LegalEntity {
    fn from(row: legal_entity::Model) -> Self {
        Self {
            id: row.id.to_string(),
            name: row.name,
            created_at: utc_text(row.created_at),
            updated_at: utc_text(row.updated_at),
        }
    }
}

#[utoipa::path(
    get,
    path = "/legal-entities",
    operation_id = "listLegalEntities",
    tag = super::OUTLETS_TAG,
    summary = "List the legal entities",
    description = "Returns one page of the legal entities of the tenant. It needs `outlets.view`. A legal entity belongs to the tenant, not to an outlet, so the list ignores the outlets the user works in. The order is `sort`, then `id`.",
    params(LegalEntityListQuery),
    security(("session" = []), ("bearer" = [])),
    responses(
        (status = OK, description = "A page of legal entities.", body = LegalEntityListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_legal_entities(
    principal: AnyPrincipal,
    State(database): State<Database>,
    query: Result<ApiQuery<LegalEntityListQuery>, Response>,
) -> Result<Json<LegalEntityListBody>, Response> {
    principal.require(Permission::OutletsView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let sort = Sort::parse(query.sort.as_deref())?;
    let select = sort.apply(
        legal_entity::Entity::find(),
        legal_entity::Column::Name,
        legal_entity::Column::CreatedAt,
        legal_entity::Column::Id,
    );

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(LegalEntityListBody::new(
        rows.into_iter().map(LegalEntity::from).collect(),
        paging.meta(total),
    )))
}

#[utoipa::path(
    post,
    path = "/legal-entities",
    operation_id = "createLegalEntity",
    tag = super::OUTLETS_TAG,
    summary = "Create a legal entity",
    description = "Creates a legal entity with the `id` the client made. It needs `outlets.manage`, and a user who works in some outlets only gets 403 `E-180002`, because a legal entity belongs to the tenant and not to an outlet. A tenant in `read_only` gets 403 `E-100010`. A repeat of the same `id` with the same values answers 200 with the stored legal entity and changes nothing, and the same `id` with other values answers 409 `E-100009`. The write is recorded as `legal_entity.create`.",
    request_body(
        content = LegalEntityCreate,
        description = "The new legal entity.",
        example = json!({"id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca2", "name": "PT Kopi Nusantara"}),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = CREATED, description = "The legal entity is created.", body = LegalEntityBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored legal entity is returned and nothing changed.", body = LegalEntityBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(TenantSettingWriteRefused)),
        (status = CONFLICT, response = inline(IdConflictRefused)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_legal_entity(
    principal: Principal,
    State(database): State<Database>,
    body: Result<ApiJson<LegalEntityCreate>, Response>,
) -> Result<(StatusCode, Json<LegalEntityBody>), Response> {
    principal.require(Permission::OutletsManage)?;
    principal.require_all_outlets()?;
    let ApiJson(body) = body?;
    let id = body_uuid(&body.id, "id")?;
    let name = display_text(body.name, "name", NAME_MAX)?;

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let values = json!({"name": name});
    let hash = create::hash(&values);
    let row = legal_entity::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(id),
        name: Set(name),
        create_hash: Set(Some(hash.clone())),
        ..Default::default()
    };
    let created = create::insert::<legal_entity::Entity>(&tx, id, row, &hash).await?;
    let status = match created {
        Created::New(_) => {
            audit::record(
                &tx,
                Actor::Staff(principal.session.staff_id),
                "legal_entity.create",
                "legal_entity",
                id,
                None,
                Some(values),
            )
            .await
            .map_err(database_error)?;
            StatusCode::CREATED
        }
        Created::Repeat(_) => StatusCode::OK,
    };
    tx.commit().await.map_err(database_error)?;
    Ok((
        status,
        Json(LegalEntityBody::new(
            created.into_row().into(),
            Meta::default(),
        )),
    ))
}

#[utoipa::path(
    patch,
    path = "/legal-entities/{legalEntityId}",
    operation_id = "updateLegalEntity",
    tag = super::OUTLETS_TAG,
    summary = "Rename a legal entity",
    description = "Changes the registered name. It needs `outlets.manage`, and a user who works in some outlets only gets 403 `E-180002`, because a legal entity belongs to the tenant and not to an outlet. A tenant in `read_only` gets 403 `E-100010`. A name equal to the current one changes nothing and records no audit entry. The write is recorded as `legal_entity.update`.",
    params(("legalEntityId" = String, Path, format = "uuid", description = "The legal entity.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca2")),
    request_body(
        content = LegalEntityUpdate,
        description = "The new name.",
        example = json!({"name": "PT Kopi Nusantara Raya"}),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The legal entity after the change.", body = LegalEntityBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(TenantSettingWriteRefused)),
        (status = NOT_FOUND, response = inline(LegalEntityMissing)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_legal_entity(
    principal: Principal,
    State(database): State<Database>,
    Path(legal_entity_id): Path<String>,
    body: Result<ApiJson<LegalEntityUpdate>, Response>,
) -> Result<Json<LegalEntityBody>, Response> {
    principal.require(Permission::OutletsManage)?;
    principal.require_all_outlets()?;
    let ApiJson(body) = body?;
    let id = path_uuid(&legal_entity_id, "legalEntityId")?;
    let name = display_text(body.name, "name", NAME_MAX)?;

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let row =
        create::find_locked::<legal_entity::Entity>(&tx, id, true, ApiError::LegalEntityNotFound)
            .await?;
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
                "legal_entity.update",
                "legal_entity",
                id,
            )
            .await
            .map_err(database_error)?;
        updated
    };
    tx.commit().await.map_err(database_error)?;
    Ok(Json(LegalEntityBody::new(row.into(), Meta::default())))
}
