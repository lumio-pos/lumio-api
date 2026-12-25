use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, Set, prelude::Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};

use super::{
    create::{self, CreateHash, Created},
    envelope::{Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidBodyOrPathRequest, InvalidBodyRequest,
        InvalidQueryRequest, NotSignedIn, PayloadTooLarge, PermissionRefused, StaffReadRefused,
        StaffTenantWriteRefused, database_error, invalid_field, response_examples, response_type,
    },
    fields::{body_uuid, display_text, path_uuid},
    json::ApiJson,
    paging::{Paging, SortBy},
    principal::{Principal, StaffPrincipal},
    query::ApiQuery,
    read_only::ensure_writable,
    subscription::utc_text,
    sync::change::{SyncChangeAction, SyncEntityType, stamp_tenant_wide},
};
use crate::{
    audit::{self, Changes},
    db::{
        Database, TenantTx,
        entity::{category, item},
    },
    permission::Permission,
};

pub(super) const NAME_MAX: usize = 60;

/// A group of items on the cashier grid and in the back office. It applies in every outlet.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Category {
    /// Category id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    id: String,
    /// Name shown on the grid. Unique in the tenant ignoring letter case.
    #[schema(min_length = 1, max_length = 60, examples("Drinks"))]
    name: String,
    /// Position on the cashier grid, lowest first. Categories with the same position come in the order of their names.
    #[schema(minimum = 0, examples(1))]
    sort_order: i32,
    /// False when the category is archived: hidden from the grid and kept for history.
    #[schema(examples(true))]
    is_active: bool,
    /// When the category was created.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    created_at: String,
    /// When the category last changed.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    updated_at: String,
}

// The values of a new category, as its audit entry and its create hash hold them.
pub(super) fn create_values(name: &str, sort_order: i32, is_active: bool) -> serde_json::Value {
    json!({"name": name, "sortOrder": sort_order, "isActive": is_active})
}

fn category_example() -> serde_json::Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
        "name": "Drinks",
        "sortOrder": 1,
        "isActive": true,
        "createdAt": "2026-12-20T09:00:00.000Z",
        "updatedAt": "2026-12-20T09:00:00.000Z",
    })
}

success_body!(
    pub(super) CategoryBody,
    "Body of a successful response that returns one category.",
    Category,
    object_result(Category::name(), "The category.", category_example())
);

success_body!(
    pub(super) CategoryListBody,
    "Body of a successful response that returns categories.",
    Vec<Category>,
    array_result(
        Category::name(),
        "The categories.",
        json!([category_example()])
    )
);

/// Request body of `createCategory`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct CategoryCreate {
    /// Id of the new category, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    id: String,
    /// Name of the new category. 1 to 60 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 60, examples("Drinks"))]
    name: String,
    /// Position on the grid, 0 or more.
    #[schema(minimum = 0, examples(1))]
    sort_order: i32,
    /// False creates the category archived.
    #[schema(examples(true))]
    is_active: bool,
}

/// Request body of `updateCategory`. It replaces the category, so every field is needed.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct CategoryInput {
    /// New name, with the rules of `name` in `createCategory`.
    #[schema(min_length = 1, max_length = 60, examples("Hot drinks"))]
    name: String,
    /// New position on the grid, 0 or more.
    #[schema(minimum = 0, examples(2))]
    sort_order: i32,
    /// False archives the category, which the API refuses while the category holds an active item. True turns an archived category on again.
    #[schema(examples(true))]
    is_active: bool,
}

/// Query of `listCategories`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct CategoryListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many categories a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `sortOrder` or `name`, with `-` in front for descending order. Default `sortOrder`. Categories with the same value come in the order of their names.
    #[param(example = "sortOrder")]
    sort: Option<String>,
    /// `true` lists categories that are on and `false` those that are archived. Absent lists both.
    #[param(example = true)]
    is_active: Option<bool>,
}

response_examples!(
    CreateCategoryConflict,
    "A category with this name exists (`E-210003`), or the `id` belongs to a category with other values (`E-100009`).",
    [
        (
            "nameTaken",
            "Another category has this name.",
            ApiError::CategoryNameTaken
        ),
        (
            "idConflict",
            "The `id` belongs to another category.",
            ApiError::IdConflict
        ),
    ]
);

response_examples!(
    UpdateCategoryConflict,
    "A category with this name exists (`E-210003`), or the category is archived while it holds an active item (`E-210005`).",
    [
        (
            "nameTaken",
            "Another category has this name.",
            ApiError::CategoryNameTaken
        ),
        (
            "holdsActiveItem",
            "The category holds an active item.",
            ApiError::CategoryHoldsActiveItem
        ),
    ]
);

response_type!(
    CategoryMissing,
    ApiError::CategoryNotFound,
    "The category does not exist, or belongs to another tenant (`E-210004`)."
);

impl CreateHash for category::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        Some(&self.create_hash)
    }

    fn taken() -> ApiError {
        ApiError::CategoryNameTaken
    }
}

impl From<category::Model> for Category {
    fn from(row: category::Model) -> Self {
        Self {
            id: row.id.to_string(),
            name: row.name,
            sort_order: row.sort_order,
            is_active: row.is_active,
            created_at: utc_text(row.created_at),
            updated_at: utc_text(row.updated_at),
        }
    }
}

fn sort_order_field(value: i32) -> Result<i32, Response> {
    if value < 0 {
        return Err(invalid_field(
            "sortOrder",
            "`sortOrder` is 0 or more.".to_owned(),
        ));
    }
    Ok(value)
}

#[utoipa::path(
    get,
    path = "/categories",
    operation_id = "listCategories",
    tag = super::CATALOGUE_TAG,
    summary = "List the categories of the tenant",
    description = "Returns one page of the categories of the tenant, the archived ones included unless `isActive` says otherwise. It needs `catalogue.view`. The order is `sort`, then the name. A name sorts without regard to letter case. A cashier device calls it for its staff member. The categories that it sells with come in its pull.",
    params(CategoryListQuery, StaffPrincipal),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of categories.", body = CategoryListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffReadRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_categories(
    principal: StaffPrincipal,
    State(database): State<Database>,
    query: Result<ApiQuery<CategoryListQuery>, Response>,
) -> Result<Json<CategoryListBody>, Response> {
    principal.require(Permission::CatalogueView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let sort = SortBy::parse(
        query.sort.as_deref(),
        ("sortOrder", category::Column::SortOrder),
        &[("name", category::Column::Name)],
    )?;
    let mut select = category::Entity::find();
    if let Some(is_active) = query.is_active {
        select = select.filter(category::Column::IsActive.eq(is_active));
    }
    let select = sort.apply(select, &[category::Column::Name, category::Column::Id]);

    let tx = TenantTx::begin(&database, principal.person_for_read().tenant_id)
        .await
        .map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(CategoryListBody::new(
        rows.into_iter().map(Category::from).collect(),
        paging.meta(total),
    )))
}

#[utoipa::path(
    post,
    path = "/categories",
    operation_id = "createCategory",
    tag = super::CATALOGUE_TAG,
    summary = "Create a category",
    description = "Creates a category with the `id` the client made. It needs `catalogue.manage`, and a person who works in some outlets only gets 403 `E-180002`, because a category applies in every outlet. A cashier device calls it for its staff member. A name that another category has, ignoring letter case, answers 409 `E-210003`, an archived category included. A category that is on reaches the tills at their next pull, and one that is created archived reaches none. A repeat of the same `id` with the same values answers 200 with the stored category and changes nothing, and the same `id` with other values answers 409 `E-100009`. The write is recorded as `category.create`.",
    params(StaffPrincipal),
    request_body(
        content = CategoryCreate,
        description = "The new category.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
            "name": "Drinks",
            "sortOrder": 1,
            "isActive": true,
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = CREATED, description = "The category is created.", body = CategoryBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored category is returned and nothing changed.", body = CategoryBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffTenantWriteRefused)),
        (status = CONFLICT, response = inline(CreateCategoryConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_category(
    principal: StaffPrincipal,
    State(database): State<Database>,
    body: Result<ApiJson<CategoryCreate>, Response>,
) -> Result<(StatusCode, Json<CategoryBody>), Response> {
    principal.require(Permission::CatalogueManage)?;
    let ApiJson(body) = body?;
    let id = body_uuid(&body.id, "id")?;
    let name = display_text(body.name, "name", NAME_MAX)?;
    let sort_order = sort_order_field(body.sort_order)?;

    let (tx, person) = principal
        .begin_tenant_write(&database, Permission::CatalogueManage)
        .await?;
    ensure_writable(&tx).await?;
    let values = create_values(&name, sort_order, body.is_active);
    let hash = create::hash(&values);
    let row = category::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(id),
        name: Set(name),
        sort_order: Set(sort_order),
        is_active: Set(body.is_active),
        create_hash: Set(hash.clone()),
        ..Default::default()
    };
    let (status, row) = match create::insert::<category::Entity>(&tx, id, row, &hash).await? {
        Created::New(row) => {
            audit::record(
                &tx,
                person.actor(),
                "category.create",
                "category",
                id,
                None,
                Some(values),
            )
            .await
            .map_err(database_error)?;
            // A category that is archived is in no copy of a device, so there is nothing to stamp.
            // The stamp is the last statement.
            if row.is_active {
                stamp_tenant_wide(&tx, SyncEntityType::Category, id, SyncChangeAction::Upsert)
                    .await
                    .map_err(database_error)?;
            }
            (StatusCode::CREATED, row)
        }
        Created::Repeat(row) => (StatusCode::OK, row),
    };
    tx.commit().await.map_err(database_error)?;
    Ok((status, Json(CategoryBody::new(row.into(), Meta::default()))))
}

#[utoipa::path(
    get,
    path = "/categories/{categoryId}",
    operation_id = "getCategory",
    tag = super::CATALOGUE_TAG,
    summary = "Get a category",
    description = "Returns one category, whether it is on or archived. It needs `catalogue.view`. A category that does not exist, or belongs to another tenant, answers 404 `E-210004`.",
    params(("categoryId" = String, Path, format = "uuid", description = "The category.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")),
    security(("session" = [])),
    responses(
        (status = OK, description = "The category.", body = CategoryBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = NOT_FOUND, response = inline(CategoryMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_category(
    principal: Principal,
    State(database): State<Database>,
    Path(category_id): Path<String>,
) -> Result<Json<CategoryBody>, Response> {
    principal.require(Permission::CatalogueView)?;
    let category_id = path_uuid(&category_id, "categoryId")?;
    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    let row = create::find_locked::<category::Entity>(
        &tx,
        category_id,
        false,
        ApiError::CategoryNotFound,
    )
    .await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(CategoryBody::new(row.into(), Meta::default())))
}

#[utoipa::path(
    put,
    path = "/categories/{categoryId}",
    operation_id = "updateCategory",
    tag = super::CATALOGUE_TAG,
    summary = "Replace a category or archive it",
    description = "Replaces the name, the position and the switch of the category: every field of the body is needed. There is no delete: a manager sets `isActive` to false. It needs `catalogue.manage`, and a person who works in some outlets only gets 403 `E-180002`, because a category applies in every outlet. A cashier device calls it for its staff member. Archiving a category that holds an active item answers 409 `E-210005` on `isActive`. A name that another category has, ignoring letter case, answers 409 `E-210003`, and an unknown category answers 404 `E-210004`. A change reaches the tills at their next pull: a category that is archived leaves them, and one that is turned on again returns. A body that changes nothing records no audit entry. The write is recorded as `category.update`, with the changed fields only.",
    params(
        ("categoryId" = String, Path, format = "uuid", description = "The category.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01"),
        StaffPrincipal,
    ),
    request_body(
        content = CategoryInput,
        description = "The whole category.",
        example = json!({"name": "Hot drinks", "sortOrder": 2, "isActive": true}),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = OK, description = "The category after the change.", body = CategoryBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffTenantWriteRefused)),
        (status = NOT_FOUND, response = inline(CategoryMissing)),
        (status = CONFLICT, response = inline(UpdateCategoryConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_category(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(category_id): Path<String>,
    body: Result<ApiJson<CategoryInput>, Response>,
) -> Result<Json<CategoryBody>, Response> {
    principal.require(Permission::CatalogueManage)?;
    let ApiJson(body) = body?;
    let category_id = path_uuid(&category_id, "categoryId")?;
    let name = display_text(body.name, "name", NAME_MAX)?;
    let sort_order = sort_order_field(body.sort_order)?;

    let (tx, person) = principal
        .begin_tenant_write(&database, Permission::CatalogueManage)
        .await?;
    ensure_writable(&tx).await?;
    let row =
        create::find_locked::<category::Entity>(&tx, category_id, true, ApiError::CategoryNotFound)
            .await?;

    let mut changes = Changes::default();
    let mut active = row.clone().into_active_model();
    if name != row.name {
        changes.record("name", row.name.clone(), name.clone());
        active.name = Set(name);
    }
    if sort_order != row.sort_order {
        changes.record("sortOrder", row.sort_order, sort_order);
        active.sort_order = Set(sort_order);
    }
    if body.is_active != row.is_active {
        // The row is locked, and the write of an item that names this category waits for the lock
        // or already holds a share of it, so an item that this read does not see cannot appear.
        if !body.is_active && holds_active_item(&tx, category_id).await? {
            return Err(ApiError::CategoryHoldsActiveItem.into());
        }
        changes.record("isActive", row.is_active, body.is_active);
        active.is_active = Set(body.is_active);
    }

    let category = if changes.is_empty() {
        row
    } else {
        let updated = active
            .update(&tx)
            .await
            .map_err(|error| create::name_taken(error, ApiError::CategoryNameTaken))?;
        changes
            .write(
                &tx,
                person.actor(),
                "category.update",
                "category",
                category_id,
            )
            .await
            .map_err(database_error)?;
        // A category that was archived and stays archived is in no copy of a device. The stamp is
        // the last statement.
        if row.is_active || updated.is_active {
            let action = if updated.is_active {
                SyncChangeAction::Upsert
            } else {
                SyncChangeAction::Delete
            };
            stamp_tenant_wide(&tx, SyncEntityType::Category, category_id, action)
                .await
                .map_err(database_error)?;
        }
        updated
    };
    tx.commit().await.map_err(database_error)?;
    Ok(Json(CategoryBody::new(category.into(), Meta::default())))
}

// An ingredient counts: it is in the category like any item, and a recipe may name it.
async fn holds_active_item(tx: &TenantTx, category_id: Uuid) -> Result<bool, ApiError> {
    Ok(item::Entity::find()
        .filter(item::Column::CategoryId.eq(category_id))
        .filter(item::Column::IsActive.eq(true))
        .one(tx)
        .await
        .map_err(database_error)?
        .is_some())
}
