// `createStockCount`, `listStockCounts` and `getStockCount` (`docs/contract/stock.md`,
// "Operations"). A count is one submit with no draft: it reads what is on hand of each counted
// item under the lock of its level, writes one `count` movement of the difference, and stores the
// count with the difference fixed, so a sale or a refund that syncs later never changes it. A count
// from a till compares with what was on hand at its own time, so it leaves alone what moved since.

use std::collections::{HashMap, HashSet};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, Order, QueryFilter, QueryOrder,
    QuerySelect, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};

use super::{
    Costs, StockMissing, StockMovementType, StockReadRefused, StockWriteConflict,
    StockWriteRefused, check_occurred_at,
    ledger::{self, Clock, Level},
    open_outlet, quantity_field, quantity_text, record_hash,
};
use crate::{
    api::{
        business_dates::filter_range,
        create::{self, CreateHash, Created},
        cursor::{Cursor, CursorPaging},
        devices::principal::push_closed,
        envelope::{Meta, array_result, capped_array_result, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidQueryOrCursorRequest,
            InvalidQueryRequest, NotSignedIn, PayloadTooLarge, database_error, invalid_field,
            response_examples,
        },
        fields::{body_uuid, display_text, path_uuid},
        json::ApiJson,
        outlets::{OutletMissing, find_in_scope},
        paging::sort_key,
        principal::{Principal, StaffPrincipal},
        query::ApiQuery,
        read_only::ensure_writable,
        subscription::utc_text,
        sync::instant::{CLOCK_AHEAD, CLOCK_BEHIND},
    },
    audit,
    db::{
        Database, TenantTx,
        entity::{stock_count, stock_count_line, stock_movement},
    },
    identity::Person,
    permission::Permission,
};

/// The most lines one count holds.
const LINES_MAX: usize = 500;
/// The longest name of a count.
const NAME_MAX: usize = 100;

impl CreateHash for stock_count::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        Some(&self.create_hash)
    }
}

fn count_lines() -> utoipa::openapi::Schema {
    capped_array_result(
        StockCountLineCreate::name(),
        "The items counted, 1 to 500 lines, one line for each item.",
        json!([{"itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01", "countedQuantity": "8.5"}]),
        LINES_MAX,
    )
}

/// Request body of `createStockCount`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StockCountCreate {
    /// Id of the count, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    id: String,
    /// A label for the count, 1 to 100 characters with no blank at either end and no control character. Null or absent when there is none.
    #[schema(min_length = 1, max_length = 100, examples("Weekly count"))]
    name: Option<String>,
    /// When the shelf was counted, as an RFC 3339 instant in UTC. A cashier device sends it with every count, by the same clock as `soldAt`. The back office never sends it. Null or absent means now. It is at most 5 minutes ahead of the server and at most 7 days back.
    #[schema(format = DateTime, examples("2026-12-21T04:00:00.000Z"))]
    occurred_at: Option<String>,
    #[schema(schema_with = count_lines)]
    lines: Vec<StockCountLineCreate>,
}

/// One counted item of a stock count.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StockCountLineCreate {
    /// The item or ingredient counted. It must be stocked. An archived item is accepted.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    item_id: String,
    /// The quantity found on the shelf in the unit of the item, 0 or more, with up to 9 whole digits and 3 decimals.
    #[schema(pattern = "^-?[0-9]{1,9}(\\.[0-9]{1,3})?$", examples("8.5"))]
    counted_quantity: String,
}

/// What a count found for one item.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StockCountLine {
    /// The item or ingredient counted.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    item_id: String,
    /// The name of the item when it was counted, which a later rename does not change.
    #[schema(min_length = 1, max_length = 120, examples("Sugar"))]
    item_name: String,
    /// The quantity on hand at `countedAt`.
    #[schema(pattern = "^-?[0-9]{1,12}(\\.[0-9]{1,3})?$", examples("10"))]
    expected_quantity: String,
    /// The quantity that was entered.
    #[schema(pattern = "^[0-9]{1,9}(\\.[0-9]{1,3})?$", examples("8.5"))]
    counted_quantity: String,
    /// `countedQuantity` minus `expectedQuantity`. It is fixed when the count is applied, and a sale or a refund that syncs later does not change it.
    #[schema(pattern = "^-?[0-9]{1,9}(\\.[0-9]{1,3})?$", examples("-1.5"))]
    difference: String,
    /// `difference` times the average cost of the item when the count was applied, or times its typed cost while the average was 0, in rupiah, signed and rounded to 4 decimals, so a loss is negative. `0` when no movement is written. Null without `costs.view`.
    #[schema(
        required = true,
        pattern = "^-?[0-9]+(\\.[0-9]{1,4})?$",
        examples("-1650")
    )]
    difference_cost_amount: Option<String>,
    /// The `count` movement of the difference in the stock ledger. Null when no movement is written: `difference` is 0, or the item already had a count with a later `countedAt`.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a01")
    )]
    movement_id: Option<String>,
}

/// A stock count of an outlet. It is final once made.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StockCount {
    /// Id of the count.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    id: String,
    /// The outlet that was counted.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// The label of the count. Null when it has none.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 100,
        examples("Weekly count")
    )]
    name: Option<String>,
    /// The staff member who made the count.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")
    )]
    counted_by: String,
    /// When the shelf was counted: the `occurredAt` that the cashier device sent, or the time when the server applied the count.
    #[schema(format = DateTime, examples("2026-12-21T09:00:00.000Z"))]
    counted_at: String,
    /// The business day of the outlet that holds `countedAt`, by the cut-off and the time zone the outlet had then.
    #[schema(format = Date, examples("2026-12-21"))]
    business_date: String,
    /// The sum of the `differenceCostAmount` of the lines, in rupiah, signed. Null without `costs.view`.
    #[schema(
        required = true,
        pattern = "^-?[0-9]+(\\.[0-9]{1,4})?$",
        examples("-1650")
    )]
    total_difference_cost_amount: Option<String>,
    /// How many devices of the outlet may still have held unsent operations when the count was applied: their last push said so, or they had a shift open there and had not synced for 30 minutes. A sale or a refund made on such a device before the count and synced after it changes the stock after the count, so the count can be off by it. The cashier device that sends the count is left out, because what it still holds came after the count.
    #[schema(format = Int32, minimum = 0, examples(0))]
    pending_device_count: i32,
    /// How many items the count holds, also in the list, where `lines` is empty.
    #[schema(format = Int32, minimum = 1, maximum = 500, examples(1))]
    line_count: i32,
    #[schema(schema_with = found_lines)]
    lines: Vec<StockCountLine>,
}

fn found_lines() -> utoipa::openapi::Schema {
    array_result(
        StockCountLine::name(),
        "What the count found for each item, by item name. Empty in the list.",
        json!([line_example()]),
    )
}

fn count_example(lines: Value) -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "name": "Weekly count",
        "countedBy": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20",
        "countedAt": "2026-12-21T09:00:00.000Z",
        "businessDate": "2026-12-21",
        "totalDifferenceCostAmount": "-1650",
        "pendingDeviceCount": 0,
        "lineCount": 1,
        "lines": lines,
    })
}

fn line_example() -> Value {
    json!({
        "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
        "itemName": "Sugar",
        "expectedQuantity": "10",
        "countedQuantity": "8.5",
        "difference": "-1.5",
        "differenceCostAmount": "-1650",
        "movementId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a01",
    })
}

success_body!(
    pub(in crate::api) StockCountBody,
    "Body of a successful response that returns one stock count.",
    StockCount,
    object_result(
        StockCount::name(),
        "The stock count.",
        count_example(json!([line_example()]))
    )
);

success_body!(
    pub(in crate::api) StockCountListBody,
    "Body of a successful response that returns stock counts.",
    Vec<StockCount>,
    array_result(
        StockCount::name(),
        "The stock counts, with no lines.",
        json!([count_example(json!([]))])
    )
);

response_examples!(
    CreateCountInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), a path parameter is malformed (`E-100008`), a counted quantity is negative, the difference would be larger than a movement holds, or a cost is too large to keep (`E-220003`), or the lines are empty, more than 500, or name an item twice (`E-220006`). The `field` of a line names its position, such as `lines.2.countedQuantity`.",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "quantity",
            "A counted quantity is negative, or the difference or a cost is out of range.",
            ApiError::StockQuantityInvalid
        ),
        (
            "lines",
            "The lines are empty, too many, or repeat an item.",
            ApiError::StockLinesInvalid
        ),
    ]
);

response_examples!(
    StockCountMissing,
    "The outlet does not exist or belongs to another tenant (`E-180001`), or the count is not in this outlet (`E-220001`, on `stockCountId`).",
    [
        (
            "outletMissing",
            "The outlet does not exist.",
            ApiError::OutletNotFound
        ),
        (
            "countMissing",
            "The count is not in this outlet.",
            ApiError::StockItemNotFound
        ),
    ]
);

struct CountLine {
    item_id: Uuid,
    counted_milli: i64,
}

struct Count {
    name: Option<String>,
    occurred_at: Option<String>,
    lines: Vec<CountLine>,
}

// The body in the order of its fields, so the first rule it breaks is the one named. A line is
// named by its position.
fn read_count(body: StockCountCreate) -> Result<Count, Response> {
    let name = body
        .name
        .map(|text| display_text(text, "name", NAME_MAX))
        .transpose()?;
    if body.lines.is_empty() || body.lines.len() > LINES_MAX {
        return Err(ApiError::StockLinesInvalid.into());
    }
    let mut seen = HashSet::new();
    let mut lines = Vec::with_capacity(body.lines.len());
    for (index, line) in body.lines.iter().enumerate() {
        let item_field = format!("lines.{index}.itemId");
        let item_id = body_uuid(&line.item_id, item_field.clone())?;
        if !seen.insert(item_id) {
            return Err(ApiError::StockLinesInvalid.into_response_in_field(item_field));
        }
        let quantity_path = format!("lines.{index}.countedQuantity");
        let counted_milli = quantity_field(&line.counted_quantity, quantity_path.clone())?;
        if counted_milli < 0 {
            return Err(ApiError::StockQuantityInvalid.into_response_in_field(quantity_path));
        }
        lines.push(CountLine {
            item_id,
            counted_milli,
        });
    }
    Ok(Count {
        name,
        occurred_at: body.occurred_at,
        lines,
    })
}

// The values of a count that its hash covers: the outlet, the name, the lines in ascending order of
// item, with the numbers as the API writes them, so `1.50` and `1.5` are one value, and the time.
fn count_hash(outlet_id: Uuid, count: &Count) -> Vec<u8> {
    let mut lines: Vec<&CountLine> = count.lines.iter().collect();
    lines.sort_by_key(|line| line.item_id);
    let values = json!({
        "outletId": outlet_id.to_string(),
        "name": count.name,
        "lines": lines
            .iter()
            .map(|line| json!({
                "itemId": line.item_id.to_string(),
                "countedQuantity": quantity_text(line.counted_milli),
            }))
            .collect::<Vec<Value>>(),
    });
    record_hash(values, count.occurred_at.as_deref())
}

// A stored count with the lines it shows. The create, the repeat and the get read the lines the
// same way, so they answer alike.
struct Stored {
    header: stock_count::Model,
    lines: Vec<stock_count_line::Model>,
}

impl Stored {
    fn view(&self, costs: Costs) -> StockCount {
        let line_count = i32::try_from(self.lines.len()).unwrap_or(i32::MAX);
        count_of(&self.header, &self.lines, line_count, costs)
    }

    async fn read(tx: &TenantTx, header: stock_count::Model) -> Result<Self, ApiError> {
        let lines = stock_count_line::Entity::find()
            .filter(stock_count_line::Column::StockCountId.eq(header.id))
            .order_by_asc(sort_key(stock_count_line::Column::ItemName))
            .order_by_asc(stock_count_line::Column::ItemId)
            .all(tx)
            .await
            .map_err(database_error)?;
        Ok(Self { header, lines })
    }
}

// How many lines each count of a page holds.
async fn line_counts(
    tx: &TenantTx,
    counts: &[stock_count::Model],
) -> Result<HashMap<Uuid, i32>, ApiError> {
    let ids: Vec<Uuid> = counts.iter().map(|count| count.id).collect();
    let rows: Vec<(Uuid, i64)> = stock_count_line::Entity::find()
        .select_only()
        .column(stock_count_line::Column::StockCountId)
        .column_as(stock_count_line::Column::ItemId.count(), "lines")
        .filter(stock_count_line::Column::TenantId.eq(tx.tenant_id()))
        .filter(stock_count_line::Column::StockCountId.is_in(ids))
        .group_by(stock_count_line::Column::StockCountId)
        .into_tuple()
        .all(tx)
        .await
        .map_err(database_error)?;
    Ok(rows
        .into_iter()
        .map(|(id, lines)| (id, i32::try_from(lines).unwrap_or(i32::MAX)))
        .collect())
}

fn count_of(
    header: &stock_count::Model,
    lines: &[stock_count_line::Model],
    line_count: i32,
    costs: Costs,
) -> StockCount {
    StockCount {
        id: header.id.to_string(),
        outlet_id: header.outlet_id.to_string(),
        name: header.name.clone(),
        counted_by: header.counted_by.to_string(),
        counted_at: utc_text(header.counted_at),
        business_date: header.business_date.to_string(),
        total_difference_cost_amount: costs.show(header.total_difference_cost_e4.into()),
        pending_device_count: header.pending_device_count,
        line_count,
        lines: lines
            .iter()
            .map(|line| StockCountLine {
                item_id: line.item_id.to_string(),
                item_name: line.item_name.clone(),
                expected_quantity: quantity_text(line.expected_milli),
                counted_quantity: quantity_text(line.counted_milli),
                difference: quantity_text(line.difference_milli),
                difference_cost_amount: costs.show(line.difference_cost_e4.into()),
                movement_id: line.movement_id.map(|id| id.to_string()),
            })
            .collect(),
    }
}

// What one item of a count found, worked out from its locked level.
struct Found {
    item_id: Uuid,
    item_name: String,
    expected_milli: i64,
    counted_milli: i64,
    difference_milli: i64,
    // What the count changes: the difference, or 0 for an item that has a later count.
    delta_milli: i64,
    on_hand_after_milli: i64,
    average_cost_e4: i64,
    unit_cost_e4: i64,
    difference_cost_e4: i64,
}

// What happened to an item after the time of a count from a till.
#[derive(Clone, Copy, Default)]
struct Since {
    delta_milli: i64,
    is_counted: bool,
}

// What happened to each item after `at`. The caller holds the lock of the outlet, which every
// writer of stock takes, so nothing moves between the levels it read and this sum.
//
// A row with the very same time counts as before the count. A till sends its records in the order
// things happened, so what the server holds already came first. A second count of one time would
// otherwise take the difference of the first one off again.
//
// The time of a sale is the one of its till, however wrong. What the server held already when the
// count was made did not happen after it, so a till whose clock runs hours ahead does not put its
// sales after every count. The count may come from a clock that runs ahead a little itself.
async fn since(
    tx: &TenantTx,
    outlet_id: Uuid,
    item_ids: &[Uuid],
    at: TimeDateTimeWithTimeZone,
) -> Result<HashMap<Uuid, Since>, ApiError> {
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select i.item_id,
                    coalesce((select sum(m.quantity_delta_milli)
                              from stock_movement m
                              where m.tenant_id = $1 and m.outlet_id = $2
                                and m.item_id = i.item_id and m.occurred_at > $4
                                and m.created_at > $4 - $5::interval), 0)::bigint as delta_milli,
                    exists (select from stock_count c
                            join stock_count_line l
                                on l.tenant_id = c.tenant_id and l.stock_count_id = c.id
                            where c.tenant_id = $1 and c.outlet_id = $2 and c.counted_at > $4
                              and l.item_id = i.item_id) as is_counted
             from unnest($3::uuid[]) as i (item_id)",
            [
                tx.tenant_id().into(),
                outlet_id.into(),
                item_ids.to_vec().into(),
                at.into(),
                CLOCK_AHEAD.into(),
            ],
        ))
        .await
        .map_err(database_error)?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("", "item_id")?,
                Since {
                    delta_milli: row.try_get("", "delta_milli")?,
                    is_counted: row.try_get("", "is_counted")?,
                },
            ))
        })
        .collect::<Result<_, DbErr>>()
        .map_err(database_error)
}

// The devices of the outlet that may hold unsent operations and can still send them: those that had
// some at their last push, and those with an open shift here that have been quiet for two of the 15
// minute pushes of an online till, because they may be selling offline. A revoked device counts
// while its push window is open, because after that its operations can never arrive and counting it
// would warn for ever. A till moved to another outlet counts too, because its outbox keeps the
// operations of the outlet they were made in. `push_closed` drops a revoked device that has drained
// or can no longer push.
//
// `sender` is the till that sends the count, which is left out. It sends its records in the order
// things happened, so what it still holds came after the count.
async fn pending_device_count(
    tx: &TenantTx,
    outlet_id: Uuid,
    sender: Option<Uuid>,
) -> Result<i32, ApiError> {
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select d.revoked_at, d.drained_at
             from device d
             where d.tenant_id = $1 and d.id is distinct from $3
               and (d.last_pending_operation_count > 0
                    or (d.last_sync_at < now() - interval '30 minutes'
                        and exists (select 1 from shift h
                                    where h.tenant_id = d.tenant_id and h.device_id = d.id
                                      and h.outlet_id = $2 and h.status = 'open')))
               and (d.revoked_at is null or d.drained_at is null)
               and exists (select 1 from device_enrolment e
                           where e.tenant_id = d.tenant_id and e.device_id = d.id
                             and e.outlet_id = $2)",
            [tx.tenant_id().into(), outlet_id.into(), sender.into()],
        ))
        .await
        .map_err(database_error)?;
    let now = TimeDateTimeWithTimeZone::now_utc();
    let mut open = 0_i32;
    for row in &rows {
        let revoked_at = row.try_get("", "revoked_at").map_err(database_error)?;
        let drained_at = row.try_get("", "drained_at").map_err(database_error)?;
        if !push_closed(revoked_at, drained_at, now) {
            open = open.saturating_add(1);
        }
    }
    Ok(open)
}

// The difference of every line and the total, in the order of the lines. A difference that a
// movement cannot hold, or a cost that does not fit the column, refuses the count on the line.
//
// The level when the count was made is the level now less what happened since, and the difference
// goes on the level now. With nothing since, the item ends at the quantity counted. An item that
// has a later count changes nothing and costs nothing, because that count found the same loss.
fn work_out(
    count: &Count,
    items: &HashMap<Uuid, ledger::ItemInfo>,
    levels: &HashMap<Uuid, Level>,
    since: &HashMap<Uuid, Since>,
) -> Result<(Vec<Found>, i64), Response> {
    let mut found = Vec::with_capacity(count.lines.len());
    let mut total: i128 = 0;
    for (index, line) in count.lines.iter().enumerate() {
        let refused = || {
            ApiError::StockQuantityInvalid
                .into_response_in_field(format!("lines.{index}.countedQuantity"))
        };
        let level = ledger::level_of(levels, line.item_id)?;
        let since = since.get(&line.item_id).copied().unwrap_or_default();
        let expected_milli = level
            .on_hand_milli
            .checked_sub(since.delta_milli)
            .ok_or_else(refused)?;
        let difference_milli = line
            .counted_milli
            .checked_sub(expected_milli)
            .filter(|difference| difference.abs() <= ledger::MOVEMENT_MAX)
            .ok_or_else(refused)?;
        let delta_milli = if since.is_counted {
            0
        } else {
            difference_milli
        };
        let on_hand_after_milli =
            ledger::on_hand_after(level.on_hand_milli, delta_milli).ok_or_else(refused)?;
        let unit_cost_e4 = level.unit_cost_e4().unwrap_or(0);
        let difference_cost_e4 = i64::try_from(ledger::total_cost_e4(delta_milli, unit_cost_e4))
            .map_err(|_| refused())?;
        total += i128::from(difference_cost_e4);
        let item = items.get(&line.item_id).ok_or_else(|| {
            tracing::error!(item_id = %line.item_id, "the item of a count line is not there");
            ApiError::Internal
        })?;
        found.push(Found {
            item_id: line.item_id,
            item_name: item.name.clone(),
            expected_milli,
            counted_milli: line.counted_milli,
            difference_milli,
            delta_milli,
            on_hand_after_milli,
            average_cost_e4: level.average_cost_e4,
            unit_cost_e4,
            difference_cost_e4,
        });
    }
    let total = i64::try_from(total)
        .map_err(|_| ApiError::StockQuantityInvalid.into_response_in_field("lines"))?;
    Ok((found, total))
}

#[utoipa::path(
    post,
    path = "/outlets/{outletId}/stock-counts",
    operation_id = "createStockCount",
    tag = crate::api::STOCK_TAG,
    summary = "Record a stock count of an outlet",
    description = "Records what was found on the shelf for the items listed, in one step with no draft. For each line the quantity on hand at that moment is `expectedQuantity`, `difference` is `countedQuantity` minus it, and afterwards the quantity on hand is `countedQuantity`. A line with a difference writes one `count` movement of that change at the average cost of the item, or at its `costAmount` while the average is 0, and the average cost does not change. A line with no difference writes no movement. Items that are not listed are not changed. A stocked item with no stock level in the outlet yet is counted from 0, so the first stock of an item can come in by a count. The difference is fixed: a sale or a refund that syncs later changes the stock afterwards and does not alter it. A cashier device sends `occurredAt`, which becomes `countedAt`. Then `expectedQuantity` is the quantity on hand at that time, which is the one now less every movement after it, and the difference is added to the quantity on hand now. So what was sold or came in since stays, and the quantity on hand can end below 0. An item that has a count with a later `countedAt` keeps its quantity on hand, and its line has no movement and a cost of 0. An `occurredAt` more than 5 minutes ahead of the server or more than 7 days back answers 400 `E-100005`, and the shelf has to be counted again. It needs `stock.manage`, and the outlet must be one the user works in. A cashier device calls it for the staff member who is signed in on it, whom `x-lumio-staff` names: the role of that person needs `stock.manage`, and the outlet is the one of the device. `pendingDeviceCount` says how many devices of the outlet, the one that calls left out, may still hold unsent operations, so the client can warn that the count may be off by sales and refunds that arrive later. Each item must be stocked and be named once. An archived item is accepted. An item that does not exist answers 404 `E-220001` and one that is not stocked answers 409 `E-220002`, each on `lines.<n>.itemId`. A counted quantity below 0 answers 400 `E-220003` on `lines.<n>.countedQuantity`, and so does one that differs from the quantity on hand by more than 999999999999 thousandths of a unit, which is the most a movement holds, or whose cost is too large to keep (on the line, or on `lines` for the total). Lines that are empty, more than 500, or name an item twice answer 400 `E-220006`, on `lines` or on the second `lines.<n>.itemId`. An archived outlet answers 409 `E-180004`, and a tenant in `read_only` answers 403 `E-100010`. Nothing is written when any line fails. A repeat of the same `id` with the same outlet, name, `occurredAt` and lines, the lines in any order, answers 200 with the stored count and changes nothing. The same `id` with other values answers 409 `E-100009`. The cost fields are null without `costs.view`. The write is recorded as `stock_count.create`, with the quantities and without any cost. From a cashier device the entry names the device too.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet that was counted.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        StaffPrincipal,
    ),
    request_body(
        content = StockCountCreate,
        description = "The count and its lines.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
            "name": "Weekly count",
            "lines": [{
                "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
                "countedQuantity": "8.5",
            }],
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = CREATED, description = "The count is recorded.", body = StockCountBody),
        (status = OK, description = "The `id` and the values repeat an earlier count, so the stored count is returned and nothing changed.", body = StockCountBody),
        (status = BAD_REQUEST, response = inline(CreateCountInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StockWriteRefused)),
        (status = NOT_FOUND, response = inline(StockMissing)),
        (status = CONFLICT, response = inline(StockWriteConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn create_stock_count(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    body: Result<ApiJson<StockCountCreate>, Response>,
) -> Result<(StatusCode, Json<StockCountBody>), Response> {
    principal.require(Permission::StockManage)?;
    let ApiJson(body) = body?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let id = body_uuid(&body.id, "id")?;
    let count = read_count(body)?;
    let hash = count_hash(outlet_id, &count);

    let (tx, person) = principal
        .begin_write(&database, Permission::StockManage)
        .await?;
    check_occurred_at(&person, count.occurred_at.as_deref())?;
    let costs = Costs::of(&person);
    ensure_writable(&tx).await?;
    open_outlet(&tx, &person, outlet_id).await?;
    let (status, stored) = match create::find::<stock_count::Entity>(&tx, id, &hash).await? {
        Some(header) => (StatusCode::OK, Stored::read(&tx, header).await?),
        None => apply(&tx, &person, outlet_id, id, &count, &hash).await?,
    };
    tx.commit().await.map_err(database_error)?;
    Ok((
        status,
        Json(StockCountBody::new(stored.view(costs), Meta::default())),
    ))
}

// The first write of a count that no stored count answers. The levels are locked in item order
// before anything is read from them, and the header comes after them because it holds the total and
// the pending devices, which only the locked rows give, and the app role cannot change a count
// afterwards. A twin that committed while this one waited for the levels has stored the header
// already, so the insert answers with it, and nothing else of this request has been written yet.
async fn apply(
    tx: &TenantTx,
    person: &Person,
    outlet_id: Uuid,
    count_id: Uuid,
    count: &Count,
    hash: &[u8],
) -> Result<(StatusCode, Stored), Response> {
    let wanted: Vec<(String, Uuid)> = count
        .lines
        .iter()
        .enumerate()
        .map(|(index, line)| (format!("lines.{index}.itemId"), line.item_id))
        .collect();
    let item_ids: Vec<Uuid> = count.lines.iter().map(|line| line.item_id).collect();
    let items = ledger::items(tx, &item_ids).await?;
    ledger::ensure_stocked(&items, &wanted)?;

    let levels = ledger::lock_levels(tx, outlet_id, &item_ids)
        .await
        .map_err(database_error)?;
    let (clock, since) = match count.occurred_at.as_deref() {
        None => (ledger::clock(tx, outlet_id).await?, HashMap::new()),
        Some(at) => {
            // Never the time of the server in its place: the count would then wipe out what moved
            // since the shelf was counted.
            let clock = ledger::till_clock(tx, outlet_id, at, CLOCK_BEHIND)
                .await?
                .ok_or_else(|| {
                    invalid_field(
                        "occurredAt",
                        "`occurredAt` of a count is at most 5 minutes ahead and 7 days back."
                            .to_owned(),
                    )
                })?;
            let since = since(tx, outlet_id, &item_ids, clock.at).await?;
            (clock, since)
        }
    };
    let pending_devices = pending_device_count(tx, outlet_id, person.device_id).await?;
    let (found, total_e4) = work_out(count, &items, &levels, &since)?;

    let header = stock_count::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(count_id),
        outlet_id: Set(outlet_id),
        name: Set(count.name.clone()),
        counted_by: Set(person.staff_id),
        counted_at: Set(clock.at),
        business_date: Set(clock.business_date),
        total_difference_cost_e4: Set(total_e4),
        pending_device_count: Set(pending_devices),
        create_hash: Set(hash.to_vec()),
        ..Default::default()
    };
    let header = match create::insert::<stock_count::Entity>(tx, count_id, header, hash).await? {
        Created::New(header) => header,
        // The handler commits this transaction. That is safe only because nothing has been written
        // before the header insert.
        Created::Repeat(header) => return Ok((StatusCode::OK, Stored::read(tx, header).await?)),
    };

    let movement_ids = write_movements(tx, person, outlet_id, count_id, &clock, &found).await?;
    stock_count_line::Entity::insert_many(found.iter().map(|line| stock_count_line::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        stock_count_id: Set(count_id),
        item_id: Set(line.item_id),
        item_name: Set(line.item_name.clone()),
        expected_milli: Set(line.expected_milli),
        counted_milli: Set(line.counted_milli),
        difference_milli: Set(line.difference_milli),
        difference_cost_e4: Set(line.difference_cost_e4),
        movement_id: Set(movement_ids.get(&line.item_id).copied()),
    }))
    .exec(tx)
    .await
    .map_err(database_error)?;
    audit::record(
        tx,
        person.actor(),
        "stock_count.create",
        "stock_count",
        count_id,
        None,
        Some(json!({
            "outletId": outlet_id.to_string(),
            "name": count.name,
            "pendingDeviceCount": pending_devices,
            "lines": found
                .iter()
                .map(|line| json!({
                    "itemId": line.item_id.to_string(),
                    "countedQuantity": quantity_text(line.counted_milli),
                    "difference": quantity_text(line.difference_milli),
                }))
                .collect::<Vec<Value>>(),
        })),
    )
    .await
    .map_err(database_error)?;
    Ok((StatusCode::CREATED, Stored::read(tx, header).await?))
}

// The `count` movement of every line that changes its item, and the new level. The other lines
// write neither. Answers the movement of each item.
async fn write_movements(
    tx: &TenantTx,
    person: &Person,
    outlet_id: Uuid,
    count_id: Uuid,
    clock: &Clock,
    found: &[Found],
) -> Result<HashMap<Uuid, Uuid>, Response> {
    let changed: Vec<&Found> = found.iter().filter(|line| line.delta_milli != 0).collect();
    let mut movement_ids: HashMap<Uuid, Uuid> = HashMap::new();
    if changed.is_empty() {
        return Ok(movement_ids);
    }
    ledger::write_levels(
        tx,
        outlet_id,
        &changed
            .iter()
            .map(|line| (line.item_id, line.on_hand_after_milli, line.average_cost_e4))
            .collect::<Vec<_>>(),
    )
    .await
    .map_err(database_error)?;
    let rows = stock_movement::Entity::insert_many(changed.iter().map(|line| {
        stock_movement::ActiveModel {
            tenant_id: Set(tx.tenant_id()),
            outlet_id: Set(outlet_id),
            item_id: Set(line.item_id),
            kind: Set(StockMovementType::Count.name().to_owned()),
            reason: Set(None),
            quantity_delta_milli: Set(line.delta_milli),
            wasted_quantity_milli: Set(None),
            unit_cost_e4: Set(line.unit_cost_e4),
            average_cost_after_e4: Set(line.average_cost_e4),
            is_negative_after: Set(line.on_hand_after_milli < 0),
            document_id: Set(Some(count_id)),
            staff_id: Set(Some(person.staff_id)),
            occurred_at: Set(clock.at),
            business_date: Set(clock.business_date),
            ..Default::default()
        }
    }))
    .exec_with_returning(tx)
    .await
    .map_err(database_error)?;
    movement_ids.extend(rows.into_iter().map(|row| (row.item_id, row.id)));
    Ok(movement_ids)
}

/// Query of `listStockCounts`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StockCountListQuery {
    /// Where the page starts: the `meta.nextCursor` of the previous page, sent unchanged. Absent starts at the newest count.
    #[param(example = "1797674400123456~0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")]
    cursor: Option<String>,
    /// How many counts a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    limit: Option<u64>,
    /// Only the counts whose business date is this day or later, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-01")]
    business_date_from: Option<String>,
    /// Only the counts whose business date is this day or earlier, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-31")]
    business_date_to: Option<String>,
}

#[utoipa::path(
    get,
    path = "/outlets/{outletId}/stock-counts",
    operation_id = "listStockCounts",
    tag = crate::api::STOCK_TAG,
    summary = "List the stock counts of an outlet",
    description = "Returns one page of the counts of the outlet, the newest first, each with an empty `lines`. Read one count to see its lines. It needs `stock.view`, and the outlet must be one the user works in. The date filters bound `businessDate` and include both days. `businessDateFrom` after `businessDateTo`, and a date that is not written `YYYY-MM-DD` or does not exist, answer 400 `E-100008`. The order is `countedAt`, then `id` in the same direction, so counts with the same time never skip or repeat across pages. A count from a cashier device has the time it was made there, so a till that was offline adds counts days back. A malformed `cursor` answers 400 `E-100011`. The page holds no total: `meta.hasMore` says whether counts follow, and `meta.nextCursor` is the `cursor` of the next page. `totalDifferenceCostAmount` is null without `costs.view`. It works when the tenant is `read_only`.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        StockCountListQuery,
    ),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of stock counts.", body = StockCountListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryOrCursorRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StockReadRefused)),
        (status = NOT_FOUND, response = inline(OutletMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn list_stock_counts(
    principal: Principal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    query: Result<ApiQuery<StockCountListQuery>, Response>,
) -> Result<Json<StockCountListBody>, Response> {
    principal.require(Permission::StockView)?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let ApiQuery(query) = query?;
    let paging = CursorPaging::new(query.cursor.as_deref(), query.limit)?;
    let session = &principal.session;
    let costs = Costs::of(session);

    let select = filter_range(
        stock_count::Entity::find().filter(stock_count::Column::OutletId.eq(outlet_id)),
        stock_count::Column::BusinessDate,
        stock_count::Column::CountedAt,
        query.business_date_from.as_deref(),
        query.business_date_to.as_deref(),
    )?;
    let select = paging.page(
        select,
        Order::Desc,
        stock_count::Column::CountedAt,
        stock_count::Column::Id,
    );

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    find_in_scope(&tx, session, outlet_id, false).await?;
    let mut rows = select.all(&tx).await.map_err(database_error)?;
    let meta = paging.finish(&mut rows, |row| Cursor::new(row.counted_at, row.id));
    let line_counts = line_counts(&tx, &rows).await?;
    tx.commit().await.map_err(database_error)?;
    let counts = rows
        .iter()
        .map(|header| {
            let line_count = line_counts.get(&header.id).copied().unwrap_or_default();
            count_of(header, &[], line_count, costs)
        })
        .collect();
    Ok(Json(StockCountListBody::new(counts, meta)))
}

#[utoipa::path(
    get,
    path = "/outlets/{outletId}/stock-counts/{stockCountId}",
    operation_id = "getStockCount",
    tag = crate::api::STOCK_TAG,
    summary = "Get a stock count with its lines",
    description = "Returns one count with what it found for each item, ordered by item name without regard to letter case. It needs `stock.view`, and the outlet must be one the user works in. A count that does not exist, belongs to another tenant, or was made in another outlet answers 404 `E-220001` on `stockCountId`. The cost fields are null without `costs.view`. It works when the tenant is `read_only`.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        ("stockCountId" = String, Path, format = "uuid", description = "The count.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01"),
    ),
    security(("session" = [])),
    responses(
        (status = OK, description = "The stock count.", body = StockCountBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StockReadRefused)),
        (status = NOT_FOUND, response = inline(StockCountMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn get_stock_count(
    principal: Principal,
    State(database): State<Database>,
    Path((outlet_id, count_id)): Path<(String, String)>,
) -> Result<Json<StockCountBody>, Response> {
    principal.require(Permission::StockView)?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let count_id = path_uuid(&count_id, "stockCountId")?;
    let session = &principal.session;

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    find_in_scope(&tx, session, outlet_id, false).await?;
    let header = stock_count::Entity::find_by_id((tx.tenant_id(), count_id))
        .filter(stock_count::Column::OutletId.eq(outlet_id))
        .one(&tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| ApiError::StockItemNotFound.into_response_in_field("stockCountId"))?;
    let stored = Stored::read(&tx, header).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(StockCountBody::new(
        stored.view(Costs::of(session)),
        Meta::default(),
    )))
}

#[cfg(test)]
mod tests {
    use utoipa::PartialSchema;

    use super::*;

    #[test]
    fn the_limits_of_the_schema_are_the_ones_the_code_enforces() {
        let schema = serde_json::to_value(StockCountCreate::schema()).unwrap();
        assert_eq!(schema["properties"]["name"]["maxLength"], NAME_MAX);
        assert_eq!(schema["properties"]["lines"]["maxItems"], LINES_MAX);
    }
}
