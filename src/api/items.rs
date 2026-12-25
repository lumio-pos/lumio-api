use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DbErr, EntityTrait, IntoActiveModel, QueryFilter,
    QueryOrder, QuerySelect, Set, prelude::Uuid, sea_query::LockType,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{
    IntoParams, ToSchema,
    openapi::{
        ObjectBuilder, Schema, Type,
        schema::{ArrayBuilder, SchemaFormat},
    },
};

use super::{
    create::{self, CreateHash, Created},
    envelope::{Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn, PayloadTooLarge,
        StaffReadRefused, StaffTenantWriteRefused, constraint, database_error, invalid_field,
        invalid_query, response_examples, response_type,
    },
    fields::{body_uuid, display_text, path_uuid, rupiah, stored_name, text_param, uuid},
    item_photos::{ItemPhoto, photo_of, photo_of_item, photo_rows, photo_schema},
    json::ApiJson,
    paging::{Paging, SortBy},
    principal::{StaffPrincipal, require},
    query::ApiQuery,
    read_only::ensure_writable,
    shifts::MAX_AMOUNT,
    stock::{Costs, cost_field},
    subscription::utc_text,
    sync::change::{SyncChangeAction, SyncEntityType, stamp_tenant_wide_many},
};
use crate::{
    audit::{self, Changes},
    db::{
        Database, TenantTx,
        entity::{
            category, item, item_modifier_group, item_unavailable_outlet, modifier_group, outlet,
        },
    },
    permission::Permission,
    photos::PhotoUrls,
};

pub(super) mod import;

const NAME_MAX: usize = 120;
const UNIT_MAX: usize = 16;
const BARCODE_MAX: usize = 64;
pub(super) const SEARCH_MAX: usize = 120;
const BARCODE_KEY: &str = "item_tenant_id_barcode_key";
const CATEGORY_KEY: &str = "item_tenant_id_category_id_fkey";
pub(super) const GROUPS_MAX: usize = 20;

// The derive gives an array of strings no example and no `uuid` format on its items.
pub(super) fn ids_schema(
    of: &str,
    example: &str,
    description: &str,
    max_items: Option<usize>,
) -> Schema {
    ArrayBuilder::new()
        .items(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .format(Some(SchemaFormat::Custom("uuid".to_owned())))
                .pattern(Some(
                    "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
                ))
                .description(Some(format!("Id of one {of}.")))
                .examples([example]),
        )
        .max_items(max_items)
        .unique_items(true)
        .description(Some(description))
        .examples([json!([])])
        .into()
}

fn outlet_ids_schema(description: &str) -> Schema {
    ids_schema(
        "outlet",
        "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a01",
        description,
        None,
    )
}

pub(super) fn group_ids_schema(description: &str) -> Schema {
    ids_schema(
        "modifier group",
        "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
        description,
        Some(GROUPS_MAX),
    )
}

fn groups_of_item() -> Schema {
    group_ids_schema(
        "The modifier groups the item offers, in display order. An archived group stays in the list.",
    )
}

fn groups_of_create() -> Schema {
    group_ids_schema(
        "The modifier groups to offer, in display order, at most 20. Each must exist and appear once. An archived group is accepted. Absent means none.",
    )
}

fn groups_of_update() -> Schema {
    group_ids_schema(
        "The modifier groups to offer, with the rules of `modifierGroupIds` in `createItem`. Needed, because leaving it out would silently remove every group from the item.",
    )
}

fn outlets_of_item() -> Schema {
    outlet_ids_schema(
        "Outlets where the item is not sold, in ascending order of id. Empty means it is sold in every outlet.",
    )
}

fn outlets_of_create() -> Schema {
    outlet_ids_schema(
        "Outlets where the item is not sold. Each must exist and appear once. An archived outlet is accepted. Empty sells the item in every outlet.",
    )
}

fn outlets_of_update() -> Schema {
    outlet_ids_schema(
        "The outlets where the item is not sold, with the rules of `unavailableOutletIds` in `createItem`.",
    )
}

/// How a till sells an item.
///
/// - `goods`: at its `price`.
/// - `open_price`: the till asks for the price at the sale and suggests `price`, where 0 is no suggestion. Only a staff member whose role has `sales.manual-price` sells it.
/// - `pass_through`: a service that hands money on, such as a top-up, a transfer or a cash deposit into a bank account. The till asks for the amount. `price` is the fee it proposes, and the cashier may type another.
/// - `cash_withdrawal`: a service that pays cash out of the drawer for money the customer sent. The till asks for the amount. `price` is the fee it proposes, and the cashier may type another.
// The value is also the `sale_kind` column of `item`.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("goods"))]
pub(super) enum ItemSaleKind {
    Goods,
    OpenPrice,
    PassThrough,
    CashWithdrawal,
}

impl ItemSaleKind {
    const ALL: [Self; 4] = [
        Self::Goods,
        Self::OpenPrice,
        Self::PassThrough,
        Self::CashWithdrawal,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Goods => "goods",
            Self::OpenPrice => "open_price",
            Self::PassThrough => "pass_through",
            Self::CashWithdrawal => "cash_withdrawal",
        }
    }

    /// True for a service, which hands money on: it has no tax and no stock.
    pub(super) fn is_service(self) -> bool {
        matches!(self, Self::PassThrough | Self::CashWithdrawal)
    }
}

// The derive drops the example of an optional inline enum, so the schema is built here.
fn new_sale_kind() -> Schema {
    ObjectBuilder::new()
        .schema_type(Type::String)
        .enum_values(Some(ItemSaleKind::ALL.map(ItemSaleKind::name)))
        .description(Some(
            "How a till sells the item: `goods` at its `price`, `open_price` at a price typed at the sale, `pass_through` as a service that hands money on, `cash_withdrawal` as a service that pays cash out of the drawer. Absent means `goods`.",
        ))
        .examples(["goods"])
        .into()
}

/// A product or an ingredient that a tenant sells or stocks. It is sold in every outlet except the ones it is turned off in.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Item {
    /// Item id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    id: String,
    /// Name on the grid and the receipt. Not unique.
    #[schema(min_length = 1, max_length = 120, examples("Iced tea"))]
    name: String,
    /// Category of the item. Null means uncategorised.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    category_id: Option<String>,
    /// The one barcode of the item, scanned at the till: 1 to 64 printable ASCII characters without a space. Unique among the active items of the tenant, and case-sensitive. Null means none.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 64,
        pattern = "^[!-~]{1,64}$",
        examples("8991234567890")
    )]
    barcode: Option<String>,
    /// List price in whole rupiah, as the tenant types it. Whether it includes PBJT is `isTaxInclusive` of the bill settings, and the API never converts it. Null only for an ingredient.
    #[schema(required = true, format = Int64, minimum = 0, examples(8000))]
    price: Option<i64>,
    /// The cost a person typed for one unit, in rupiah with up to 4 decimals and no trailing zero. It counts in an outlet until goods are received there, and then the moving average counts. For a service it is what the supplier charges for one. `0` is known to cost nothing. Null means it is unknown, or that the caller lacks `costs.view`.
    #[schema(
        required = true,
        pattern = "^[0-9]{1,9}(\\.[0-9]{1,4})?$",
        examples("2800")
    )]
    cost_amount: Option<String>,
    /// The one unit the item is sold in, such as `pcs`. For an ingredient it is the unit of its quantities.
    #[schema(min_length = 1, max_length = 16, examples("glass"))]
    unit: String,
    /// True when the item keeps its own stock level.
    #[schema(examples(false))]
    is_stocked: bool,
    /// True when the item is an ingredient: it is hidden from the cashier grid, and only the desktop cashier pulls it.
    #[schema(examples(false))]
    is_ingredient: bool,
    /// True when PBJT applies to the item, false for goods that PBJT does not cover.
    #[schema(examples(true))]
    is_taxed: bool,
    /// False when the item is archived: not sold, and kept for history and reports.
    #[schema(examples(true))]
    is_active: bool,
    #[schema(inline)]
    sale_kind: ItemSaleKind,
    #[schema(schema_with = groups_of_item)]
    modifier_group_ids: Vec<String>,
    #[schema(schema_with = outlets_of_item)]
    unavailable_outlet_ids: Vec<String>,
    /// The recipe that new sales use. Null means the item has no recipe, and so does a version with no lines. It changes only when a recipe version is created.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c01")
    )]
    current_recipe_version_id: Option<String>,
    #[schema(required = true, schema_with = photo_schema)]
    photo: Option<ItemPhoto>,
    /// When the item was created.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    created_at: String,
    /// When the item last changed. A change of `unavailableOutletIds` or `modifierGroupIds` alone does not move it, and a new recipe version does.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    updated_at: String,
}

fn item_example() -> serde_json::Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
        "name": "Iced tea",
        "categoryId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
        "barcode": "8991234567890",
        "price": 8000,
        "costAmount": "2800",
        "unit": "glass",
        "isStocked": false,
        "isIngredient": false,
        "isTaxed": true,
        "isActive": true,
        "saleKind": "goods",
        "modifierGroupIds": ["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01"],
        "unavailableOutletIds": [],
        "currentRecipeVersionId": null,
        "photo": null,
        "createdAt": "2026-12-20T09:00:00.000Z",
        "updatedAt": "2026-12-20T09:00:00.000Z",
    })
}

success_body!(
    pub(super) ItemBody,
    "Body of a successful response that returns one item.",
    Item,
    object_result(Item::name(), "The item.", item_example())
);

success_body!(
    pub(super) ItemListBody,
    "Body of a successful response that returns items.",
    Vec<Item>,
    array_result(Item::name(), "The items.", json!([item_example()]))
);

/// Request body of `createItem`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ItemCreate {
    /// Id of the new item, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    id: String,
    /// Name of the new item. 1 to 120 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 120, examples("Iced tea"))]
    name: String,
    /// Category of the item, which must exist. Absent or null means uncategorised.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    category_id: Option<String>,
    /// The barcode, with the rules of `barcode` in `Item`. Absent or null means none.
    #[schema(
        min_length = 1,
        max_length = 64,
        pattern = "^[!-~]{1,64}$",
        examples("8991234567890")
    )]
    barcode: Option<String>,
    /// List price in whole rupiah. Absent or null is allowed only when `isIngredient` is true.
    #[schema(format = Int64, minimum = 0, maximum = 10000000000000_i64, examples(8000))]
    price: Option<i64>,
    /// The cost of one unit, with the rules of `costAmount` in `Item`. It needs `costs.view`. Absent or null means it is unknown.
    #[schema(pattern = "^[0-9]{1,9}(\\.[0-9]{1,4})?$", examples("2800"))]
    cost_amount: Option<String>,
    /// The unit, 1 to 16 characters with the rules of `name`.
    #[schema(min_length = 1, max_length = 16, examples("glass"))]
    unit: String,
    /// Whether the item keeps its own stock level.
    #[schema(examples(false))]
    is_stocked: bool,
    /// Whether the item is an ingredient. Absent means false.
    #[schema(examples(false))]
    is_ingredient: Option<bool>,
    /// Whether PBJT applies to the item. Absent means true, and false for a service.
    #[schema(examples(true))]
    is_taxed: Option<bool>,
    /// False creates the item archived.
    #[schema(examples(true))]
    is_active: bool,
    #[schema(schema_with = new_sale_kind)]
    sale_kind: Option<ItemSaleKind>,
    #[schema(schema_with = groups_of_create)]
    modifier_group_ids: Option<Vec<String>>,
    #[schema(schema_with = outlets_of_create)]
    unavailable_outlet_ids: Vec<String>,
}

/// Request body of `updateItem`. It replaces the item, so every field is needed.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ItemInput {
    /// New name, with the rules of `name` in `createItem`.
    #[schema(min_length = 1, max_length = 120, examples("Iced lemon tea"))]
    name: String,
    /// New category, which must exist. Absent or null means uncategorised.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    category_id: Option<String>,
    /// New barcode, with the rules of `barcode` in `Item`. Absent or null removes it.
    #[schema(
        min_length = 1,
        max_length = 64,
        pattern = "^[!-~]{1,64}$",
        examples("8991234567890")
    )]
    barcode: Option<String>,
    /// New list price in whole rupiah. Absent or null is allowed only when `isIngredient` is true.
    #[schema(format = Int64, minimum = 0, maximum = 10000000000000_i64, examples(9000))]
    price: Option<i64>,
    /// New cost of one unit, with the rules of `costAmount` in `Item`. It needs `costs.view`. Null means it is unknown. From a user without `costs.view`, who reads null, null keeps the stored cost.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(
        required = true,
        pattern = "^[0-9]{1,9}(\\.[0-9]{1,4})?$",
        examples("3000")
    )]
    cost_amount: Option<String>,
    /// New unit, with the rules of `unit` in `createItem`.
    #[schema(min_length = 1, max_length = 16, examples("glass"))]
    unit: String,
    /// Whether the item keeps its own stock level.
    #[schema(examples(false))]
    is_stocked: bool,
    /// Whether the item is an ingredient.
    #[schema(examples(false))]
    is_ingredient: bool,
    /// Whether PBJT applies to the item.
    #[schema(examples(true))]
    is_taxed: bool,
    /// False archives the item. True turns an archived item on again, which checks its barcode and its category again.
    #[schema(examples(true))]
    is_active: bool,
    #[schema(inline)]
    sale_kind: ItemSaleKind,
    #[schema(schema_with = groups_of_update)]
    modifier_group_ids: Vec<String>,
    #[schema(schema_with = outlets_of_update)]
    unavailable_outlet_ids: Vec<String>,
}

/// Query of `listItems`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct ItemListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many items a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `name`, `price` or `createdAt`, with `-` in front for descending order. Default `name`. Items with the same value come in the order of `id`. Items with no price come last in ascending order.
    #[param(example = "name")]
    sort: Option<String>,
    /// Only the items of this category. An unknown category lists nothing.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")]
    category_id: Option<String>,
    /// `true` lists items that are on and `false` those that are archived. Absent lists both.
    #[param(example = true)]
    is_active: Option<bool>,
    /// `true` lists ingredients and `false` the others. Absent lists both.
    #[param(example = false)]
    is_ingredient: Option<bool>,
    /// 1 to 120 characters. Lists the items whose name holds this text, ignoring letter case, and the items whose barcode is exactly this text.
    #[param(min_length = 1, max_length = 120, example = "tea")]
    search: Option<String>,
    /// Only the items with exactly this barcode. At most one of them is on, and archived items can share it. Send `isActive=true` to find the one on sale.
    #[param(example = "8991234567890")]
    barcode: Option<String>,
}

response_examples!(
    CreateItemInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), or the category, an outlet or a modifier group does not exist (`E-210007`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "referenceMissing",
            "A category, an outlet or a modifier group does not exist.",
            ApiError::CatalogueReferenceMissing
        ),
    ]
);

response_examples!(
    UpdateItemInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), a path parameter is malformed (`E-100008`), or the category, an outlet or a modifier group does not exist (`E-210007`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "referenceMissing",
            "A category, an outlet or a modifier group does not exist.",
            ApiError::CatalogueReferenceMissing
        ),
    ]
);

response_examples!(
    CreateItemConflict,
    "Another active item has the barcode (`E-210006`), the category is archived (`E-210005`), or the `id` belongs to an item with other values (`E-100009`).",
    [
        (
            "barcodeTaken",
            "Another active item has this barcode.",
            ApiError::BarcodeTaken
        ),
        (
            "categoryArchived",
            "The category is archived.",
            ApiError::CategoryHoldsActiveItem
        ),
        (
            "idConflict",
            "The `id` belongs to another item.",
            ApiError::IdConflict
        ),
    ]
);

response_examples!(
    UpdateItemConflict,
    "Another active item has the barcode (`E-210006`), or the category is archived and the item is active (`E-210005`).",
    [
        (
            "barcodeTaken",
            "Another active item has this barcode.",
            ApiError::BarcodeTaken
        ),
        (
            "categoryArchived",
            "The category is archived.",
            ApiError::CategoryHoldsActiveItem
        ),
    ]
);

response_type!(
    pub(super) ItemMissing,
    ApiError::ItemNotFound,
    "The item does not exist, or belongs to another tenant (`E-210009`)."
);

// An item insert or update that a rule of the table refuses, named by its constraint: a unique
// violation of another index would not be a taken barcode.
fn write_error(error: DbErr) -> ApiError {
    match constraint(&error).as_deref() {
        Some(BARCODE_KEY) => ApiError::BarcodeTaken,
        Some(CATEGORY_KEY) => ApiError::CatalogueReferenceMissing,
        _ => database_error(error),
    }
}

impl CreateHash for item::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        Some(&self.create_hash)
    }

    fn insert_error(error: DbErr) -> ApiError {
        write_error(error)
    }

    fn taken() -> ApiError {
        ApiError::BarcodeTaken
    }
}

impl Item {
    // `unavailable` is in ascending order of id, and `groups` in display order.
    fn new(
        row: item::Model,
        unavailable: &[Uuid],
        groups: &[Uuid],
        photo: Option<ItemPhoto>,
        costs: Costs,
    ) -> Result<Self, ApiError> {
        Ok(Self {
            id: row.id.to_string(),
            name: row.name,
            category_id: row.category_id.map(|id| id.to_string()),
            barcode: row.barcode,
            price: row.price,
            cost_amount: row.cost_e4.and_then(|e4| costs.show(e4.into())),
            unit: row.unit,
            is_stocked: row.is_stocked,
            is_ingredient: row.is_ingredient,
            is_taxed: row.is_taxed,
            is_active: row.is_active,
            sale_kind: stored_name("sale kind", &row.sale_kind)?,
            modifier_group_ids: texts(groups),
            unavailable_outlet_ids: texts(unavailable),
            current_recipe_version_id: row.current_recipe_version_id.map(|id| id.to_string()),
            photo,
            created_at: utc_text(row.created_at),
            updated_at: utc_text(row.updated_at),
        })
    }
}

/// The stored item with its outlets, groups and photo.
async fn stored_item(
    tx: &TenantTx,
    row: item::Model,
    urls: Option<&PhotoUrls>,
    costs: Costs,
) -> Result<Item, ApiError> {
    let unavailable = unavailable_outlets_of(tx, row.id).await?;
    let groups = groups_of_item_id(tx, row.id).await?;
    let photo = photo_of_item(tx, row.id, urls).await?;
    Item::new(row, &unavailable, &groups, photo, costs)
}

/// The fields of an item that passed every check that needs no read, in the form that is stored.
struct Fields {
    name: String,
    category_id: Option<Uuid>,
    barcode: Option<String>,
    price: Option<i64>,
    cost_e4: Option<i64>,
    unit: String,
    is_stocked: bool,
    is_ingredient: bool,
    is_taxed: bool,
    is_active: bool,
    sale_kind: ItemSaleKind,
    // In the order of the body, which is the display order.
    modifier_group_ids: Vec<Uuid>,
    // In ascending order, so the same set is one value for the hash, the audit and the response.
    unavailable_outlet_ids: Vec<Uuid>,
    // As the body sent them, so a missing outlet is named by its position in the body.
    outlet_ids_as_sent: Vec<Uuid>,
}

fn barcode_field(raw: String, field: impl Into<Cow<'static, str>>) -> Result<String, Response> {
    if (1..=BARCODE_MAX).contains(&raw.len()) && raw.chars().all(|c| c.is_ascii_graphic()) {
        Ok(raw)
    } else {
        Err(invalid_field(
            field,
            format!("`barcode` is 1 to {BARCODE_MAX} printable ASCII characters, with no space."),
        ))
    }
}

fn price_field(price: Option<i64>, is_ingredient: bool) -> Result<Option<i64>, Response> {
    let price = price
        .map(|price| rupiah(price, 0..=MAX_AMOUNT, "price"))
        .transpose()?;
    match price {
        None if !is_ingredient => Err(invalid_field(
            "price",
            "`price` is needed unless `isIngredient` is true.".to_owned(),
        )),
        price => Ok(price),
    }
}

fn typed_cost_field(raw: String, field: impl Into<Cow<'static, str>>) -> Result<i64, Response> {
    let field = field.into();
    let cost_e4 = cost_field(&raw, field.clone())?;
    if cost_e4 < 0 {
        return Err(invalid_field(
            field,
            "`costAmount` is 0 or more.".to_owned(),
        ));
    }
    Ok(cost_e4)
}

// The ids of the list `field` in the order of the body, each once.
pub(super) fn ids_field(raw: &[String], field: &'static str) -> Result<Vec<Uuid>, Response> {
    let mut ids = Vec::with_capacity(raw.len());
    for (position, text) in raw.iter().enumerate() {
        let id = uuid(text).ok_or_else(|| {
            invalid_field(
                format!("{field}.{position}"),
                format!("`{field}` holds UUIDs."),
            )
        })?;
        ids.push(id);
    }
    let mut sorted = ids.clone();
    sorted.sort();
    if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(invalid_field(
            field,
            format!("`{field}` holds each id once."),
        ));
    }
    Ok(ids)
}

fn group_ids_field(raw: &[String]) -> Result<Vec<Uuid>, Response> {
    if raw.len() > GROUPS_MAX {
        return Err(invalid_field(
            "modifierGroupIds",
            format!("`modifierGroupIds` holds at most {GROUPS_MAX} groups."),
        ));
    }
    ids_field(raw, "modifierGroupIds")
}

// The first flag that is on although the item is a service.
fn service_flag(fields: &Fields) -> Option<&'static str> {
    if !fields.sale_kind.is_service() {
        return None;
    }
    [
        ("isTaxed", fields.is_taxed),
        ("isStocked", fields.is_stocked),
        ("isIngredient", fields.is_ingredient),
    ]
    .into_iter()
    .find_map(|(field, on)| on.then_some(field))
}

impl From<ItemCreate> for ItemInput {
    fn from(body: ItemCreate) -> Self {
        let sale_kind = body.sale_kind.unwrap_or(ItemSaleKind::Goods);
        Self {
            name: body.name,
            category_id: body.category_id,
            barcode: body.barcode,
            price: body.price,
            cost_amount: body.cost_amount,
            unit: body.unit,
            is_stocked: body.is_stocked,
            is_ingredient: body.is_ingredient.unwrap_or(false),
            is_taxed: body.is_taxed.unwrap_or(!sale_kind.is_service()),
            is_active: body.is_active,
            sale_kind,
            modifier_group_ids: body.modifier_group_ids.unwrap_or_default(),
            unavailable_outlet_ids: body.unavailable_outlet_ids,
        }
    }
}

impl ItemInput {
    fn check(self) -> Result<Fields, Response> {
        let name = display_text(self.name, "name", NAME_MAX)?;
        let category_id = self
            .category_id
            .as_deref()
            .map(|id| body_uuid(id, "categoryId"))
            .transpose()?;
        let barcode = self
            .barcode
            .map(|raw| barcode_field(raw, "barcode"))
            .transpose()?;
        let price = price_field(self.price, self.is_ingredient)?;
        let cost_e4 = self
            .cost_amount
            .map(|raw| typed_cost_field(raw, "costAmount"))
            .transpose()?;
        let unit = display_text(self.unit, "unit", UNIT_MAX)?;
        let modifier_group_ids = group_ids_field(&self.modifier_group_ids)?;
        let outlet_ids_as_sent = ids_field(&self.unavailable_outlet_ids, "unavailableOutletIds")?;
        let mut unavailable_outlet_ids = outlet_ids_as_sent.clone();
        unavailable_outlet_ids.sort();
        let fields = Fields {
            name,
            category_id,
            barcode,
            price,
            cost_e4,
            unit,
            is_stocked: self.is_stocked,
            is_ingredient: self.is_ingredient,
            is_taxed: self.is_taxed,
            is_active: self.is_active,
            sale_kind: self.sale_kind,
            modifier_group_ids,
            unavailable_outlet_ids,
            outlet_ids_as_sent,
        };
        match service_flag(&fields) {
            Some(field) => Err(invalid_field(
                field,
                format!("`{field}` is false for a service."),
            )),
            None => Ok(fields),
        }
    }
}

impl Fields {
    // The one form of the values of an item, which the hash of a create and the audit entry of
    // its `after` both use. It holds no cost, because `audit.view` does not need `costs.view`.
    fn values(&self) -> serde_json::Value {
        let mut values = json!({
            "name": self.name,
            "categoryId": self.category_id.map(|id| id.to_string()),
            "barcode": self.barcode,
            "price": self.price,
            "unit": self.unit,
            "isStocked": self.is_stocked,
            "isIngredient": self.is_ingredient,
            "isTaxed": self.is_taxed,
            "isActive": self.is_active,
            "modifierGroupIds": texts(&self.modifier_group_ids),
            "unavailableOutletIds": texts(&self.unavailable_outlet_ids),
        });
        // Left out for goods, so a create that was stored before the kind existed hashes the same.
        if !matches!(self.sale_kind, ItemSaleKind::Goods) {
            values["saleKind"] = json!(self.sale_kind.name());
        }
        values
    }

    fn create_hash(&self) -> Vec<u8> {
        let mut hashed = self.values();
        // Left out when it is unknown, as `saleKind` is for goods.
        if let Some(cost_e4) = self.cost_e4 {
            hashed["costAmount"] = json!(cost_e4);
        }
        create::hash(&hashed)
    }
}

fn new_row(tx: &TenantTx, id: Uuid, fields: &Fields) -> item::ActiveModel {
    item::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(id),
        category_id: Set(fields.category_id),
        name: Set(fields.name.clone()),
        barcode: Set(fields.barcode.clone()),
        price: Set(fields.price),
        cost_e4: Set(fields.cost_e4),
        unit: Set(fields.unit.clone()),
        is_stocked: Set(fields.is_stocked),
        is_ingredient: Set(fields.is_ingredient),
        is_taxed: Set(fields.is_taxed),
        is_active: Set(fields.is_active),
        sale_kind: Set(fields.sale_kind.name().to_owned()),
        create_hash: Set(fields.create_hash()),
        ..Default::default()
    }
}

/// What an update of an item changes in its own columns.
fn column_changes(row: &item::Model, fields: &Fields) -> (Changes, item::ActiveModel) {
    let mut changes = Changes::default();
    let mut active = row.clone().into_active_model();
    if fields.name != row.name {
        changes.record("name", row.name.clone(), fields.name.clone());
        active.name = Set(fields.name.clone());
    }
    if fields.category_id != row.category_id {
        changes.record(
            "categoryId",
            row.category_id.map(|id| id.to_string()),
            fields.category_id.map(|id| id.to_string()),
        );
        active.category_id = Set(fields.category_id);
    }
    if fields.barcode != row.barcode {
        changes.record("barcode", row.barcode.clone(), fields.barcode.clone());
        active.barcode = Set(fields.barcode.clone());
    }
    if fields.price != row.price {
        changes.record("price", row.price, fields.price);
        active.price = Set(fields.price);
    }
    if fields.unit != row.unit {
        changes.record("unit", row.unit.clone(), fields.unit.clone());
        active.unit = Set(fields.unit.clone());
    }
    if fields.is_stocked != row.is_stocked {
        changes.record("isStocked", row.is_stocked, fields.is_stocked);
        active.is_stocked = Set(fields.is_stocked);
    }
    if fields.is_ingredient != row.is_ingredient {
        changes.record("isIngredient", row.is_ingredient, fields.is_ingredient);
        active.is_ingredient = Set(fields.is_ingredient);
    }
    if fields.is_taxed != row.is_taxed {
        changes.record("isTaxed", row.is_taxed, fields.is_taxed);
        active.is_taxed = Set(fields.is_taxed);
    }
    if fields.is_active != row.is_active {
        changes.record("isActive", row.is_active, fields.is_active);
        active.is_active = Set(fields.is_active);
    }
    let sale_kind = fields.sale_kind.name();
    if sale_kind != row.sale_kind {
        changes.record("saleKind", row.sale_kind.clone(), sale_kind);
        active.sale_kind = Set(sale_kind.to_owned());
    }
    if fields.cost_e4 != row.cost_e4 {
        changes.record("isCostChanged", false, true);
        active.cost_e4 = Set(fields.cost_e4);
    }
    (changes, active)
}

fn texts(ids: &[Uuid]) -> Vec<String> {
    ids.iter().map(Uuid::to_string).collect()
}

// A till pulls an item that is on sale, and an ingredient is never on sale.
pub(super) fn is_sellable(row: &item::Model) -> bool {
    row.is_active && !row.is_ingredient
}

fn is_active_ingredient(row: &item::Model) -> bool {
    row.is_active && row.is_ingredient
}

/// What a write of an item stamps: the item when it was or is on sale, and the ingredient when it
/// was or is one that is on. A row that was and stays neither is in no copy of a device. `before`
/// is None for a new row.
pub(super) fn stamps_of(
    before: Option<&item::Model>,
    after: &item::Model,
) -> Vec<(SyncEntityType, Uuid, SyncChangeAction)> {
    [
        (
            SyncEntityType::Item,
            before.is_some_and(is_sellable),
            is_sellable(after),
        ),
        (
            SyncEntityType::Ingredient,
            before.is_some_and(is_active_ingredient),
            is_active_ingredient(after),
        ),
    ]
    .into_iter()
    .filter(|&(_, was_held, is_held)| was_held || is_held)
    .map(|(entity, _, is_held)| {
        let action = if is_held {
            SyncChangeAction::Upsert
        } else {
            SyncChangeAction::Delete
        };
        (entity, after.id, action)
    })
    .collect()
}

/// Reads the category of an item `FOR SHARE`, before the item is locked. An archive of the
/// category takes the category lock first, so it waits for this write or this write waits for it,
/// and an archived category never ends up with an active item. A category that does not exist is
/// `E-210007` on `categoryId`, and an archived one is `E-210005` on `categoryId` while the item
/// would be active.
async fn check_category(
    tx: &TenantTx,
    category_id: Option<Uuid>,
    is_active: bool,
) -> Result<(), Response> {
    let Some(category_id) = category_id else {
        return Ok(());
    };
    let category = category::Entity::find_by_id((tx.tenant_id(), category_id))
        .lock(LockType::Share)
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| ApiError::CatalogueReferenceMissing.into_response_in_field("categoryId"))?;
    if is_active && !category.is_active {
        return Err(ApiError::CategoryHoldsActiveItem.into_response_in_field("categoryId"));
    }
    Ok(())
}

/// Checks that every outlet of the list exists in the tenant, with the list in the order of the
/// body, so the error names the position the client sent. An archived outlet counts: it is still
/// an outlet, and a body that a client read back must not fail.
async fn check_outlets(tx: &TenantTx, outlet_ids: &[Uuid]) -> Result<(), Response> {
    if outlet_ids.is_empty() {
        return Ok(());
    }
    let found =
        create::existing_ids(tx, outlet::Entity::find(), outlet::Column::Id, outlet_ids).await?;
    match outlet_ids.iter().position(|id| !found.contains(id)) {
        None => Ok(()),
        Some(position) => Err(ApiError::CatalogueReferenceMissing
            .into_response_in_field(format!("unavailableOutletIds.{position}"))),
    }
}

/// Checks that every modifier group of the list exists in the tenant, with the list in the order
/// of the body, so the error names the position the client sent. An archived group counts: it is
/// still a group, and a body that a client read back must not fail.
async fn check_groups(tx: &TenantTx, group_ids: &[Uuid]) -> Result<(), Response> {
    if group_ids.is_empty() {
        return Ok(());
    }
    let found = create::existing_ids(
        tx,
        modifier_group::Entity::find(),
        modifier_group::Column::Id,
        group_ids,
    )
    .await?;
    match group_ids.iter().position(|id| !found.contains(id)) {
        None => Ok(()),
        Some(position) => Err(ApiError::CatalogueReferenceMissing
            .into_response_in_field(format!("modifierGroupIds.{position}"))),
    }
}

/// The ids among `ingredient_ids` that are items of the tenant with `isIngredient` true. An
/// archived ingredient counts, so a body that a client read back does not fail on it.
pub(super) async fn ingredients_among(
    tx: &TenantTx,
    ingredient_ids: &[Uuid],
) -> Result<HashSet<Uuid>, ApiError> {
    create::existing_ids(
        tx,
        item::Entity::find().filter(item::Column::IsIngredient.eq(true)),
        item::Column::Id,
        ingredient_ids,
    )
    .await
}

/// The modifier groups of each of the items, in display order.
pub(super) async fn groups_of_items(
    tx: &TenantTx,
    item_ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<Uuid>>, ApiError> {
    let rows = item_modifier_group::Entity::find()
        .filter(item_modifier_group::Column::ItemId.is_in(item_ids.iter().copied()))
        .order_by_asc(item_modifier_group::Column::Position)
        .all(tx)
        .await
        .map_err(database_error)?;
    let mut by_item: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for row in rows {
        by_item
            .entry(row.item_id)
            .or_default()
            .push(row.modifier_group_id);
    }
    Ok(by_item)
}

/// The modifier groups of one item, in display order.
async fn groups_of_item_id(tx: &TenantTx, item_id: Uuid) -> Result<Vec<Uuid>, ApiError> {
    Ok(groups_of_items(tx, &[item_id])
        .await?
        .remove(&item_id)
        .unwrap_or_default())
}

async fn add_groups(tx: &TenantTx, item_id: Uuid, group_ids: &[Uuid]) -> Result<(), ApiError> {
    if group_ids.is_empty() {
        return Ok(());
    }
    item_modifier_group::Entity::insert_many(group_ids.iter().enumerate().map(
        |(position, group_id)| item_modifier_group::ActiveModel {
            tenant_id: Set(tx.tenant_id()),
            item_id: Set(item_id),
            modifier_group_id: Set(*group_id),
            position: Set(position as i16),
        },
    ))
    .exec(tx)
    .await
    .map_err(database_error)?;
    Ok(())
}

/// The outlets where each of the items is not sold, in ascending order of id.
async fn unavailable_outlets(
    tx: &TenantTx,
    item_ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<Uuid>>, ApiError> {
    let rows = item_unavailable_outlet::Entity::find()
        .filter(item_unavailable_outlet::Column::ItemId.is_in(item_ids.iter().copied()))
        .order_by_asc(item_unavailable_outlet::Column::OutletId)
        .all(tx)
        .await
        .map_err(database_error)?;
    let mut by_item: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for row in rows {
        by_item.entry(row.item_id).or_default().push(row.outlet_id);
    }
    Ok(by_item)
}

/// The outlets where one item is not sold, in ascending order of id.
async fn unavailable_outlets_of(tx: &TenantTx, item_id: Uuid) -> Result<Vec<Uuid>, ApiError> {
    Ok(unavailable_outlets(tx, &[item_id])
        .await?
        .remove(&item_id)
        .unwrap_or_default())
}

async fn add_unavailable_outlets(
    tx: &TenantTx,
    item_id: Uuid,
    outlet_ids: &[Uuid],
) -> Result<(), ApiError> {
    if outlet_ids.is_empty() {
        return Ok(());
    }
    item_unavailable_outlet::Entity::insert_many(outlet_ids.iter().map(|outlet_id| {
        item_unavailable_outlet::ActiveModel {
            tenant_id: Set(tx.tenant_id()),
            item_id: Set(item_id),
            outlet_id: Set(*outlet_id),
        }
    }))
    .exec(tx)
    .await
    .map_err(database_error)?;
    Ok(())
}

// A `LIKE` pattern that matches the text anywhere, with the three characters that `LIKE` reads
// taken literally. It leans on the backslash being the default escape of PostgreSQL, because
// sea-query writes an explicit `ESCAPE` after `ILIKE` in a form PostgreSQL refuses.
pub(super) fn contains_pattern(text: &str) -> String {
    let mut pattern = String::with_capacity(text.len() + 2);
    pattern.push('%');
    for c in text.chars() {
        if matches!(c, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

#[utoipa::path(
    get,
    path = "/items",
    operation_id = "listItems",
    tag = super::CATALOGUE_TAG,
    summary = "List the items of the tenant",
    description = "Returns one page of the items of the tenant, the archived ones and the ingredients included unless a filter says otherwise. It needs `catalogue.view`. The order is `sort`, then `id`. `search` finds a part of a name and a whole barcode, and `barcode` finds one barcode. A `categoryId` that no category has lists nothing. A cashier device calls it for its staff member. The items that it sells come in its pull.",
    params(ItemListQuery, StaffPrincipal),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of items.", body = ItemListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffReadRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_items(
    principal: StaffPrincipal,
    State(database): State<Database>,
    State(urls): State<Option<PhotoUrls>>,
    query: Result<ApiQuery<ItemListQuery>, Response>,
) -> Result<Json<ItemListBody>, Response> {
    principal.require(Permission::CatalogueView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let sort = SortBy::parse(
        query.sort.as_deref(),
        ("name", item::Column::Name),
        &[
            ("price", item::Column::Price),
            ("createdAt", item::Column::CreatedAt),
        ],
    )?;
    let mut select = item::Entity::find();
    if let Some(category_id) = &query.category_id {
        let category_id = uuid(category_id)
            .ok_or_else(|| invalid_query("categoryId", "`categoryId` is not a UUID.".to_owned()))?;
        select = select.filter(item::Column::CategoryId.eq(category_id));
    }
    if let Some(is_active) = query.is_active {
        select = select.filter(item::Column::IsActive.eq(is_active));
    }
    if let Some(is_ingredient) = query.is_ingredient {
        select = select.filter(item::Column::IsIngredient.eq(is_ingredient));
    }
    if let Some(barcode) = text_param(query.barcode.as_deref(), "barcode")? {
        select = select.filter(item::Column::Barcode.eq(barcode));
    }
    if let Some(search) = text_param(query.search.as_deref(), "search")? {
        if !(1..=SEARCH_MAX).contains(&search.chars().count()) {
            return Err(invalid_query(
                "search",
                format!("`search` is 1 to {SEARCH_MAX} characters."),
            ));
        }
        select = select.filter(
            Condition::any()
                .add(item::Column::Name.ilike(contains_pattern(search)))
                .add(item::Column::Barcode.eq(search)),
        );
    }
    let select = sort.apply(select, &[item::Column::Id]);

    let person = principal.person_for_read();
    let tx = TenantTx::begin(&database, person.tenant_id)
        .await
        .map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let mut unavailable = unavailable_outlets(&tx, &ids).await?;
    let mut groups = groups_of_items(&tx, &ids).await?;
    let photos = photo_rows(&tx, &ids).await?;
    tx.commit().await.map_err(database_error)?;
    let costs = Costs::of(person);
    let items = rows
        .into_iter()
        .map(|row| {
            let outlets = unavailable.remove(&row.id).unwrap_or_default();
            let item_groups = groups.remove(&row.id).unwrap_or_default();
            let photo = photo_of(photos.get(&row.id), urls.as_ref())?;
            Item::new(row, &outlets, &item_groups, photo, costs)
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    Ok(Json(ItemListBody::new(items, paging.meta(total))))
}

#[utoipa::path(
    post,
    path = "/items",
    operation_id = "createItem",
    tag = super::CATALOGUE_TAG,
    summary = "Create an item",
    description = "Creates an item with the `id` the client made. It needs `catalogue.manage`, and a person who works in some outlets only gets 403 `E-180002`, because an item applies in every outlet. A cashier device calls it for its staff member. A `price` that is null while `isIngredient` is false answers 400 `E-100005` on `price`. A `saleKind` of `pass_through` or `cash_withdrawal` is a service, and `isTaxed`, `isStocked` or `isIngredient` true on it answers 400 `E-100005` on that field. A `costAmount` needs `costs.view` too: without it any value answers 403 `E-110011`, and a value below 0 answers 400 `E-100005` on `costAmount`. A category, an outlet or a modifier group that does not exist answers 400 `E-210007` on the field that names it, and an archived category answers 409 `E-210005` on `categoryId` while the item is active. A barcode that another active item has answers 409 `E-210006`, and an archived item never blocks a barcode. An item that is on sale reaches the tills of every outlet except the ones in `unavailableOutletIds` at their next pull. An archived item and an item turned off everywhere reach none, and an ingredient that is on reaches the desktop cashier only. A repeat of the same `id` with the same values answers 200 with the stored item and changes nothing, and the same `id` with other values answers 409 `E-100009`. `modifierGroupIds` lists the modifier groups the item offers, at most 20, in display order, and may be left out for none. An archived group is accepted. The write is recorded as `item.create`, without the cost.",
    params(StaffPrincipal),
    request_body(
        content = ItemCreate,
        description = "The new item.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
            "name": "Iced tea",
            "categoryId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
            "barcode": "8991234567890",
            "price": 8000,
            "costAmount": "2800",
            "unit": "glass",
            "isStocked": false,
            "isActive": true,
            "saleKind": "goods",
            "modifierGroupIds": ["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01"],
            "unavailableOutletIds": [],
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = CREATED, description = "The item is created.", body = ItemBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored item is returned and nothing changed.", body = ItemBody),
        (status = BAD_REQUEST, response = inline(CreateItemInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffTenantWriteRefused)),
        (status = CONFLICT, response = inline(CreateItemConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_item(
    principal: StaffPrincipal,
    State(database): State<Database>,
    State(urls): State<Option<PhotoUrls>>,
    body: Result<ApiJson<ItemCreate>, Response>,
) -> Result<(StatusCode, Json<ItemBody>), Response> {
    principal.require(Permission::CatalogueManage)?;
    let ApiJson(body) = body?;
    if body.cost_amount.is_some() {
        principal.require(Permission::CostsView)?;
    }
    let id = body_uuid(&body.id, "id")?;
    let fields = ItemInput::from(body).check()?;

    let (tx, person) = principal
        .begin_tenant_write(&database, Permission::CatalogueManage)
        .await?;
    if fields.cost_e4.is_some() {
        require(&person, Permission::CostsView)?;
    }
    let costs = Costs::of(&person);
    ensure_writable(&tx).await?;
    let hash = fields.create_hash();
    // A repeat is answered before the category, the outlets and the groups are checked, so it
    // stays a repeat when the item was archived, or its category, since.
    let (status, item) = match create::find::<item::Entity>(&tx, id, &hash).await? {
        Some(stored) => (
            StatusCode::OK,
            stored_item(&tx, stored, urls.as_ref(), costs).await?,
        ),
        None => {
            // The category before the item, as in `updateItem`.
            check_category(&tx, fields.category_id, fields.is_active).await?;
            check_outlets(&tx, &fields.outlet_ids_as_sent).await?;
            check_groups(&tx, &fields.modifier_group_ids).await?;
            let row = new_row(&tx, id, &fields);
            match create::insert::<item::Entity>(&tx, id, row, &hash).await? {
                Created::New(row) => {
                    add_unavailable_outlets(&tx, id, &fields.unavailable_outlet_ids).await?;
                    add_groups(&tx, id, &fields.modifier_group_ids).await?;
                    audit::record(
                        &tx,
                        person.actor(),
                        "item.create",
                        "item",
                        id,
                        None,
                        Some(fields.values()),
                    )
                    .await
                    .map_err(database_error)?;
                    // The stamp is the last statement.
                    stamp_tenant_wide_many(&tx, &stamps_of(None, &row))
                        .await
                        .map_err(database_error)?;
                    let item = Item::new(
                        row,
                        &fields.unavailable_outlet_ids,
                        &fields.modifier_group_ids,
                        None,
                        costs,
                    )?;
                    (StatusCode::CREATED, item)
                }
                // Two first tries at once: the other one won the insert.
                Created::Repeat(row) => (
                    StatusCode::OK,
                    stored_item(&tx, row, urls.as_ref(), costs).await?,
                ),
            }
        }
    };
    tx.commit().await.map_err(database_error)?;
    Ok((status, Json(ItemBody::new(item, Meta::default()))))
}

#[utoipa::path(
    get,
    path = "/items/{itemId}",
    operation_id = "getItem",
    tag = super::CATALOGUE_TAG,
    summary = "Get an item",
    description = "Returns one item, whether it is on, archived or an ingredient. It needs `catalogue.view`. An item that does not exist, or belongs to another tenant, answers 404 `E-210009`. A cashier device calls it for its staff member.",
    params(
        ("itemId" = String, Path, format = "uuid", description = "The item.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01"),
        StaffPrincipal,
    ),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "The item.", body = ItemBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffReadRefused)),
        (status = NOT_FOUND, response = inline(ItemMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_item(
    principal: StaffPrincipal,
    State(database): State<Database>,
    State(urls): State<Option<PhotoUrls>>,
    Path(item_id): Path<String>,
) -> Result<Json<ItemBody>, Response> {
    principal.require(Permission::CatalogueView)?;
    let item_id = path_uuid(&item_id, "itemId")?;
    let person = principal.person_for_read();
    let tx = TenantTx::begin(&database, person.tenant_id)
        .await
        .map_err(database_error)?;
    let row =
        create::find_locked::<item::Entity>(&tx, item_id, false, ApiError::ItemNotFound).await?;
    let item = stored_item(&tx, row, urls.as_ref(), Costs::of(person)).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(ItemBody::new(item, Meta::default())))
}

#[utoipa::path(
    put,
    path = "/items/{itemId}",
    operation_id = "updateItem",
    tag = super::CATALOGUE_TAG,
    summary = "Replace an item or archive it",
    description = "Replaces the fields of the item: every field of the body is needed, and a field that can be null counts as null when it is left out. There is no delete: a manager sets `isActive` to false. It needs `catalogue.manage`, and a person who works in some outlets only gets 403 `E-180002`, because an item applies in every outlet. A cashier device calls it for its staff member. The checks of `createItem` apply, except that `modifierGroupIds`, `saleKind` and `costAmount` are needed: leaving one out answers 400 `E-100005` on the body, so a client that does not know the field cannot remove the groups of an item, turn a service into goods or clear the cost by mistake. A `costAmount` of null makes the cost unknown, but from a person without `costs.view`, who reads null, it keeps the stored cost. A new cost counts from the next sale and changes no sale that is stored. Turning an archived item on again checks its barcode and its category again. An unknown item answers 404 `E-210009`, but the category is checked first, so an unknown item sent with a category that does not exist or is archived answers 400 `E-210007` or 409 `E-210005` instead. A change reaches the tills at their next pull: an item that is archived, made an ingredient or turned off in an outlet leaves the tills it was on, and one that is turned on again or made available returns. A new list of `modifierGroupIds`, or the same groups in another order, reaches them too. The recipe of the item is not part of the body: `createRecipeVersion` changes it. A sale that a till made offline with the old price is still accepted. A body that changes nothing records no audit entry. The write is recorded as `item.update`, with the changed fields only, so a change of the price records the old and the new price. A change of the cost records `isCostChanged` and no amount. A change of an ingredient, its cost included, reaches the desktop cashier, and one that is archived or made an item on sale leaves it. The Android cashier gets no cost and no ingredient.",
    params(
        ("itemId" = String, Path, format = "uuid", description = "The item.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01"),
        StaffPrincipal,
    ),
    request_body(
        content = ItemInput,
        description = "The whole item.",
        example = json!({
            "name": "Iced lemon tea",
            "categoryId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
            "barcode": "8991234567890",
            "price": 9000,
            "costAmount": "3000",
            "unit": "glass",
            "isStocked": false,
            "isIngredient": false,
            "isTaxed": true,
            "isActive": true,
            "saleKind": "goods",
            "modifierGroupIds": ["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01"],
            "unavailableOutletIds": [],
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = OK, description = "The item after the change.", body = ItemBody),
        (status = BAD_REQUEST, response = inline(UpdateItemInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffTenantWriteRefused)),
        (status = NOT_FOUND, response = inline(ItemMissing)),
        (status = CONFLICT, response = inline(UpdateItemConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_item(
    principal: StaffPrincipal,
    State(database): State<Database>,
    State(urls): State<Option<PhotoUrls>>,
    Path(item_id): Path<String>,
    body: Result<ApiJson<ItemInput>, Response>,
) -> Result<Json<ItemBody>, Response> {
    principal.require(Permission::CatalogueManage)?;
    let ApiJson(body) = body?;
    if body.cost_amount.is_some() {
        principal.require(Permission::CostsView)?;
    }
    let item_id = path_uuid(&item_id, "itemId")?;
    let mut fields = body.check()?;

    let (tx, person) = principal
        .begin_tenant_write(&database, Permission::CatalogueManage)
        .await?;
    if fields.cost_e4.is_some() {
        require(&person, Permission::CostsView)?;
    }
    ensure_writable(&tx).await?;
    // The category before the item, and the counter last, as in every writer of the catalogue.
    check_category(&tx, fields.category_id, fields.is_active).await?;
    let row =
        create::find_locked::<item::Entity>(&tx, item_id, true, ApiError::ItemNotFound).await?;
    check_outlets(&tx, &fields.outlet_ids_as_sent).await?;
    check_groups(&tx, &fields.modifier_group_ids).await?;
    let before_outlets = unavailable_outlets_of(&tx, item_id).await?;
    let before_groups = groups_of_item_id(&tx, item_id).await?;

    // A caller without `costs.view` reads null, so its null does not mean unknown.
    if require(&person, Permission::CostsView).is_err() {
        fields.cost_e4 = row.cost_e4;
    }
    let (mut changes, active) = column_changes(&row, &fields);
    if fields.modifier_group_ids != before_groups {
        changes.record(
            "modifierGroupIds",
            texts(&before_groups),
            texts(&fields.modifier_group_ids),
        );
    }
    if fields.unavailable_outlet_ids != before_outlets {
        changes.record(
            "unavailableOutletIds",
            texts(&before_outlets),
            texts(&fields.unavailable_outlet_ids),
        );
    }
    let item = if changes.is_empty() {
        row
    } else {
        let updated = if active.is_changed() {
            active.update(&tx).await.map_err(write_error)?
        } else {
            row.clone()
        };
        let removed: Vec<Uuid> = before_outlets
            .iter()
            .copied()
            .filter(|id| !fields.unavailable_outlet_ids.contains(id))
            .collect();
        let added: Vec<Uuid> = fields
            .unavailable_outlet_ids
            .iter()
            .copied()
            .filter(|id| !before_outlets.contains(id))
            .collect();
        if !removed.is_empty() {
            item_unavailable_outlet::Entity::delete_many()
                .filter(item_unavailable_outlet::Column::ItemId.eq(item_id))
                .filter(item_unavailable_outlet::Column::OutletId.is_in(removed))
                .exec(&tx)
                .await
                .map_err(database_error)?;
        }
        add_unavailable_outlets(&tx, item_id, &added).await?;
        // The order is the display order, so a list that differs is replaced whole.
        if fields.modifier_group_ids != before_groups {
            item_modifier_group::Entity::delete_many()
                .filter(item_modifier_group::Column::ItemId.eq(item_id))
                .exec(&tx)
                .await
                .map_err(database_error)?;
            add_groups(&tx, item_id, &fields.modifier_group_ids).await?;
        }
        changes
            .write(&tx, person.actor(), "item.update", "item", item_id)
            .await
            .map_err(database_error)?;
        // The stamp is the last statement.
        stamp_tenant_wide_many(&tx, &stamps_of(Some(&row), &updated))
            .await
            .map_err(database_error)?;
        updated
    };
    let photo = photo_of_item(&tx, item_id, urls.as_ref()).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(ItemBody::new(
        Item::new(
            item,
            &fields.unavailable_outlet_ids,
            &fields.modifier_group_ids,
            photo,
            Costs::of(&person),
        )?,
        Meta::default(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_text_matches_itself_and_not_a_wildcard() {
        assert_eq!(contains_pattern("tea"), "%tea%");
        assert_eq!(contains_pattern("100%"), "%100\\%%");
        assert_eq!(contains_pattern("a_b"), "%a\\_b%");
        assert_eq!(contains_pattern("a\\b"), "%a\\\\b%");
    }

    #[test]
    fn a_barcode_is_printable_ascii_without_a_space() {
        for good in ["8991234567890", "AB-12/x", "~!", &"9".repeat(BARCODE_MAX)] {
            assert!(barcode_field(good.to_owned(), "barcode").is_ok(), "{good}");
        }
        for bad in [
            "",
            "8991 234",
            " 8991",
            "8991\n",
            "\u{ff18}\u{ff19}",
            "caf\u{e9}",
            &"9".repeat(BARCODE_MAX + 1),
        ] {
            assert!(barcode_field(bad.to_owned(), "barcode").is_err(), "{bad:?}");
        }
    }
}
