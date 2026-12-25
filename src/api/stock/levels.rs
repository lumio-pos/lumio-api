// `listStockLevels`, `getStockLevel`, `setLowStockThreshold` and `listStockAlerts`
// (`docs/contract/stock.md`, "Operations"). A level is the quantity of one item in one outlet,
// worked out by the ledger. The only thing a user sets on it is its low-stock threshold.

use axum::{
    Json,
    extract::{FromRef, FromRequestParts, Path, State},
    http::request::Parts,
    response::Response,
};
use sea_orm::{
    ConnectionTrait, DbBackend, FromQueryResult, Statement, Value,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};

use super::{
    Costs, StockLevelMissing, StockMissing, StockThresholdConflict, StockWriteRefused, ledger,
    open_outlet, quantity_field, quantity_text,
};
use crate::{
    api::{
        envelope::{Meta, array_result, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn,
            PayloadTooLarge, database_error, invalid_query, response_examples,
        },
        fields::{path_uuid, text_param},
        items::contains_pattern,
        json::ApiJson,
        outlets::{OutletMissing, find_in_scope},
        paging::Paging,
        principal::{AnyPrincipal, StaffPrincipal, UserOrDevice, user_or_device},
        query::ApiQuery,
        read_only::ensure_writable,
        subscription::utc_text,
    },
    audit,
    db::{Database, TenantTx},
    identity::{DeviceSession, Identity},
    permission::Permission,
};

/// Who reads the stock levels: a signed-in user of the back office or the owner app, or the cashier
/// device itself, which keeps the levels of its outlet for the time without internet.
pub(in crate::api) enum StockLevelCaller {
    User(AnyPrincipal),
    Device(DeviceSession),
}

impl<S> FromRequestParts<S> for StockLevelCaller
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        Ok(
            match user_or_device::<AnyPrincipal, _>(parts, state).await? {
                UserOrDevice::User(principal) => Self::User(principal),
                UserOrDevice::Device(session) => Self::Device(session),
            },
        )
    }
}

impl StockLevelCaller {
    fn tenant_id(&self) -> Uuid {
        match self {
            Self::User(principal) => principal.session.tenant_id,
            Self::Device(session) => session.tenant_id,
        }
    }

    /// Refuses with 403 `E-110011` a user whose role lacks `stock.view`. A device needs none,
    /// because it reads only its own outlet.
    fn require_view(&self) -> Result<(), ApiError> {
        match self {
            Self::User(principal) => principal.require(Permission::StockView),
            Self::Device(_) => Ok(()),
        }
    }

    fn costs(&self) -> Costs {
        match self {
            Self::User(principal) => Costs::of(&principal.session),
            Self::Device(_) => Costs::all(),
        }
    }

    /// Refuses an outlet that the caller does not work in. A device is told the same of every
    /// outlet but its own, whether it exists or not.
    async fn ensure_in_scope(&self, tx: &TenantTx, outlet_id: Uuid) -> Result<(), ApiError> {
        match self {
            Self::User(principal) => {
                find_in_scope(tx, &principal.session, outlet_id, false).await?;
                Ok(())
            }
            Self::Device(session) if session.outlet_id == outlet_id => Ok(()),
            Self::Device(_) => Err(ApiError::OutletOutOfScope),
        }
    }
}

/// Which levels a list shows.
///
/// - `all`: every level.
/// - `low`: the levels at or below their threshold, and the negative ones, of active, stocked items.
/// - `negative`: the levels below 0 of active, stocked items.
#[derive(Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("low"))]
pub(in crate::api) enum StockLevelStatus {
    All,
    Low,
    Negative,
}

/// The stock of one item in one outlet.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StockLevel {
    /// The outlet of the stock.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// The item or ingredient.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    item_id: String,
    /// The name of the item now, not when the stock moved.
    #[schema(min_length = 1, max_length = 120, examples("Sugar"))]
    item_name: String,
    /// The unit of the item, such as `pcs`, `g` or `ml`.
    #[schema(min_length = 1, examples("g"))]
    unit: String,
    /// False when the item keeps no stock any more. Its level stays, and a write for it answers `E-220002`.
    #[schema(examples(true))]
    is_stocked: bool,
    /// The quantity on hand in the unit of the item, with no trailing zero. Below 0 when more was sold or lost than was recorded as received.
    #[schema(pattern = "^-?[0-9]{1,12}(\\.[0-9]{1,3})?$", examples("12.5"))]
    on_hand: String,
    /// The moving-average cost of one unit in rupiah, with up to 4 decimals. 0 before the first goods receipt. While it is 0, the `costAmount` of the item counts. Null without `costs.view`, but not for a cashier device that reads the levels of its outlet.
    #[schema(
        required = true,
        pattern = "^[0-9]{1,9}(\\.[0-9]{1,4})?$",
        examples("1100")
    )]
    average_cost_amount: Option<String>,
    /// What one unit costs in the outlet now, in rupiah with up to 4 decimals: the moving average, or the `costAmount` of the item while the average is 0. The value of the stock is `onHand` times this, and 0 for a level below 0 or with `isStocked` false. `0` is known to cost nothing. Null when no cost is known, and without `costs.view`, but not for a cashier device that reads the levels of its outlet.
    #[schema(
        required = true,
        pattern = "^[0-9]{1,9}(\\.[0-9]{1,4})?$",
        examples("1100")
    )]
    unit_cost_amount: Option<String>,
    /// The quantity at or below which the level counts as low. Null when the item has none.
    #[schema(
        required = true,
        pattern = "^[0-9]{1,9}(\\.[0-9]{1,3})?$",
        examples("5")
    )]
    low_stock_threshold: Option<String>,
    /// True when there is a threshold and `onHand` is at or below it.
    #[schema(examples(false))]
    is_low: bool,
    /// True when `onHand` is below 0.
    #[schema(examples(false))]
    is_negative: bool,
    /// When the quantity, the average cost or the threshold last changed.
    #[schema(format = DateTime, examples("2026-12-21T09:00:00.000Z"))]
    updated_at: String,
}

/// An item that is low or negative in an outlet.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StockAlert {
    /// The outlet of the stock.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// The item or ingredient.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    item_id: String,
    /// The name of the item now.
    #[schema(min_length = 1, max_length = 120, examples("Sugar"))]
    item_name: String,
    /// True when the item is an ingredient.
    #[schema(examples(true))]
    is_ingredient: bool,
    /// The unit of the item now, such as `pcs`, `g` or `ml`.
    #[schema(min_length = 1, examples("g"))]
    unit: String,
    /// The quantity on hand in the unit of the item.
    #[schema(pattern = "^-?[0-9]{1,12}(\\.[0-9]{1,3})?$", examples("2"))]
    on_hand: String,
    /// The quantity at or below which the level counts as low. Null when the item has none, which is the case for a negative level with no threshold.
    #[schema(
        required = true,
        pattern = "^[0-9]{1,9}(\\.[0-9]{1,3})?$",
        examples("5")
    )]
    low_stock_threshold: Option<String>,
    /// True when there is a threshold and `onHand` is at or below it.
    #[schema(examples(true))]
    is_low: bool,
    /// True when `onHand` is below 0.
    #[schema(examples(false))]
    is_negative: bool,
}

fn level_example() -> serde_json::Value {
    json!({
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
        "itemName": "Sugar",
        "unit": "g",
        "isStocked": true,
        "onHand": "12.5",
        "averageCostAmount": "1100",
        "unitCostAmount": "1100",
        "lowStockThreshold": "5",
        "isLow": false,
        "isNegative": false,
        "updatedAt": "2026-12-21T09:00:00.000Z",
    })
}

fn alert_example() -> serde_json::Value {
    json!({
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
        "itemName": "Sugar",
        "isIngredient": true,
        "unit": "g",
        "onHand": "2",
        "lowStockThreshold": "5",
        "isLow": true,
        "isNegative": false,
    })
}

success_body!(
    pub(in crate::api) StockLevelBody,
    "Body of a successful response that returns one stock level.",
    StockLevel,
    object_result(StockLevel::name(), "The stock level.", level_example())
);

success_body!(
    pub(in crate::api) StockLevelListBody,
    "Body of a successful response that returns stock levels.",
    Vec<StockLevel>,
    array_result(
        StockLevel::name(),
        "The stock levels.",
        json!([level_example()])
    )
);

success_body!(
    pub(in crate::api) StockAlertListBody,
    "Body of a successful response that returns stock alerts.",
    Vec<StockAlert>,
    array_result(
        StockAlert::name(),
        "The stock alerts.",
        json!([alert_example()])
    )
);

/// Request body of `setLowStockThreshold`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct LowStockThresholdUpdate {
    /// The new threshold in the unit of the item, 0 or more, with up to 9 whole digits and 3 decimals. Null or absent removes the threshold.
    #[schema(pattern = "^-?[0-9]{1,9}(\\.[0-9]{1,3})?$", examples("5"))]
    low_stock_threshold: Option<String>,
}

/// Query of `listStockLevels`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StockLevelListQuery {
    /// Only the items whose name holds this text, whatever the case.
    #[param(min_length = 1, example = "sug")]
    search: Option<String>,
    /// Only the levels in this state. Default `all`.
    #[param(inline, example = "low")]
    status: Option<StockLevelStatus>,
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many levels a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `itemName` or `onHand`, with `-` in front for descending order. Default `itemName`.
    #[param(example = "itemName")]
    sort: Option<String>,
}

/// Query of `listStockAlerts`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StockAlertListQuery {
    /// Only the alerts of this outlet.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")]
    outlet_id: Option<String>,
    /// `true` lists the levels below 0 only, and `false` the levels that are low and not below 0. Absent lists both.
    #[param(example = true)]
    is_negative: Option<bool>,
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many alerts a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
}

/// A level with the name and the unit of its item.
#[derive(FromQueryResult)]
struct LevelRow {
    outlet_id: Uuid,
    item_id: Uuid,
    item_name: String,
    unit: String,
    is_ingredient: bool,
    is_stocked: bool,
    on_hand_milli: i64,
    average_cost_e4: i64,
    cost_e4: Option<i64>,
    low_stock_threshold_milli: Option<i64>,
    is_low: bool,
    is_negative: bool,
    updated_at: TimeDateTimeWithTimeZone,
}

const LEVEL_COLUMNS: &str = "select l.outlet_id, l.item_id, i.name as item_name, i.unit,
        i.is_ingredient, i.is_stocked, i.cost_e4,
        l.on_hand_milli, l.average_cost_e4, l.low_stock_threshold_milli, l.is_low, l.is_negative,
        l.updated_at
    from stock_level l
    join item i on i.tenant_id = l.tenant_id and i.id = l.item_id";

/// What the alerts and the filters `low` and `negative` list. An ingredient that is not stocked
/// still goes down with every sale, and nobody can correct it.
const ALERTED: &str = "(l.is_low or l.is_negative) and i.is_active and i.is_stocked";

impl LevelRow {
    fn level(&self, costs: Costs) -> StockLevel {
        StockLevel {
            outlet_id: self.outlet_id.to_string(),
            item_id: self.item_id.to_string(),
            item_name: self.item_name.clone(),
            unit: self.unit.clone(),
            is_stocked: self.is_stocked,
            on_hand: quantity_text(self.on_hand_milli),
            average_cost_amount: costs.show(self.average_cost_e4.into()),
            unit_cost_amount: ledger::unit_cost_e4(self.average_cost_e4, self.cost_e4)
                .and_then(|cost_e4| costs.show(cost_e4.into())),
            low_stock_threshold: self.low_stock_threshold_milli.map(quantity_text),
            is_low: self.is_low,
            is_negative: self.is_negative,
            updated_at: utc_text(self.updated_at),
        }
    }

    fn alert(&self) -> StockAlert {
        StockAlert {
            outlet_id: self.outlet_id.to_string(),
            item_id: self.item_id.to_string(),
            item_name: self.item_name.clone(),
            is_ingredient: self.is_ingredient,
            unit: self.unit.clone(),
            on_hand: quantity_text(self.on_hand_milli),
            low_stock_threshold: self.low_stock_threshold_milli.map(quantity_text),
            is_low: self.is_low,
            is_negative: self.is_negative,
        }
    }
}

async fn find_level(tx: &TenantTx, outlet_id: Uuid, item_id: Uuid) -> Result<LevelRow, ApiError> {
    LevelRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!("{LEVEL_COLUMNS} where l.tenant_id = $1 and l.outlet_id = $2 and l.item_id = $3"),
        [tx.tenant_id().into(), outlet_id.into(), item_id.into()],
    ))
    .one(tx)
    .await
    .map_err(database_error)?
    .ok_or(ApiError::StockItemNotFound)
}

response_examples!(
    StockLevelReadRefused,
    "The user lacks `stock.view` (`E-110011`), the outlet is outside the outlets the user works in or is not the one of the device (`E-180002`), or the caller is a revoked cashier device (`E-170005`).",
    [
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "outOfScope",
            "The outlet is outside the caller's outlets.",
            ApiError::OutletOutOfScope
        ),
        (
            "deviceRevoked",
            "The cashier device is revoked.",
            ApiError::DeviceRevoked
        ),
    ]
);

response_examples!(
    StockAlertReadRefused,
    "The user or the staff member of a device lacks `stock.view` (`E-110011`), or the outlet is outside the outlets the user works in or is not the one of the device (`E-180002`).",
    [
        (
            "permission",
            "The user or the staff member lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "outOfScope",
            "The outlet is outside the caller's outlets.",
            ApiError::OutletOutOfScope
        ),
    ],
    staff_on_till
);

response_examples!(
    SetThresholdInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), a path parameter is malformed (`E-100008`), or the threshold is negative (`E-220003`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "threshold",
            "The threshold is negative.",
            ApiError::StockQuantityInvalid
        ),
    ]
);

#[utoipa::path(
    get,
    path = "/outlets/{outletId}/stock-levels",
    operation_id = "listStockLevels",
    tag = crate::api::STOCK_TAG,
    summary = "List the stock levels of an outlet",
    description = "Returns one page of the stock levels of the outlet: the items that have had a movement or a threshold there. A user needs `stock.view`, and the outlet must be one the user works in. A cashier device needs no permission and reads its own outlet, with the costs, so it has them for the time without internet. It shows them only to a staff member whose role has `stock.view`, and the costs only with `costs.view`, because the server does not know here who is signed in on it. Another outlet answers 403 `E-180002`. An item whose `isStocked` was switched off later keeps its level and shows here. `search` finds a part of an item name, whatever the case. `status` `low` lists the levels at or below their threshold and the negative ones, and `negative` lists the ones below 0. Both leave out an item that is archived or not stocked, as `listStockAlerts` does. The order is `sort`, then the item id, so levels that tie never skip or repeat across pages. The costs are null for a user without `costs.view`. A device that is revoked answers 403 `E-170005`, and one that is locked is served. It works when the tenant is `read_only`. A `sort` or `status` that is not listed, or a page that is out of bounds, answers 400 `E-100008`.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        StockLevelListQuery,
    ),
    security(("session" = []), ("bearer" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of stock levels.", body = StockLevelListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StockLevelReadRefused)),
        (status = NOT_FOUND, response = inline(OutletMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn list_stock_levels(
    caller: StockLevelCaller,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    query: Result<ApiQuery<StockLevelListQuery>, Response>,
) -> Result<Json<StockLevelListBody>, Response> {
    caller.require_view()?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let order = match query.sort.as_deref() {
        None | Some("itemName") => "lower(i.name) asc",
        Some("-itemName") => "lower(i.name) desc",
        Some("onHand") => "l.on_hand_milli asc",
        Some("-onHand") => "l.on_hand_milli desc",
        Some(_) => {
            return Err(invalid_query(
                "sort",
                "`sort` is `itemName` or `onHand`, with `-` in front for descending order."
                    .to_owned(),
            ));
        }
    };
    let costs = caller.costs();

    let mut sql = format!("{LEVEL_COLUMNS} where l.tenant_id = $1 and l.outlet_id = $2");
    let mut values: Vec<Value> = vec![caller.tenant_id().into(), outlet_id.into()];
    match query.status.unwrap_or(StockLevelStatus::All) {
        StockLevelStatus::All => {}
        StockLevelStatus::Low => sql.push_str(&format!(" and {ALERTED}")),
        StockLevelStatus::Negative => {
            sql.push_str(&format!(" and {ALERTED} and l.is_negative"));
        }
    }
    let search = text_param(query.search.as_deref(), "search")?;
    if let Some(search) = search.filter(|text| !text.is_empty()) {
        values.push(contains_pattern(search).into());
        sql.push_str(&format!(" and i.name ilike ${}", values.len()));
    }

    let tx = TenantTx::begin(&database, caller.tenant_id())
        .await
        .map_err(database_error)?;
    caller.ensure_in_scope(&tx, outlet_id).await?;
    let order_by = format!("{order}, l.item_id");
    let (rows, total) = paging
        .fetch_sql::<LevelRow>(&tx, &sql, &order_by, values)
        .await?;
    tx.commit().await.map_err(database_error)?;
    let levels = rows.iter().map(|row| row.level(costs)).collect();
    Ok(Json(StockLevelListBody::new(levels, paging.meta(total))))
}

#[utoipa::path(
    get,
    path = "/outlets/{outletId}/stock-levels/{itemId}",
    operation_id = "getStockLevel",
    tag = crate::api::STOCK_TAG,
    summary = "Get the stock level of an item in an outlet",
    description = "Returns the level of one item in the outlet. A user needs `stock.view`, and the outlet must be one the user works in. A cashier device needs no permission and reads its own outlet, with the cost, as in `listStockLevels`. An item that does not exist, belongs to another tenant, or has no level in the outlet answers 404 `E-220001`. An item whose `isStocked` was switched off later keeps its level and shows here. The costs are null for a user without `costs.view`. It works when the tenant is `read_only`.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        ("itemId" = String, Path, format = "uuid", description = "The item or ingredient.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01"),
    ),
    security(("session" = []), ("bearer" = []), ("device" = [])),
    responses(
        (status = OK, description = "The stock level.", body = StockLevelBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StockLevelReadRefused)),
        (status = NOT_FOUND, response = inline(StockLevelMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn get_stock_level(
    caller: StockLevelCaller,
    State(database): State<Database>,
    Path((outlet_id, item_id)): Path<(String, String)>,
) -> Result<Json<StockLevelBody>, Response> {
    caller.require_view()?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let item_id = path_uuid(&item_id, "itemId")?;

    let tx = TenantTx::begin(&database, caller.tenant_id())
        .await
        .map_err(database_error)?;
    caller.ensure_in_scope(&tx, outlet_id).await?;
    let row = find_level(&tx, outlet_id, item_id).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(StockLevelBody::new(
        row.level(caller.costs()),
        Meta::default(),
    )))
}

#[utoipa::path(
    put,
    path = "/outlets/{outletId}/stock-levels/{itemId}/low-stock-threshold",
    operation_id = "setLowStockThreshold",
    tag = crate::api::STOCK_TAG,
    summary = "Set the low-stock threshold of an item in an outlet",
    description = "Sets the quantity at or below which the item counts as low in the outlet, or removes it with null. It needs `stock.manage`, and the outlet must be one the user works in. A cashier device calls it for its staff member, in its own outlet only. The level is made at zero when the item has none yet. The item must be stocked: an item that does not exist answers 404 `E-220001` and one that is not stocked answers 409 `E-220002`. A negative threshold, or one that is not a decimal number with up to 9 whole digits and 3 decimals, answers 400 `E-220003` or `E-100005` on `lowStockThreshold`. An archived outlet answers 409 `E-180004`, and a tenant in `read_only` answers 403 `E-100010`. Setting the value the level has already answers 200 and changes nothing. A write that changes the threshold is recorded as `stock_level.update`. From a cashier device the entry names the device too. Setting a threshold at or above the quantity on hand does not alert by itself.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        ("itemId" = String, Path, format = "uuid", description = "The item or ingredient.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01"),
        StaffPrincipal,
    ),
    request_body(
        content = LowStockThresholdUpdate,
        description = "The new threshold.",
        example = json!({"lowStockThreshold": "5"}),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = OK, description = "The stock level after the write.", body = StockLevelBody),
        (status = BAD_REQUEST, response = inline(SetThresholdInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StockWriteRefused)),
        (status = NOT_FOUND, response = inline(StockMissing)),
        (status = CONFLICT, response = inline(StockThresholdConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn set_low_stock_threshold(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path((outlet_id, item_id)): Path<(String, String)>,
    body: Result<ApiJson<LowStockThresholdUpdate>, Response>,
) -> Result<Json<StockLevelBody>, Response> {
    principal.require(Permission::StockManage)?;
    let ApiJson(body) = body?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let item_id = path_uuid(&item_id, "itemId")?;
    let threshold_milli = body
        .low_stock_threshold
        .as_deref()
        .map(|raw| quantity_field(raw, "lowStockThreshold"))
        .transpose()?;
    if threshold_milli.is_some_and(|milli| milli < 0) {
        return Err(ApiError::StockQuantityInvalid.into_response_in_field("lowStockThreshold"));
    }

    let (tx, person) = principal
        .begin_write(&database, Permission::StockManage)
        .await?;
    ensure_writable(&tx).await?;
    open_outlet(&tx, &person, outlet_id).await?;
    let items = ledger::items(&tx, &[item_id]).await?;
    ledger::ensure_one_stocked(&items, item_id)?;
    let levels = ledger::lock_levels(&tx, outlet_id, &[item_id])
        .await
        .map_err(database_error)?;
    let before = ledger::level_of(&levels, item_id)?.low_stock_threshold_milli;
    if before != threshold_milli {
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "update stock_level set low_stock_threshold_milli = $4
             where tenant_id = $1 and outlet_id = $2 and item_id = $3",
            [
                tx.tenant_id().into(),
                outlet_id.into(),
                item_id.into(),
                threshold_milli.into(),
            ],
        ))
        .await
        .map_err(database_error)?;
        audit::record(
            &tx,
            person.actor(),
            "stock_level.update",
            "stock_level",
            item_id,
            Some(json!({
                "outletId": outlet_id.to_string(),
                "lowStockThreshold": before.map(quantity_text),
            })),
            Some(json!({
                "outletId": outlet_id.to_string(),
                "lowStockThreshold": threshold_milli.map(quantity_text),
            })),
        )
        .await
        .map_err(database_error)?;
    }
    let row = find_level(&tx, outlet_id, item_id).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(StockLevelBody::new(
        row.level(Costs::of(&person)),
        Meta::default(),
    )))
}

#[utoipa::path(
    get,
    path = "/stock-alerts",
    operation_id = "listStockAlerts",
    tag = crate::api::STOCK_TAG,
    summary = "List the items that are low or negative",
    description = "Returns one page of the levels that are low or below 0 in the outlets the user works in, the list the owner opens after a low-stock alert. It needs `stock.view`. A cashier device calls it for its staff member and gets the alerts of its own outlet. Only stocked, active items in outlets that are not archived are listed, and an item with no threshold is listed only while it is negative. `outletId` limits the list to one outlet. `isNegative` `true` lists the levels below 0 only, and `false` those that are low and not below 0. An outlet the user does not work in, or another one than that of the device, answers 403 `E-180002`, and an unknown one, or one of another tenant, answers 404 `E-180001`. The order is the outlet name, the item name, both without regard to letter case, then the ids, so levels that tie never skip or repeat across pages. It works when the tenant is `read_only`.",
    params(StockAlertListQuery, StaffPrincipal<AnyPrincipal>),
    security(("session" = []), ("bearer" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of stock alerts.", body = StockAlertListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StockAlertReadRefused)),
        (status = NOT_FOUND, response = inline(OutletMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn list_stock_alerts(
    principal: StaffPrincipal<AnyPrincipal>,
    State(database): State<Database>,
    query: Result<ApiQuery<StockAlertListQuery>, Response>,
) -> Result<Json<StockAlertListBody>, Response> {
    principal.require(Permission::StockView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let outlet_id = query
        .outlet_id
        .as_deref()
        .map(|id| path_uuid(id, "outletId"))
        .transpose()?;
    let person = principal.person_for_read();

    let mut sql = format!(
        "{LEVEL_COLUMNS}
         join outlet o on o.tenant_id = l.tenant_id and o.id = l.outlet_id
         where l.tenant_id = $1 and {ALERTED} and o.archived_at is null"
    );
    let mut values: Vec<Value> = vec![person.tenant_id.into()];
    if let Some(outlet_id) = outlet_id {
        values.push(outlet_id.into());
        sql.push_str(&format!(" and l.outlet_id = ${}", values.len()));
    } else if !person.has_all_outlets() {
        values.push(person.outlet_ids.clone().into());
        sql.push_str(&format!(
            " and l.outlet_id = any(${}::uuid[])",
            values.len()
        ));
    }

    match query.is_negative {
        Some(true) => sql.push_str(" and l.is_negative"),
        Some(false) => sql.push_str(" and not l.is_negative"),
        None => {}
    }

    let tx = TenantTx::begin(&database, person.tenant_id)
        .await
        .map_err(database_error)?;
    if let Some(outlet_id) = outlet_id {
        find_in_scope(&tx, person, outlet_id, false).await?;
    }
    let (rows, total) = paging
        .fetch_sql::<LevelRow>(
            &tx,
            &sql,
            "lower(o.name), lower(i.name), l.outlet_id, l.item_id",
            values,
        )
        .await?;
    tx.commit().await.map_err(database_error)?;
    let alerts = rows.iter().map(LevelRow::alert).collect();
    Ok(Json(StockAlertListBody::new(alerts, paging.meta(total))))
}
