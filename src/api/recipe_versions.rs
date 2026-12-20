use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Unchanged, ColumnTrait, EntityTrait, QueryFilter, QueryOrder,
    Set, prelude::Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema, openapi::Schema};

use super::{
    create::{self, CreateHash, Created},
    envelope::{Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, IdConflictRefused, Internal, InvalidQueryRequest,
        NotSignedIn, PayloadTooLarge, PermissionRefused, TenantSettingWriteRefused, database_error,
        invalid_field, response_examples,
    },
    fields::{body_uuid, path_uuid},
    items::{ItemMissing, is_sellable},
    json::ApiJson,
    modifier_groups::ingredients_among,
    paging::{Paging, SortBy},
    principal::Principal,
    quantity::{self, IngredientQuantity, quantities_schema},
    query::ApiQuery,
    read_only::ensure_writable,
    subscription::utc_text,
    sync::change::{SyncChangeAction, SyncEntityType, stamp_tenant_wide},
};
use crate::{
    audit::{self, Actor},
    db::{
        Database, TenantTx,
        entity::{item, recipe_line, recipe_version},
    },
    permission::Permission,
};

const LINES_MAX: usize = 100;

fn lines_of_version() -> Schema {
    quantities_schema(
        "The ingredients mixed for one unit of the item, in ascending order of `ingredientId`. Empty means the item has no recipe.",
    )
}

fn lines_of_create() -> Schema {
    quantities_schema(
        "The ingredients of the new version, at most 100. Every `ingredientId` must be an ingredient of the tenant and appear once, and every amount is above 0. An archived ingredient is accepted. Empty means the item has no recipe.",
    )
}

/// One version of the recipe of an item. A version is never changed after it is created.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct RecipeVersion {
    /// Version id. A sale line names it.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c01")
    )]
    id: String,
    /// The item this recipe belongs to.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    item_id: String,
    /// 1 for the first recipe of the item, then 1 more for each version.
    #[schema(minimum = 1, examples(1))]
    version_number: i32,
    /// The server time when the version was created.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    valid_from: String,
    #[schema(schema_with = lines_of_version)]
    lines: Vec<IngredientQuantity>,
}

fn version_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c01",
        "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
        "versionNumber": 1,
        "validFrom": "2026-12-20T09:00:00.000Z",
        "lines": [quantity::example()],
    })
}

success_body!(
    pub(super) RecipeVersionBody,
    "Body of a successful response that returns one recipe version.",
    RecipeVersion,
    object_result(
        RecipeVersion::name(),
        "The recipe version.",
        version_example()
    )
);

success_body!(
    pub(super) RecipeVersionListBody,
    "Body of a successful response that returns recipe versions.",
    Vec<RecipeVersion>,
    array_result(
        RecipeVersion::name(),
        "The recipe versions.",
        json!([version_example()])
    )
);

/// Request body of `createRecipeVersion`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct RecipeVersionCreate {
    /// Id of the new version, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c01")
    )]
    id: String,
    #[schema(schema_with = lines_of_create)]
    lines: Vec<IngredientQuantity>,
}

/// Query of `listRecipeVersions`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct RecipeVersionListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many versions a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `versionNumber`, with `-` in front for descending order. Default `-versionNumber`, so the first version of the first page is the current recipe.
    #[param(example = "-versionNumber")]
    sort: Option<String>,
}

response_examples!(
    CreateRecipeVersionInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), a path parameter is malformed (`E-100008`), a line names an ingredient twice (`E-210014`), a quantity is zero or negative (`E-210017`), or an ingredient does not exist or is not an ingredient (`E-210007`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "ingredientRepeated",
            "A line names an ingredient twice.",
            ApiError::IngredientRepeated
        ),
        (
            "quantityNotPositive",
            "A quantity is zero or negative.",
            ApiError::RecipeQuantityNotPositive
        ),
        (
            "referenceMissing",
            "An ingredient does not exist or is not an ingredient.",
            ApiError::CatalogueReferenceMissing
        ),
    ]
);

impl CreateHash for recipe_version::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        Some(&self.create_hash)
    }
}

impl RecipeVersion {
    // `lines` is in ascending order of ingredient.
    fn new(row: recipe_version::Model, lines: &[(Uuid, i64)]) -> Self {
        Self {
            id: row.id.to_string(),
            item_id: row.item_id.to_string(),
            version_number: row.version_number,
            valid_from: utc_text(row.valid_from),
            lines: lines
                .iter()
                .map(|&(ingredient_id, milli)| IngredientQuantity::new(ingredient_id, milli))
                .collect(),
        }
    }
}

/// The lines of each version, in ascending order of ingredient.
async fn lines_of(
    tx: &TenantTx,
    version_ids: Vec<Uuid>,
) -> Result<HashMap<Uuid, Vec<(Uuid, i64)>>, ApiError> {
    let rows = recipe_line::Entity::find()
        .filter(recipe_line::Column::RecipeVersionId.is_in(version_ids))
        .order_by_asc(recipe_line::Column::IngredientId)
        .all(tx)
        .await
        .map_err(database_error)?;
    let mut by_version: HashMap<Uuid, Vec<(Uuid, i64)>> = HashMap::new();
    for row in rows {
        by_version
            .entry(row.recipe_version_id)
            .or_default()
            .push((row.ingredient_id, row.quantity_milli));
    }
    Ok(by_version)
}

// The lines in the order of the body, which names a line that fails by its position.
fn lines_field(raw: &[IngredientQuantity]) -> Result<Vec<(Uuid, i64)>, Response> {
    if raw.len() > LINES_MAX {
        return Err(invalid_field(
            "lines",
            format!("`lines` holds at most {LINES_MAX} lines."),
        ));
    }
    let mut lines: Vec<(Uuid, i64)> = Vec::with_capacity(raw.len());
    for (index, line) in raw.iter().enumerate() {
        let ingredient_field = format!("lines.{index}.ingredientId");
        let ingredient_id = body_uuid(&line.ingredient_id, ingredient_field.clone())?;
        if lines.iter().any(|(id, _)| *id == ingredient_id) {
            return Err(ApiError::IngredientRepeated.into_response_in_field(ingredient_field));
        }
        let quantity_field = format!("lines.{index}.quantity");
        let milli = quantity::field(&line.quantity, quantity_field.clone())?;
        if milli <= 0 {
            return Err(ApiError::RecipeQuantityNotPositive.into_response_in_field(quantity_field));
        }
        lines.push((ingredient_id, milli));
    }
    Ok(lines)
}

#[utoipa::path(
    get,
    path = "/items/{itemId}/recipe-versions",
    operation_id = "listRecipeVersions",
    tag = super::CATALOGUE_TAG,
    summary = "List the recipe versions of an item",
    description = "Returns one page of every recipe version the item ever had, with its lines. It needs `catalogue.view`. The newest version comes first by default, so the first version of the first page is the recipe that new sales use. An item with no recipe returns an empty list. An item that does not exist, or belongs to another tenant, answers 404 `E-210009`.",
    params(
        ("itemId" = String, Path, format = "uuid", description = "The item.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01"),
        RecipeVersionListQuery,
    ),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of recipe versions.", body = RecipeVersionListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = NOT_FOUND, response = inline(ItemMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_recipe_versions(
    principal: Principal,
    State(database): State<Database>,
    Path(item_id): Path<String>,
    query: Result<ApiQuery<RecipeVersionListQuery>, Response>,
) -> Result<Json<RecipeVersionListBody>, Response> {
    principal.require(Permission::CatalogueView)?;
    let item_id = path_uuid(&item_id, "itemId")?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let sort = SortBy::parse(
        Some(query.sort.as_deref().unwrap_or("-versionNumber")),
        ("versionNumber", recipe_version::Column::VersionNumber),
        &[],
    )?;
    let select = sort.apply(
        recipe_version::Entity::find().filter(recipe_version::Column::ItemId.eq(item_id)),
        &[recipe_version::Column::Id],
    );

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    create::find_locked::<item::Entity>(&tx, item_id, false, ApiError::ItemNotFound).await?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    let mut lines = lines_of(&tx, rows.iter().map(|row| row.id).collect()).await?;
    tx.commit().await.map_err(database_error)?;
    let versions = rows
        .into_iter()
        .map(|row| {
            let version_lines = lines.remove(&row.id).unwrap_or_default();
            RecipeVersion::new(row, &version_lines)
        })
        .collect();
    Ok(Json(RecipeVersionListBody::new(
        versions,
        paging.meta(total),
    )))
}

#[utoipa::path(
    post,
    path = "/items/{itemId}/recipe-versions",
    operation_id = "createRecipeVersion",
    tag = super::CATALOGUE_TAG,
    summary = "Create a recipe version for an item",
    description = "Creates the next recipe version of the item with the `id` the client made, and makes it the recipe that new sales use, in one step. This is how a recipe is changed: a version is never edited. The version number is one above the last, and `validFrom` is the server time. It needs `recipes.manage`, and a user who works in some outlets only gets 403 `E-180002`, because a recipe applies in every outlet. An empty `lines` is allowed and means the item has no recipe, which is how a recipe is removed. A quantity of zero or below answers 400 `E-210017` on its field, an ingredient named twice answers 400 `E-210014` on the second one, and an item that does not exist or is not an ingredient answers 400 `E-210007` on its field. The item may be archived. An unknown item answers 404 `E-210009`. The item reaches the tills again at their next pull when it is on sale, because the recipe it points at changed. A repeat of the same `id` with the same lines on the same item answers 200 with the stored version and makes no new one, and the same `id` with other lines or another item answers 409 `E-100009`. The write is recorded as `recipe_version.create`.",
    params(("itemId" = String, Path, format = "uuid", description = "The item.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")),
    request_body(
        content = RecipeVersionCreate,
        description = "The new version.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c01",
            "lines": [quantity::example()],
        }),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = CREATED, description = "The version is created and is now the recipe of the item.", body = RecipeVersionBody),
        (status = OK, description = "The `id` and the lines repeat an earlier create, so the stored version is returned and nothing changed.", body = RecipeVersionBody),
        (status = BAD_REQUEST, response = inline(CreateRecipeVersionInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(TenantSettingWriteRefused)),
        (status = NOT_FOUND, response = inline(ItemMissing)),
        (status = CONFLICT, response = inline(IdConflictRefused)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_recipe_version(
    principal: Principal,
    State(database): State<Database>,
    Path(item_id): Path<String>,
    body: Result<ApiJson<RecipeVersionCreate>, Response>,
) -> Result<(StatusCode, Json<RecipeVersionBody>), Response> {
    principal.require(Permission::RecipesManage)?;
    let ApiJson(body) = body?;
    let item_id = path_uuid(&item_id, "itemId")?;
    let id = body_uuid(&body.id, "id")?;
    let lines_as_sent = lines_field(&body.lines)?;
    principal.require_all_outlets()?;
    // In ascending order, so the same set is one value for the hash, the audit and the response.
    let mut lines = lines_as_sent.clone();
    lines.sort();

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    // The item lock serialises the writers of one item, so the next number is free.
    create::find_locked::<item::Entity>(&tx, item_id, true, ApiError::ItemNotFound).await?;
    let values = json!({
        "itemId": item_id.to_string(),
        "lines": lines
            .iter()
            .map(|&(ingredient_id, milli)| {
                json!({"ingredientId": ingredient_id.to_string(), "quantity": quantity::text(milli)})
            })
            .collect::<Vec<_>>(),
    });
    let hash = create::hash(&values);
    // A repeat is answered before the ingredients are read, so it stays a repeat when an
    // ingredient has changed since.
    let (status, version, stored_lines) =
        match create::find::<recipe_version::Entity>(&tx, id, &hash).await? {
            Some(stored) => {
                let stored_lines = lines_of(&tx, vec![id])
                    .await?
                    .remove(&id)
                    .unwrap_or_default();
                (StatusCode::OK, stored, stored_lines)
            }
            None => {
                let found = ingredients_among(
                    &tx,
                    lines_as_sent
                        .iter()
                        .map(|(ingredient_id, _)| *ingredient_id)
                        .collect(),
                )
                .await?;
                if let Some(index) = lines_as_sent
                    .iter()
                    .position(|(ingredient_id, _)| !found.contains(ingredient_id))
                {
                    return Err(ApiError::CatalogueReferenceMissing
                        .into_response_in_field(format!("lines.{index}.ingredientId")));
                }
                let last = recipe_version::Entity::find()
                    .filter(recipe_version::Column::ItemId.eq(item_id))
                    .order_by_desc(recipe_version::Column::VersionNumber)
                    .one(&tx)
                    .await
                    .map_err(database_error)?;
                let new_row = recipe_version::ActiveModel {
                    tenant_id: Set(tx.tenant_id()),
                    id: Set(id),
                    item_id: Set(item_id),
                    version_number: Set(last.map_or(1, |last| last.version_number + 1)),
                    create_hash: Set(hash.clone()),
                    ..Default::default()
                };
                match create::insert::<recipe_version::Entity>(&tx, id, new_row, &hash).await? {
                    Created::New(version) => {
                        write_lines(&tx, id, &lines).await?;
                        let updated = item::ActiveModel {
                            tenant_id: Unchanged(tx.tenant_id()),
                            id: Unchanged(item_id),
                            current_recipe_version_id: Set(Some(id)),
                            ..Default::default()
                        }
                        .update(&tx)
                        .await
                        .map_err(database_error)?;
                        audit::record(
                            &tx,
                            Actor::Staff(principal.session.staff_id),
                            "recipe_version.create",
                            "recipe_version",
                            id,
                            None,
                            Some(values),
                        )
                        .await
                        .map_err(database_error)?;
                        // The item names a new version, so a till that holds it must pull it
                        // again. An ingredient or an archived item is in no copy of a device. The
                        // stamp is the last statement.
                        if is_sellable(&updated) {
                            stamp_tenant_wide(
                                &tx,
                                SyncEntityType::Item,
                                item_id,
                                SyncChangeAction::Upsert,
                            )
                            .await
                            .map_err(database_error)?;
                        }
                        (StatusCode::CREATED, version, lines)
                    }
                    Created::Repeat(stored) => {
                        let stored_lines = lines_of(&tx, vec![id])
                            .await?
                            .remove(&id)
                            .unwrap_or_default();
                        (StatusCode::OK, stored, stored_lines)
                    }
                }
            }
        };
    tx.commit().await.map_err(database_error)?;
    Ok((
        status,
        Json(RecipeVersionBody::new(
            RecipeVersion::new(version, &stored_lines),
            Meta::default(),
        )),
    ))
}

async fn write_lines(
    tx: &TenantTx,
    version_id: Uuid,
    lines: &[(Uuid, i64)],
) -> Result<(), ApiError> {
    if lines.is_empty() {
        return Ok(());
    }
    recipe_line::Entity::insert_many(lines.iter().map(|&(ingredient_id, milli)| {
        recipe_line::ActiveModel {
            tenant_id: Set(tx.tenant_id()),
            recipe_version_id: Set(version_id),
            ingredient_id: Set(ingredient_id),
            quantity_milli: Set(milli),
        }
    }))
    .exec(tx)
    .await
    .map_err(database_error)?;
    Ok(())
}
