// `importItems` (`docs/contract/catalogue.md`, "importItems"). It plans every row first and then
// writes, so a dry run is the same code without the writes.

use std::collections::{HashMap, HashSet};

use axum::{Json, extract::State, response::Response};
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DbBackend, EntityTrait, FromQueryResult, Set, Statement,
    prelude::Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    ToSchema,
    openapi::{
        ObjectBuilder, Schema, Type,
        schema::{ArrayBuilder, SchemaType},
    },
};

use super::{
    Fields, ItemSaleKind, NAME_MAX, UNIT_MAX, barcode_field, column_changes, is_sellable, new_row,
    service_flag, typed_cost_field, write_error,
};
use crate::{
    api::{
        categories, create,
        envelope::{
            Meta, array_result, capped_array_result, nullable_result, object_result, success_body,
        },
        error::{
            ApiError, DatabaseUnavailable, ErrorDetail, Internal, InvalidBodyRequest, NotSignedIn,
            PayloadTooLarge, TenantSettingWriteRefused, database_error, invalid_field,
            response_examples,
        },
        fields::{display_text, optional_text, stored_name},
        json::ApiJson,
        principal::Principal,
        read_only::ensure_writable,
        stock::Costs,
        sync::change::{SyncChangeAction, SyncEntityType, stamp_tenant_wide_many},
    },
    audit::{self, Actor, Changes},
    db::{
        Database, TenantTx,
        entity::{category, item},
    },
    permission::Permission,
};

const ROWS_MAX: usize = 500;
const NO_PRICE: &str = "A new item needs a price.";

/// Request body of `importItems`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ItemImport {
    /// True answers what the import would do and stores nothing.
    #[schema(examples(true))]
    is_dry_run: bool,
    #[schema(schema_with = import_rows)]
    rows: Vec<ItemImportRow>,
}

fn import_rows() -> Schema {
    capped_array_result(
        ItemImportRow::name(),
        "The rows of the file, 1 to 500. A barcode, and a name without a barcode, appears once.",
        json!([row_example()]),
        ROWS_MAX,
    )
}

fn row_example() -> Value {
    json!({
        "name": "Iced tea",
        "barcode": "8991234567890",
        "categoryName": "Drinks",
        "price": 8000,
        "costAmount": "2800",
        "unit": "glass",
        "saleKind": "goods",
        "isTaxed": true,
        "isStocked": false,
    })
}

/// One row of `importItems`. Absent or null means that the file does not say: an item that exists keeps its value, and a new item gets the default.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ItemImportRow {
    /// Name of the item, with the rules of `name` in `createItem`.
    #[schema(min_length = 1, max_length = 120, examples("Iced tea"))]
    name: String,
    /// The barcode that finds the item, with the rules of `barcode` in `Item`. Without it the name finds an item that has no barcode.
    #[schema(
        min_length = 1,
        max_length = 64,
        pattern = "^[!-~]{1,64}$",
        examples("8991234567890")
    )]
    barcode: Option<String>,
    /// Name of the category, with the rules of `name` in `createCategory`. Letter case is ignored, and a category that does not exist is created. A new item is uncategorised by default.
    #[schema(min_length = 1, max_length = 60, examples("Drinks"))]
    category_name: Option<String>,
    /// List price in whole rupiah, 0 or more. A new item needs it.
    #[schema(format = Int64, minimum = 0, examples(8000))]
    price: Option<i64>,
    /// Typed cost of one unit. 0 is read as null, because another app can write 0 where nobody entered a cost, and a cost of 0 would count the whole price as profit. A cost that really is 0, as for a service, is typed in the item.
    #[schema(pattern = "^[0-9]{1,9}(\\.[0-9]{1,4})?$", examples("2800"))]
    cost_amount: Option<String>,
    /// The unit, 1 to 16 characters with the rules of `name`. A new item gets `pcs` by default.
    #[schema(min_length = 1, max_length = 16, examples("glass"))]
    unit: Option<String>,
    #[schema(schema_with = import_sale_kind)]
    sale_kind: Option<ItemSaleKind>,
    /// Whether PBJT applies to the item. A new item gets true by default, and false when it is a service. A service that a row turns into goods gets true by default too.
    #[schema(examples(true))]
    is_taxed: Option<bool>,
    /// Whether the item keeps its own stock level. A new item gets false by default.
    #[schema(examples(false))]
    is_stocked: Option<bool>,
}

// The derive drops the example of an optional inline enum, so the schema is built here.
fn import_sale_kind() -> Schema {
    ObjectBuilder::new()
        .schema_type(SchemaType::from_iter([Type::String, Type::Null]))
        .enum_values(Some(
            ItemSaleKind::ALL
                .map(|kind| Value::from(kind.name()))
                .into_iter()
                .chain([Value::Null]),
        ))
        .description(Some(
            "How a till sells the item: `goods` at its `price`, `open_price` at a price typed at the sale, `pass_through` as a service that hands money on, `cash_withdrawal` as a service that pays cash out of the drawer. A new item gets `goods` by default.",
        ))
        .examples(["goods"])
        .into()
}

/// What an import did with a row. In a dry run it is what the import would do.
///
/// - `created`: no item was found, so the row made one.
/// - `updated`: the item was found and changed.
/// - `unchanged`: the item was found and has these values already.
/// - `skipped`: nothing was stored, and `error` says why.
#[derive(Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("updated"))]
enum ItemImportStatus {
    Created,
    Updated,
    Unchanged,
    Skipped,
}

/// What `importItems` did with one row.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ItemImportRowOutcome {
    #[schema(inline)]
    status: ItemImportStatus,
    /// The item of the row. Null for a skipped row, and for `created` in a dry run.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    item_id: Option<String>,
    /// The price of the item before the import, in whole rupiah. Null for a new item, a skipped row and an ingredient without a price.
    #[schema(required = true, format = Int64, minimum = 0, examples(7500))]
    previous_price: Option<i64>,
    /// True when the price after the import is below the typed cost of the item. It is a warning, and the row is stored. False for an `open_price` item with a price of 0, which has no suggested price. Null for a skipped row and without `costs.view`.
    #[schema(required = true, examples(false))]
    is_below_cost: Option<bool>,
    #[schema(required = true, schema_with = row_error)]
    error: Option<ErrorDetail>,
}

fn row_error() -> Schema {
    nullable_result(
        ErrorDetail::name(),
        "Why the row was skipped. `field` names a field of the row or of the item it found. Null for every other status.",
        json!(ApiError::InvalidBody.detail("price", NO_PRICE)),
    )
}

/// What `importItems` did with a file, or would do in a dry run.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ItemImportOutcome {
    #[schema(schema_with = new_categories)]
    new_categories: Vec<String>,
    #[schema(schema_with = outcome_rows)]
    rows: Vec<ItemImportRowOutcome>,
}

// The derive gives an array of strings no example and no description on its items.
fn new_categories() -> Schema {
    ArrayBuilder::new()
        .items(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .description(Some("Name of one category."))
                .examples(["Drinks"]),
        )
        .description(Some(
            "The categories the import creates, in the order of the rows, each as the first row that needs it writes it.",
        ))
        .examples([json!(["Drinks"])])
        .into()
}

fn outcome_rows() -> Schema {
    array_result(
        ItemImportRowOutcome::name(),
        "What happened to each row, in the order of the request.",
        json!([outcome_row_example()]),
    )
}

fn outcome_row_example() -> Value {
    json!({
        "status": "updated",
        "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
        "previousPrice": 7500,
        "isBelowCost": false,
        "error": null,
    })
}

success_body!(
    pub(in crate::api) ItemImportBody,
    "Body of a successful response that returns what an import of items did.",
    ItemImportOutcome,
    object_result(
        ItemImportOutcome::name(),
        "What the import did.",
        json!({"newCategories": ["Drinks"], "rows": [outcome_row_example()]})
    )
);

response_examples!(
    ImportItemsConflict,
    "Another person took a barcode (`E-210006`) or a category name (`E-210003`) while the import ran. Nothing is stored, and the same request can be sent again.",
    [
        (
            "barcodeTaken",
            "Another active item has this barcode.",
            ApiError::BarcodeTaken
        ),
        (
            "nameTaken",
            "Another category has this name.",
            ApiError::CategoryNameTaken
        ),
    ]
);

// A row of the body that passed every check that needs no read.
struct Row {
    name: String,
    barcode: Option<String>,
    category_name: Option<String>,
    price: Option<i64>,
    cost_e4: Option<i64>,
    unit: Option<String>,
    sale_kind: Option<ItemSaleKind>,
    is_taxed: Option<bool>,
    is_stocked: Option<bool>,
}

impl ItemImportRow {
    fn check(self, index: usize) -> Result<Row, Response> {
        let path = |field: &str| format!("rows.{index}.{field}");
        let name = display_text(self.name, path("name"), NAME_MAX)?;
        let barcode = self
            .barcode
            .map(|raw| barcode_field(raw, path("barcode")))
            .transpose()?;
        let category_name = optional_text(
            self.category_name,
            path("categoryName"),
            categories::NAME_MAX,
        )?;
        if self.price.is_some_and(|price| price < 0) {
            return Err(invalid_field(
                path("price"),
                "`price` is 0 or more.".to_owned(),
            ));
        }
        let cost_e4 = self
            .cost_amount
            .map(|raw| typed_cost_field(raw, path("costAmount")))
            .transpose()?;
        let unit = optional_text(self.unit, path("unit"), UNIT_MAX)?;
        Ok(Row {
            name,
            barcode,
            category_name,
            price: self.price,
            cost_e4: cost_e4.filter(|cost_e4| *cost_e4 != 0),
            unit,
            sale_kind: self.sale_kind,
            is_taxed: self.is_taxed,
            is_stocked: self.is_stocked,
        })
    }
}

fn repeated(index: usize, field: &str) -> Response {
    invalid_field(
        format!("rows.{index}.{field}"),
        format!("`{field}` repeats an earlier row."),
    )
}

fn read_rows(body: Vec<ItemImportRow>) -> Result<Vec<Row>, Response> {
    if body.is_empty() || body.len() > ROWS_MAX {
        return Err(invalid_field(
            "rows",
            format!("`rows` holds 1 to {ROWS_MAX} rows."),
        ));
    }
    let mut barcodes = HashSet::new();
    let mut rows = Vec::with_capacity(body.len());
    for (index, row) in body.into_iter().enumerate() {
        let row = row.check(index)?;
        if let Some(barcode) = &row.barcode
            && !barcodes.insert(barcode.clone())
        {
            return Err(repeated(index, "barcode"));
        }
        rows.push(row);
    }
    Ok(rows)
}

// The names of a row in lower case, and the ids of the item and the category that it may make.
#[derive(FromQueryResult)]
struct Keys {
    name: String,
    // Empty without a category, which is no name of one.
    category_name: String,
    item_id: Uuid,
    category_id: Uuid,
}

// PostgreSQL lowers the names and not Rust, because the unique index of the categories uses its
// `lower`.
async fn keys_of(tx: &TenantTx, rows: &[Row]) -> Result<Vec<Keys>, Response> {
    let names: Vec<String> = rows.iter().map(|row| row.name.clone()).collect();
    let category_names: Vec<String> = rows
        .iter()
        .map(|row| row.category_name.clone().unwrap_or_default())
        .collect();
    let keys = Keys::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select lower(r.name) as name, lower(r.category_name) as category_name,
             uuidv7() as item_id, uuidv7() as category_id
         from unnest($1::text[], $2::text[]) with ordinality as r (name, category_name, n)
         order by r.n",
        [names.into(), category_names.into()],
    ))
    .all(tx)
    .await
    .map_err(database_error)?;
    let mut seen = HashSet::new();
    for (index, (row, key)) in rows.iter().zip(&keys).enumerate() {
        if row.barcode.is_none() && !seen.insert(&key.name) {
            return Err(repeated(index, "name"));
        }
    }
    Ok(keys)
}

#[derive(FromQueryResult)]
struct StoredCategory {
    key: String,
    id: Uuid,
    is_active: bool,
}

// The categories that the rows name, each with its id and whether it is active, by the name in lower
// case. The lock is that of `check_category`.
async fn stored_categories(
    tx: &TenantTx,
    keys: &[Keys],
) -> Result<HashMap<String, (Uuid, bool)>, ApiError> {
    let names: Vec<String> = keys.iter().map(|key| key.category_name.clone()).collect();
    let rows = StoredCategory::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select lower(name) as key, id, is_active from category
         where tenant_id = $1 and lower(name) = any($2)
         order by id for share",
        [tx.tenant_id().into(), names.into()],
    ))
    .all(tx)
    .await
    .map_err(database_error)?;
    Ok(rows
        .into_iter()
        .map(|row| (row.key, (row.id, row.is_active)))
        .collect())
}

#[derive(FromQueryResult)]
struct StoredItem {
    name_key: String,
    #[sea_orm(nested)]
    item: item::Model,
}

// The active items that the rows can find, locked, by the barcode and by the name in lower case.
// Only the items without a barcode are in the second map.
struct StoredItems {
    by_barcode: HashMap<String, Vec<item::Model>>,
    by_name: HashMap<String, Vec<item::Model>>,
}

impl StoredItems {
    async fn read(tx: &TenantTx, rows: &[Row], keys: &[Keys]) -> Result<Self, ApiError> {
        let barcodes: Vec<String> = rows.iter().filter_map(|row| row.barcode.clone()).collect();
        let names: Vec<String> = rows
            .iter()
            .zip(keys)
            .filter(|(row, _)| row.barcode.is_none())
            .map(|(_, key)| key.name.clone())
            .collect();
        let rows = StoredItem::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select i.*, lower(i.name) as name_key from item i
             where i.tenant_id = $1 and i.is_active
               and (i.barcode = any($2) or (i.barcode is null and lower(i.name) = any($3)))
             order by i.id for no key update",
            [tx.tenant_id().into(), barcodes.into(), names.into()],
        ))
        .all(tx)
        .await
        .map_err(database_error)?;
        let mut stored = Self {
            by_barcode: HashMap::new(),
            by_name: HashMap::new(),
        };
        for StoredItem { name_key, item } in rows {
            let same = match &item.barcode {
                Some(barcode) => stored.by_barcode.entry(barcode.clone()),
                None => stored.by_name.entry(name_key),
            };
            same.or_default().push(item);
        }
        Ok(stored)
    }

    fn take(&mut self, row: &Row, key: &Keys) -> Vec<item::Model> {
        match &row.barcode {
            Some(barcode) => self.by_barcode.remove(barcode),
            None => self.by_name.remove(&key.name),
        }
        .unwrap_or_default()
    }
}

// The values of the item after the import: those of the row, else those of the item it found, else
// the defaults. The lists stay empty, because an import does not touch them.
fn merged(
    row: Row,
    category_id: Option<Uuid>,
    found: Option<&item::Model>,
) -> Result<Fields, ApiError> {
    let stored_kind: Option<ItemSaleKind> = found
        .map(|found| stored_name("sale kind", &found.sale_kind))
        .transpose()?;
    let sale_kind = row.sale_kind.or(stored_kind).unwrap_or(ItemSaleKind::Goods);
    // A service is never taxed, so its `false` says nothing about the goods it becomes.
    let stored_tax = found
        .filter(|_| !stored_kind.is_some_and(ItemSaleKind::is_service))
        .map(|found| found.is_taxed);
    Ok(Fields {
        name: row.name,
        category_id: category_id.or(found.and_then(|found| found.category_id)),
        barcode: row.barcode,
        price: row.price.or(found.and_then(|found| found.price)),
        cost_e4: row.cost_e4.or(found.and_then(|found| found.cost_e4)),
        unit: row
            .unit
            .or(found.map(|found| found.unit.clone()))
            .unwrap_or_else(|| "pcs".to_owned()),
        is_stocked: row
            .is_stocked
            .or(found.map(|found| found.is_stocked))
            .unwrap_or(false),
        is_ingredient: found.is_some_and(|found| found.is_ingredient),
        is_taxed: row
            .is_taxed
            .or(stored_tax)
            .unwrap_or(!sale_kind.is_service()),
        is_active: true,
        sale_kind,
        modifier_group_ids: Vec::new(),
        unavailable_outlet_ids: Vec::new(),
        outlet_ids_as_sent: Vec::new(),
    })
}

// Why a row cannot be stored, the first reason that fits.
fn clash(
    is_ambiguous: bool,
    fields: &Fields,
    found: Option<&item::Model>,
    is_category_archived: bool,
) -> Option<ErrorDetail> {
    if is_ambiguous {
        return Some(ApiError::InvalidBody.detail(
            "name",
            "More than one active item without a barcode has this name.",
        ));
    }
    if fields.price.is_none() && !fields.is_ingredient {
        return Some(ApiError::InvalidBody.detail("price", NO_PRICE));
    }
    if found.is_some_and(|found| found.is_ingredient && fields.price != found.price) {
        return Some(ApiError::InvalidBody.detail(
            "price",
            "The item is an ingredient, and an import gives it no other price.",
        ));
    }
    if let Some(field) = service_flag(fields) {
        return Some(ApiError::InvalidBody.detail(
            field,
            "A service has no tax and no stock, and is no ingredient.",
        ));
    }
    is_category_archived.then(|| {
        ApiError::CategoryHoldsActiveItem.detail("categoryName", "The category is archived.")
    })
}

fn is_below_cost(fields: &Fields) -> bool {
    match (fields.price, fields.cost_e4) {
        // 0 is no suggestion, and the cashier types the price.
        (Some(0), _) if matches!(fields.sale_kind, ItemSaleKind::OpenPrice) => false,
        (Some(price), Some(cost_e4)) => i128::from(price) * 10_000 < i128::from(cost_e4),
        _ => false,
    }
}

// What an import writes.
#[derive(Default)]
struct Plan {
    categories: Vec<(Uuid, String)>,
    creates: Vec<(Uuid, Fields)>,
    updates: Vec<(Changes, item::ActiveModel)>,
}

impl Plan {
    async fn of(
        tx: &TenantTx,
        rows: Vec<Row>,
        is_dry_run: bool,
        costs: Costs,
    ) -> Result<(Self, Vec<ItemImportRowOutcome>), Response> {
        let keys = keys_of(tx, &rows).await?;
        // The category before the item, as in `updateItem`.
        let mut categories = stored_categories(tx, &keys).await?;
        let mut items = StoredItems::read(tx, &rows, &keys).await?;
        let mut plan = Self::default();
        let mut outcomes = Vec::with_capacity(rows.len());
        for (mut row, key) in rows.into_iter().zip(keys) {
            let mut same = items.take(&row, &key);
            let is_ambiguous = same.len() > 1;
            let found = same.pop();
            let category_name = row.category_name.take();
            let stored = categories.get(&key.category_name).copied();
            let (category_id, is_active) = stored.unwrap_or((key.category_id, true));
            let category_id = category_name.is_some().then_some(category_id);
            let fields = merged(row, category_id, found.as_ref())?;
            if let Some(error) = clash(is_ambiguous, &fields, found.as_ref(), !is_active) {
                outcomes.push(ItemImportRowOutcome {
                    status: ItemImportStatus::Skipped,
                    item_id: None,
                    previous_price: None,
                    is_below_cost: None,
                    error: Some(error),
                });
                continue;
            }
            if let Some(name) = category_name
                && stored.is_none()
            {
                categories.insert(key.category_name, (key.category_id, true));
                plan.categories.push((key.category_id, name));
            }
            let is_below_cost = costs.show_amount(is_below_cost(&fields));
            let previous_price = found.as_ref().and_then(|found| found.price);
            let (status, item_id) = match found {
                None => {
                    plan.creates.push((key.item_id, fields));
                    let item_id = (!is_dry_run).then_some(key.item_id);
                    (ItemImportStatus::Created, item_id)
                }
                Some(found) => {
                    let (changes, active) = column_changes(&found, &fields);
                    if changes.is_empty() {
                        (ItemImportStatus::Unchanged, Some(found.id))
                    } else {
                        plan.updates.push((changes, active));
                        (ItemImportStatus::Updated, Some(found.id))
                    }
                }
            };
            outcomes.push(ItemImportRowOutcome {
                status,
                item_id: item_id.map(|id| id.to_string()),
                previous_price,
                is_below_cost,
                error: None,
            });
        }
        Ok((plan, outcomes))
    }

    async fn write(self, tx: &TenantTx, actor: Actor) -> Result<(), ApiError> {
        let mut stamps = Vec::new();
        category::Entity::insert_many(self.categories.iter().map(|(id, name)| {
            category::ActiveModel {
                tenant_id: Set(tx.tenant_id()),
                id: Set(*id),
                name: Set(name.clone()),
                sort_order: Set(0),
                is_active: Set(true),
                create_hash: Set(create::hash(&categories::create_values(name, 0, true))),
                ..Default::default()
            }
        }))
        .exec_without_returning(tx)
        .await
        .map_err(|error| create::name_taken(error, ApiError::CategoryNameTaken))?;
        for (id, name) in &self.categories {
            let values = Some(categories::create_values(name, 0, true));
            audit::record(tx, actor, "category.create", "category", *id, None, values)
                .await
                .map_err(database_error)?;
            stamps.push((SyncEntityType::Category, *id, SyncChangeAction::Upsert));
        }

        item::Entity::insert_many(
            self.creates
                .iter()
                .map(|(id, fields)| new_row(tx, *id, fields)),
        )
        .exec_without_returning(tx)
        .await
        .map_err(write_error)?;
        for (id, fields) in &self.creates {
            let values = Some(fields.values());
            audit::record(tx, actor, "item.create", "item", *id, None, values)
                .await
                .map_err(database_error)?;
            stamps.push((SyncEntityType::Item, *id, SyncChangeAction::Upsert));
        }

        for (changes, active) in self.updates {
            let updated = active.update(tx).await.map_err(database_error)?;
            // No till holds the cost.
            let reaches_till = !changes.is_only("isCostChanged");
            changes
                .write(tx, actor, "item.update", "item", updated.id)
                .await
                .map_err(database_error)?;
            if reaches_till && is_sellable(&updated) {
                stamps.push((SyncEntityType::Item, updated.id, SyncChangeAction::Upsert));
            }
        }
        // The stamp is the last statement.
        stamp_tenant_wide_many(tx, &stamps)
            .await
            .map_err(database_error)
    }
}

#[utoipa::path(
    post,
    path = "/items/import",
    operation_id = "importItems",
    tag = crate::api::CATALOGUE_TAG,
    summary = "Create and update items from the rows of a file",
    description = "Creates and updates up to 500 items in one call. It needs `catalogue.manage`, and a user who works in some outlets only gets 403 `E-180002`, because an item applies in every outlet. A `costAmount` that is not null, 0 included, needs `costs.view` too, and answers 403 `E-110011` without it. A row with a `barcode` finds the active item with exactly that barcode. A row without one finds the active item that has no barcode and the same name, ignoring letter case. A row that finds no item creates one, which is active, is no ingredient, has no modifier group and is sold in every outlet. An archived item is never found. An ingredient is found like any item, so its cost can be imported, but a row that gives it another price is skipped. A field that is absent or null keeps the value of the item that is found. With `isDryRun` true the answer says what would happen, and nothing is stored. A malformed value refuses the whole request with 400 `E-100005`, and `field` names the row, counted from 0, such as `rows.3.barcode`. So does a row that repeats the barcode, or the name without a barcode, of an earlier row. A row that clashes with the catalogue is skipped and the others are stored, and its `error` has the first that fits: `E-100005` on `name` when more than one active item without a barcode has this name, `E-100005` on `price` when a new item has none or the item found is an ingredient and the row gives it another price, `E-100005` on `isTaxed`, `isStocked` or `isIngredient` when it is true for a service, and `E-210005` on `categoryName` when the category is archived. A barcode or a category name that another person takes while the import runs answers 409 `E-210006` or `E-210003`, and nothing is stored. The same request can be sent again after any failure, because it finds the items of the first one. The imports of a tenant run one after another, and one that waits over 5 seconds answers 503 `E-100004`. A new or changed item that is on sale reaches the tills at their next pull, and a change of the cost alone reaches none. The writes are recorded as `category.create`, `item.create` and `item.update`, one entry for each record.",
    request_body(
        content = ItemImport,
        description = "The rows of the file.",
        example = json!({"isDryRun": true, "rows": [row_example()]}),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The import is done, or tried in a dry run. Skipped rows answer 200 too.", body = ItemImportBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(TenantSettingWriteRefused)),
        (status = CONFLICT, response = inline(ImportItemsConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn import_items(
    principal: Principal,
    State(database): State<Database>,
    body: Result<ApiJson<ItemImport>, Response>,
) -> Result<Json<ItemImportBody>, Response> {
    principal.require(Permission::CatalogueManage)?;
    let ApiJson(ItemImport { is_dry_run, rows }) = body?;
    if rows.iter().any(|row| row.cost_amount.is_some()) {
        principal.require(Permission::CostsView)?;
    }
    let rows = read_rows(rows)?;
    principal.require_all_outlets()?;
    let costs = Costs::of(&principal.session);

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    // One import of a tenant at a time, so a request that is sent again after a timeout waits for
    // the first one and then finds its items.
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select pg_advisory_xact_lock(hashtextextended('item-import:' || $1::text, 0))",
        [tx.tenant_id().to_string().into()],
    ))
    .await
    .map_err(database_error)?;
    let (plan, rows) = Plan::of(&tx, rows, is_dry_run, costs).await?;
    let new_categories = plan
        .categories
        .iter()
        .map(|(_, name)| name.clone())
        .collect();
    if !is_dry_run {
        plan.write(&tx, Actor::Staff(principal.session.staff_id))
            .await?;
        tx.commit().await.map_err(database_error)?;
    }
    Ok(Json(ItemImportBody::new(
        ItemImportOutcome {
            new_categories,
            rows,
        },
        Meta::default(),
    )))
}
