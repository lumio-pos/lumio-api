// `createStockReceipt`, `createStockAdjustment` and `createWasteEntry` (`docs/contract/stock.md`,
// "Operations"). Each one is a transaction: the document is claimed first, the levels it touches
// are locked in item order (`ledger::lock_levels`), the new quantity and average are worked out
// from the locked rows, and the movements, the levels and the audit entry are written together.

use std::collections::{HashMap, HashSet};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ActiveValue::{NotSet, Set},
    ColumnTrait, EntityTrait, QueryFilter,
    prelude::Uuid,
};
use serde::Deserialize;
use serde_json::{Value, json};
use utoipa::ToSchema;

use super::{
    Costs, NOTE_MAX, REFERENCE_MAX, StockMissing, StockMovementBody, StockMovementListBody,
    StockMovementType, StockReason, StockWriteConflict, StockWriteRefused, check_occurred_at,
    cost_field, cost_text,
    ledger::{self, Clock},
    movement_of, open_outlet, quantity_field, quantity_text, record_hash,
};
use crate::{
    api::{
        create::{self, CreateHash, Created},
        envelope::{Meta, capped_array_result},
        error::{
            ApiError, DatabaseUnavailable, Internal, NotSignedIn, PayloadTooLarge, database_error,
            response_examples,
        },
        fields::{body_uuid, optional_text, path_uuid},
        json::ApiJson,
        principal::StaffPrincipal,
        read_only::ensure_writable,
    },
    audit,
    db::{
        Database, TenantTx,
        entity::{stock_movement, stock_receipt},
    },
    identity::Person,
    permission::Permission,
};

/// The most lines one goods receipt holds.
const LINES_MAX: usize = 200;

impl CreateHash for stock_receipt::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        Some(&self.create_hash)
    }
}

impl CreateHash for stock_movement::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        self.create_hash.as_deref()
    }
}

fn receipt_lines() -> utoipa::openapi::Schema {
    capped_array_result(
        StockReceiptLineCreate::name(),
        "The goods received, 1 to 200 lines, one line for each item.",
        json!([{"itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01", "quantity": "10", "unitCostAmount": "1000"}]),
        LINES_MAX,
    )
}

/// Request body of `createStockReceipt`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StockReceiptCreate {
    /// Id of the receipt, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8b01")
    )]
    id: String,
    /// The supplier invoice or delivery note number, 1 to 100 characters with no blank at either end and no control character. Null or absent when there is none. Every movement of the receipt carries it.
    #[schema(min_length = 1, max_length = 100, examples("INV-2026-0412"))]
    reference: Option<String>,
    /// Free text, 1 to 500 characters with no blank at either end and no control character. Null or absent when there is none. Every movement of the receipt carries it.
    #[schema(
        min_length = 1,
        max_length = 500,
        examples("Delivered by the morning truck")
    )]
    note: Option<String>,
    /// When the goods came in, as an RFC 3339 instant in UTC. A cashier device sends it with every receipt, by the same clock as `soldAt`. The back office never sends it. Null or absent means now, and so does a time more than 5 minutes ahead of the server or more than 14 days back.
    #[schema(format = DateTime, examples("2026-12-21T04:00:00.000Z"))]
    occurred_at: Option<String>,
    #[schema(schema_with = receipt_lines)]
    lines: Vec<StockReceiptLineCreate>,
}

/// One line of a goods receipt.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StockReceiptLineCreate {
    /// The item or ingredient received. It must be stocked. An archived item is accepted.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    item_id: String,
    /// The quantity received in the unit of the item, above 0, with up to 9 whole digits and 3 decimals.
    #[schema(pattern = "^-?[0-9]{1,9}(\\.[0-9]{1,3})?$", examples("10"))]
    quantity: String,
    /// The price paid for one unit in rupiah, 0 or more, with up to 9 whole digits and 4 decimals. Null or absent when it is not known: the goods then come in at what one unit costs in the outlet, and the average cost stays. Send 0 for goods that were free.
    #[schema(pattern = "^-?[0-9]{1,9}(\\.[0-9]{1,4})?$", examples("1000"))]
    unit_cost_amount: Option<String>,
}

/// Request body of `createStockAdjustment`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StockAdjustmentCreate {
    /// Id of the adjustment, made by the client. It becomes the id of the movement. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a02")
    )]
    id: String,
    /// The item or ingredient to correct. It must be stocked. An archived item is accepted.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    item_id: String,
    /// The signed change of the quantity on hand, not 0, with up to 9 whole digits and 3 decimals.
    #[schema(pattern = "^-?[0-9]{1,9}(\\.[0-9]{1,3})?$", examples("-2.5"))]
    quantity_delta: String,
    #[schema(inline)]
    reason: StockReason,
    /// Free text, 1 to 500 characters with no blank at either end and no control character. Required when `reason` is `other`.
    #[schema(
        min_length = 1,
        max_length = 500,
        examples("Counted again after the delivery")
    )]
    note: Option<String>,
    /// When the stock was corrected, as an RFC 3339 instant in UTC. A cashier device sends it with every adjustment, by the same clock as `soldAt`. The back office never sends it. Null or absent means now, and so does a time more than 5 minutes ahead of the server or more than 14 days back.
    #[schema(format = DateTime, examples("2026-12-21T04:00:00.000Z"))]
    occurred_at: Option<String>,
}

/// Request body of `createWasteEntry`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct WasteEntryCreate {
    /// Id of the waste entry, made by the client. It becomes the id of the movement. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a03")
    )]
    id: String,
    /// The item or ingredient that was lost. It must be stocked. An archived item is accepted.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    item_id: String,
    /// The quantity lost in the unit of the item, above 0, with up to 9 whole digits and 3 decimals. The ledger stores it as a negative change.
    #[schema(pattern = "^-?[0-9]{1,9}(\\.[0-9]{1,3})?$", examples("1.5"))]
    quantity: String,
    #[schema(inline)]
    reason: StockReason,
    /// Free text, 1 to 500 characters with no blank at either end and no control character. Required when `reason` is `other`.
    #[schema(min_length = 1, max_length = 500, examples("Dropped the crate"))]
    note: Option<String>,
    /// When the stock was lost, as an RFC 3339 instant in UTC. A cashier device sends it with every waste entry, by the same clock as `soldAt`. The back office never sends it. Null or absent means now, and so does a time more than 5 minutes ahead of the server or more than 14 days back.
    #[schema(format = DateTime, examples("2026-12-21T04:00:00.000Z"))]
    occurred_at: Option<String>,
}

response_examples!(
    CreateReceiptInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), a path parameter is malformed (`E-100008`), a quantity is zero or negative or would take the quantity on hand out of range (`E-220003`), a unit cost is negative (`E-220004`), or the lines are empty, more than 200, or name an item twice (`E-220006`). The `field` of a line names its position, such as `lines.2.quantity`.",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "quantity",
            "A quantity is zero or negative, or out of range.",
            ApiError::StockQuantityInvalid
        ),
        (
            "unitCost",
            "A unit cost is negative.",
            ApiError::StockCostInvalid
        ),
        (
            "lines",
            "The lines are empty, too many, or repeat an item.",
            ApiError::StockLinesInvalid
        ),
    ]
);

response_examples!(
    CreateEntryInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), a path parameter is malformed (`E-100008`), the quantity is zero, has the wrong sign or would take the quantity on hand out of range (`E-220003`), or the reason does not fit the operation, is `refund`, or is `other` with no note (`E-220005`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "quantity",
            "The quantity is zero, has the wrong sign, or is out of range.",
            ApiError::StockQuantityInvalid
        ),
        (
            "reason",
            "The reason does not fit, or `other` has no note.",
            ApiError::StockReasonInvalid
        ),
    ]
);

// The same note of an adjustment or a waste entry, after the reason is known.
fn note_for(reason: StockReason, raw: Option<String>) -> Result<Option<String>, Response> {
    let note = optional_text(raw, "note", NOTE_MAX)?;
    if reason == StockReason::Other && note.is_none() {
        return Err(ApiError::StockReasonInvalid.into_response_in_field("note"));
    }
    Ok(note)
}

/// The place and time of the rows one write makes.
struct Stamp {
    tenant_id: Uuid,
    outlet_id: Uuid,
    staff_id: Uuid,
    clock: Clock,
}

/// What differs between the movements of the three writes.
struct Entry {
    item_id: Uuid,
    kind: StockMovementType,
    reason: Option<StockReason>,
    delta_milli: i64,
    unit_cost_e4: i64,
    average_after_e4: i64,
    is_negative_after: bool,
    note: Option<String>,
    reference: Option<String>,
    document_id: Option<Uuid>,
    // The id and the hash of a movement the client made.
    client: Option<(Uuid, Vec<u8>)>,
}

impl Entry {
    fn row(self, stamp: &Stamp) -> stock_movement::ActiveModel {
        let (id, create_hash) = match self.client {
            Some((id, hash)) => (Set(id), Some(hash)),
            None => (NotSet, None),
        };
        stock_movement::ActiveModel {
            tenant_id: Set(stamp.tenant_id),
            id,
            outlet_id: Set(stamp.outlet_id),
            item_id: Set(self.item_id),
            kind: Set(self.kind.name().to_owned()),
            reason: Set(self.reason.map(|reason| reason.name().to_owned())),
            quantity_delta_milli: Set(self.delta_milli),
            wasted_quantity_milli: Set(None),
            unit_cost_e4: Set(self.unit_cost_e4),
            average_cost_after_e4: Set(self.average_after_e4),
            is_negative_after: Set(self.is_negative_after),
            note: Set(self.note),
            reference: Set(self.reference),
            document_id: Set(self.document_id),
            staff_id: Set(Some(stamp.staff_id)),
            occurred_at: Set(stamp.clock.at),
            business_date: Set(stamp.clock.business_date),
            create_hash: Set(create_hash),
            ..Default::default()
        }
    }
}

struct ReceiptLine {
    item_id: Uuid,
    quantity_milli: i64,
    // The price paid. None when the person did not know it.
    unit_cost_e4: Option<i64>,
}

struct Receipt {
    reference: Option<String>,
    note: Option<String>,
    occurred_at: Option<String>,
    lines: Vec<ReceiptLine>,
}

// The body in the order of its fields, so the first rule it breaks is the one named. A line is
// named by its position.
fn read_receipt(body: StockReceiptCreate) -> Result<Receipt, Response> {
    let reference = optional_text(body.reference, "reference", REFERENCE_MAX)?;
    let note = optional_text(body.note, "note", NOTE_MAX)?;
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
        let quantity_path = format!("lines.{index}.quantity");
        let quantity_milli = quantity_field(&line.quantity, quantity_path.clone())?;
        if quantity_milli <= 0 {
            return Err(ApiError::StockQuantityInvalid.into_response_in_field(quantity_path));
        }
        let cost_path = format!("lines.{index}.unitCostAmount");
        let unit_cost_e4 = line
            .unit_cost_amount
            .as_deref()
            .map(|raw| cost_field(raw, cost_path.clone()))
            .transpose()?;
        if unit_cost_e4.is_some_and(|cost| cost < 0) {
            return Err(ApiError::StockCostInvalid.into_response_in_field(cost_path));
        }
        lines.push(ReceiptLine {
            item_id,
            quantity_milli,
            unit_cost_e4,
        });
    }
    Ok(Receipt {
        reference,
        note,
        occurred_at: body.occurred_at,
        lines,
    })
}

// The values of a receipt that its hash covers: the outlet, the texts, the lines in ascending order
// of item, with the numbers as the API writes them, so `1.50` and `1.5` are one value, and the
// time.
fn receipt_hash(outlet_id: Uuid, receipt: &Receipt) -> Vec<u8> {
    let mut lines: Vec<&ReceiptLine> = receipt.lines.iter().collect();
    lines.sort_by_key(|line| line.item_id);
    let values = json!({
        "outletId": outlet_id.to_string(),
        "reference": receipt.reference,
        "note": receipt.note,
        "lines": lines
            .iter()
            .map(|line| json!({
                "itemId": line.item_id.to_string(),
                "quantity": quantity_text(line.quantity_milli),
                "unitCostAmount": line.unit_cost_e4.map(|cost| cost_text(cost.into())),
            }))
            .collect::<Vec<Value>>(),
    });
    record_hash(values, receipt.occurred_at.as_deref())
}

#[utoipa::path(
    post,
    path = "/outlets/{outletId}/stock-receipts",
    operation_id = "createStockReceipt",
    tag = crate::api::STOCK_TAG,
    summary = "Record goods received in an outlet",
    description = "Records one delivery in one step: for each line the quantity on hand goes up and the average cost is worked out again, and one `goods_in` movement is written. It needs `stock.manage`, and the outlet must be one the user works in. A cashier device calls it for the staff member who is signed in on it, whom `x-lumio-staff` names: the role of that person needs `stock.manage`, and the outlet is the one of the device. The `id` is the id of the receipt, and every movement carries it as `documentId`. The server makes the ids of the movements. With a quantity on hand above 0, the new average cost is the weighted mean of the old average and the price paid, rounded half up to 4 decimals. While the average is 0, the `costAmount` of the item takes its place in that mean. With 0 or less on hand, or when neither is known, the new average is the price paid. A line with no `unitCostAmount` leaves the average as it is, and its movement costs that average, or the `costAmount` of the item while the average is 0, or 0 when neither is known. The `reference` and the `note` are kept on every movement. With `occurredAt` the movements have that time and its business day. Each item must be stocked and be named once. An archived item is accepted. An item that does not exist answers 404 `E-220001` and one that is not stocked answers 409 `E-220002`, each on `lines.<n>.itemId`. A quantity of zero or below, or one that would take the quantity on hand past 999999999999999 in either direction, answers 400 `E-220003` on `lines.<n>.quantity`. A negative unit cost answers 400 `E-220004` on `lines.<n>.unitCostAmount`. Lines that are empty, more than 200, or name an item twice answer 400 `E-220006`, on `lines` or on the second `lines.<n>.itemId`. An archived outlet answers 409 `E-180004`, and a tenant in `read_only` answers 403 `E-100010`. Nothing is written when any line fails. A repeat of the same `id` with the same outlet, reference, note, `occurredAt` and lines answers 200 with the stored movements, in the order of this request, and changes nothing. The same `id` with other values answers 409 `E-100009`. Each movement shows the cost fields only to a person with `costs.view`, and they are null otherwise. The write is recorded as `stock_receipt.create`, with the quantities and without any cost. From a cashier device the entry names the device too.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet that received the goods.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        StaffPrincipal,
    ),
    request_body(
        content = StockReceiptCreate,
        description = "The receipt and its lines.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8b01",
            "reference": "INV-2026-0412",
            "note": null,
            "lines": [{
                "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
                "quantity": "10",
                "unitCostAmount": "1000",
            }],
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = CREATED, description = "The goods are recorded. One movement for each line, in the order of the lines.", body = StockMovementListBody),
        (status = OK, description = "The `id` and the values repeat an earlier receipt, so the stored movements are returned and nothing changed.", body = StockMovementListBody),
        (status = BAD_REQUEST, response = inline(CreateReceiptInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StockWriteRefused)),
        (status = NOT_FOUND, response = inline(StockMissing)),
        (status = CONFLICT, response = inline(StockWriteConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn create_stock_receipt(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    body: Result<ApiJson<StockReceiptCreate>, Response>,
) -> Result<(StatusCode, Json<StockMovementListBody>), Response> {
    principal.require(Permission::StockManage)?;
    let ApiJson(body) = body?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let id = body_uuid(&body.id, "id")?;
    let receipt = read_receipt(body)?;
    let hash = receipt_hash(outlet_id, &receipt);

    let (tx, person) = principal
        .begin_write(&database, Permission::StockManage)
        .await?;
    check_occurred_at(&person, receipt.occurred_at.as_deref())?;
    let costs = Costs::of(&person);
    ensure_writable(&tx).await?;
    open_outlet(&tx, &person, outlet_id).await?;
    // The receipt is claimed before any level is locked, so two requests with one id wait here and
    // the second one finds the movements of the first.
    let header = stock_receipt::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(id),
        outlet_id: Set(outlet_id),
        staff_id: Set(person.staff_id),
        create_hash: Set(hash.clone()),
        ..Default::default()
    };
    let item_ids: Vec<Uuid> = receipt.lines.iter().map(|line| line.item_id).collect();
    let items = ledger::items(&tx, &item_ids).await?;
    let (status, rows) =
        match create::insert::<stock_receipt::Entity>(&tx, id, header, &hash).await? {
            Created::Repeat(_) => (
                StatusCode::OK,
                stored_movements(&tx, id, &receipt.lines).await?,
            ),
            Created::New(_) => {
                let rows = write_receipt(&tx, &person, outlet_id, id, &receipt, &items).await?;
                (StatusCode::CREATED, rows)
            }
        };
    tx.commit().await.map_err(database_error)?;
    let movements = rows
        .iter()
        .map(|row| movement_of(row, &items, &HashMap::new(), costs))
        .collect::<Result<_, _>>()?;
    Ok((
        status,
        Json(StockMovementListBody::new(movements, Meta::default())),
    ))
}

async fn stored_movements(
    tx: &TenantTx,
    receipt_id: Uuid,
    lines: &[ReceiptLine],
) -> Result<Vec<stock_movement::Model>, ApiError> {
    let mut by_item: HashMap<Uuid, stock_movement::Model> = stock_movement::Entity::find()
        .filter(stock_movement::Column::DocumentId.eq(receipt_id))
        // A stock count writes its rows under its own id too, and a client makes both ids.
        .filter(stock_movement::Column::Kind.eq(StockMovementType::GoodsIn.name()))
        .all(tx)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|row| (row.item_id, row))
        .collect();
    lines
        .iter()
        .map(|line| {
            by_item.remove(&line.item_id).ok_or_else(|| {
                tracing::error!(%receipt_id, item_id = %line.item_id, "a line of a stored receipt has no movement");
                ApiError::Internal
            })
        })
        .collect()
}

// The first write of a receipt: the items are checked, the levels locked, and the movements, the
// new levels and the audit entry written. The rows come back in the order of the lines.
async fn write_receipt(
    tx: &TenantTx,
    person: &Person,
    outlet_id: Uuid,
    receipt_id: Uuid,
    receipt: &Receipt,
    items: &HashMap<Uuid, ledger::ItemInfo>,
) -> Result<Vec<stock_movement::Model>, Response> {
    let wanted: Vec<(String, Uuid)> = receipt
        .lines
        .iter()
        .enumerate()
        .map(|(index, line)| (format!("lines.{index}.itemId"), line.item_id))
        .collect();
    ledger::ensure_stocked(items, &wanted)?;

    let item_ids: Vec<Uuid> = receipt.lines.iter().map(|line| line.item_id).collect();
    let levels = ledger::lock_levels(tx, outlet_id, &item_ids)
        .await
        .map_err(database_error)?;
    let stamp = Stamp {
        tenant_id: tx.tenant_id(),
        outlet_id,
        staff_id: person.staff_id,
        clock: ledger::record_clock(tx, outlet_id, receipt.occurred_at.as_deref()).await?,
    };

    let mut entries = Vec::with_capacity(receipt.lines.len());
    let mut new_levels = Vec::with_capacity(receipt.lines.len());
    for (index, line) in receipt.lines.iter().enumerate() {
        let level = ledger::level_of(&levels, line.item_id)?;
        let on_hand_after = ledger::on_hand_after(level.on_hand_milli, line.quantity_milli)
            .ok_or_else(|| {
                ApiError::StockQuantityInvalid
                    .into_response_in_field(format!("lines.{index}.quantity"))
            })?;
        let (unit_cost_e4, average_after) = match line.unit_cost_e4 {
            // Stock on hand whose cost is unknown counts at the price paid, which is then the
            // average.
            Some(price) => {
                let average = ledger::average_after_receipt(
                    level.on_hand_milli,
                    level.unit_cost_e4().unwrap_or(price),
                    line.quantity_milli,
                    price,
                )?;
                (price, average)
            }
            // A price nobody typed is not a price paid, so the average stays, also at 0, where the
            // typed cost of the item goes on to count.
            None => (level.unit_cost_e4().unwrap_or(0), level.average_cost_e4),
        };
        new_levels.push((line.item_id, on_hand_after, average_after));
        entries.push(Entry {
            item_id: line.item_id,
            kind: StockMovementType::GoodsIn,
            reason: None,
            delta_milli: line.quantity_milli,
            unit_cost_e4,
            average_after_e4: average_after,
            is_negative_after: on_hand_after < 0,
            note: receipt.note.clone(),
            reference: receipt.reference.clone(),
            document_id: Some(receipt_id),
            client: None,
        });
    }

    ledger::write_levels(tx, outlet_id, &new_levels)
        .await
        .map_err(database_error)?;
    let mut rows = stock_movement::Entity::insert_many(entries.into_iter().map(|e| e.row(&stamp)))
        .exec_with_returning(tx)
        .await
        .map_err(database_error)?;
    // Written in the order of the lines, but the answer of the insert is not promised to be.
    let position: HashMap<Uuid, usize> = receipt
        .lines
        .iter()
        .enumerate()
        .map(|(index, line)| (line.item_id, index))
        .collect();
    rows.sort_by_key(|row| position.get(&row.item_id).copied());
    audit::record(
        tx,
        person.actor(),
        "stock_receipt.create",
        "stock_receipt",
        receipt_id,
        None,
        Some(json!({
            "outletId": outlet_id.to_string(),
            "reference": receipt.reference,
            "note": receipt.note,
            "lines": receipt
                .lines
                .iter()
                .map(|line| json!({
                    "itemId": line.item_id.to_string(),
                    "quantity": quantity_text(line.quantity_milli),
                }))
                .collect::<Vec<Value>>(),
        })),
    )
    .await
    .map_err(database_error)?;
    Ok(rows)
}

// What an adjustment and a waste entry share once their body is read.
struct SingleEntry {
    id: Uuid,
    item_id: Uuid,
    kind: StockMovementType,
    // Signed: a waste quantity is already negated.
    delta_milli: i64,
    reason: StockReason,
    note: Option<String>,
    occurred_at: Option<String>,
    quantity_field: &'static str,
    action: &'static str,
}

fn entry_hash(outlet_id: Uuid, entry: &SingleEntry) -> Vec<u8> {
    let values = json!({
        "type": entry.kind.name(),
        "outletId": outlet_id.to_string(),
        "itemId": entry.item_id.to_string(),
        "quantityDelta": quantity_text(entry.delta_milli),
        "reason": entry.reason.name(),
        "note": entry.note,
    });
    record_hash(values, entry.occurred_at.as_deref())
}

// The movement of one adjustment or waste entry, at the unit cost. It leaves the average as it is.
async fn write_entry(
    database: &Database,
    principal: StaffPrincipal,
    outlet_id: Uuid,
    entry: SingleEntry,
) -> Result<(StatusCode, Json<StockMovementBody>), Response> {
    let hash = entry_hash(outlet_id, &entry);

    let (tx, person) = principal
        .begin_write(database, Permission::StockManage)
        .await?;
    check_occurred_at(&person, entry.occurred_at.as_deref())?;
    let costs = Costs::of(&person);
    ensure_writable(&tx).await?;
    open_outlet(&tx, &person, outlet_id).await?;
    let items = ledger::items(&tx, &[entry.item_id]).await?;
    let (status, row) = match create::find::<stock_movement::Entity>(&tx, entry.id, &hash).await? {
        Some(stored) => (StatusCode::OK, stored),
        None => {
            ledger::ensure_one_stocked(&items, entry.item_id)?;
            apply_new_entry(&tx, &person, outlet_id, &entry, &hash).await?
        }
    };
    tx.commit().await.map_err(database_error)?;
    let movement = movement_of(&row, &items, &HashMap::new(), costs)?;
    Ok((
        status,
        Json(StockMovementBody::new(movement, Meta::default())),
    ))
}

// The write of an entry that no stored movement answers: the level is locked, the movement
// inserted, and the level and the audit entry written. A twin that committed while this one waited
// for the level has made the movement already, and the insert then answers with it and changes
// no level.
async fn apply_new_entry(
    tx: &TenantTx,
    person: &Person,
    outlet_id: Uuid,
    entry: &SingleEntry,
    hash: &[u8],
) -> Result<(StatusCode, stock_movement::Model), Response> {
    let levels = ledger::lock_levels(tx, outlet_id, &[entry.item_id])
        .await
        .map_err(database_error)?;
    let level = ledger::level_of(&levels, entry.item_id)?;
    // Only the sign is needed before the insert. The range is checked once the movement is known
    // to be new, so a twin that arrives when the first one used up the room still gets the answer
    // of a repeat.
    let is_negative_after = level.on_hand_milli.saturating_add(entry.delta_milli) < 0;
    let stamp = Stamp {
        tenant_id: tx.tenant_id(),
        outlet_id,
        staff_id: person.staff_id,
        clock: ledger::record_clock(tx, outlet_id, entry.occurred_at.as_deref()).await?,
    };
    let row = Entry {
        item_id: entry.item_id,
        kind: entry.kind,
        reason: Some(entry.reason),
        delta_milli: entry.delta_milli,
        unit_cost_e4: level.unit_cost_e4().unwrap_or(0),
        average_after_e4: level.average_cost_e4,
        is_negative_after,
        note: entry.note.clone(),
        reference: None,
        document_id: None,
        client: Some((entry.id, hash.to_vec())),
    }
    .row(&stamp);
    match create::insert::<stock_movement::Entity>(tx, entry.id, row, hash).await? {
        Created::New(stored) => {
            let on_hand_after = ledger::on_hand_after(level.on_hand_milli, entry.delta_milli)
                .ok_or_else(|| {
                    ApiError::StockQuantityInvalid.into_response_in_field(entry.quantity_field)
                })?;
            ledger::write_levels(
                tx,
                outlet_id,
                &[(entry.item_id, on_hand_after, level.average_cost_e4)],
            )
            .await
            .map_err(database_error)?;
            audit::record(
                tx,
                person.actor(),
                entry.action,
                "stock_movement",
                entry.id,
                None,
                Some(json!({
                    "outletId": outlet_id.to_string(),
                    "itemId": entry.item_id.to_string(),
                    "quantityDelta": quantity_text(entry.delta_milli),
                    "reason": entry.reason.name(),
                    "note": entry.note,
                })),
            )
            .await
            .map_err(database_error)?;
            Ok((StatusCode::CREATED, stored))
        }
        Created::Repeat(stored) => Ok((StatusCode::OK, stored)),
    }
}

#[utoipa::path(
    post,
    path = "/outlets/{outletId}/stock-adjustments",
    operation_id = "createStockAdjustment",
    tag = crate::api::STOCK_TAG,
    summary = "Correct the stock of an item in an outlet",
    description = "Adds or takes off a quantity of one item or ingredient with a reason, and writes one `adjustment` movement. It needs `stock.manage`, and the outlet must be one the user works in. A cashier device calls it for the staff member who is signed in on it, whom `x-lumio-staff` names: the role of that person needs `stock.manage`, and the outlet is the one of the device. The `id` becomes the id of the movement. The movement costs the quantity at the average cost of the level, or at the `costAmount` of the item while the average is 0, and the average cost does not change. With neither, the movement costs 0. With `occurredAt` the movement has that time and its business day. The reason is `opening_balance`, `correction` or `other`. Another listed reason, such as `expired` or `refund`, answers 400 `E-220005` on `reason`, and so does `other` with no `note`, on `note`. A value that is not a listed reason answers 400 `E-100005`. A change of 0, or one that would take the quantity on hand past 999999999999999 in either direction, answers 400 `E-220003` on `quantityDelta`. The quantity on hand may go below 0, and the movement then shows `isNegativeAfter` true. The item must be stocked: an item that does not exist answers 404 `E-220001` and one that is not stocked answers 409 `E-220002`, each on `itemId`. An archived item is accepted. An archived outlet answers 409 `E-180004`, and a tenant in `read_only` answers 403 `E-100010`. A repeat of the same `id` with the same values answers 200 with the stored movement and changes nothing. The same `id` with other values, or the `id` of any other kind of movement, answers 409 `E-100009`. The movement shows the cost fields only to a person with `costs.view`, and they are null otherwise. The write is recorded as `stock_adjustment.create`, without any cost. From a cashier device the entry names the device too.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet of the stock.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        StaffPrincipal,
    ),
    request_body(
        content = StockAdjustmentCreate,
        description = "The correction.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a02",
            "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
            "quantityDelta": "-2.5",
            "reason": "correction",
            "note": null,
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = CREATED, description = "The adjustment is recorded.", body = StockMovementBody),
        (status = OK, description = "The `id` and the values repeat an earlier adjustment, so the stored movement is returned and nothing changed.", body = StockMovementBody),
        (status = BAD_REQUEST, response = inline(CreateEntryInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StockWriteRefused)),
        (status = NOT_FOUND, response = inline(StockMissing)),
        (status = CONFLICT, response = inline(StockWriteConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn create_stock_adjustment(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    body: Result<ApiJson<StockAdjustmentCreate>, Response>,
) -> Result<(StatusCode, Json<StockMovementBody>), Response> {
    principal.require(Permission::StockManage)?;
    let ApiJson(body) = body?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let id = body_uuid(&body.id, "id")?;
    let item_id = body_uuid(&body.item_id, "itemId")?;
    let delta_milli = quantity_field(&body.quantity_delta, "quantityDelta")?;
    if delta_milli == 0 {
        return Err(ApiError::StockQuantityInvalid.into_response_in_field("quantityDelta"));
    }
    if !body.reason.fits_adjustment() {
        return Err(ApiError::StockReasonInvalid.into());
    }
    let note = note_for(body.reason, body.note)?;
    write_entry(
        &database,
        principal,
        outlet_id,
        SingleEntry {
            id,
            item_id,
            kind: StockMovementType::Adjustment,
            delta_milli,
            reason: body.reason,
            note,
            occurred_at: body.occurred_at,
            quantity_field: "quantityDelta",
            action: "stock_adjustment.create",
        },
    )
    .await
}

#[utoipa::path(
    post,
    path = "/outlets/{outletId}/waste-entries",
    operation_id = "createWasteEntry",
    tag = crate::api::STOCK_TAG,
    summary = "Record stock lost as waste in an outlet",
    description = "Takes a quantity of one item or ingredient off the stock with a reason, and writes one `waste` movement with a negative change. It needs `stock.manage`, and the outlet must be one the user works in. A cashier device calls it for the staff member who is signed in on it, whom `x-lumio-staff` names: the role of that person needs `stock.manage`, and the outlet is the one of the device. The `id` becomes the id of the movement. The movement costs the quantity at the average cost of the level, or at the `costAmount` of the item while the average is 0, so `totalCostAmount` is the value lost, and the average cost does not change. With neither, the movement costs 0. With `occurredAt` the movement has that time and its business day. The reason is `expired`, `spoiled`, `damaged`, `mistake`, `staff_meal` or `other`, and `other` needs a `note`. `refund` is written by the server only. A listed reason that does not fit a waste entry, `refund` included, answers 400 `E-220005` on `reason`, and `other` with no note answers it on `note`. A value that is not a listed reason answers 400 `E-100005`. A quantity of 0 or below, or one that would take the quantity on hand past 999999999999999 in either direction, answers 400 `E-220003` on `quantity`. The quantity on hand may go below 0, and the movement then shows `isNegativeAfter` true: waste is recorded, not refused. The item must be stocked: an item that does not exist answers 404 `E-220001` and one that is not stocked answers 409 `E-220002`, each on `itemId`. An archived item is accepted. An archived outlet answers 409 `E-180004`, and a tenant in `read_only` answers 403 `E-100010`. A repeat of the same `id` with the same values answers 200 with the stored movement and changes nothing. The same `id` with other values, or the `id` of any other kind of movement, answers 409 `E-100009`. The movement shows the cost fields only to a person with `costs.view`, and they are null otherwise. The write is recorded as `waste_entry.create`, without any cost. From a cashier device the entry names the device too.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet of the stock.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        StaffPrincipal,
    ),
    request_body(
        content = WasteEntryCreate,
        description = "The waste.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a03",
            "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
            "quantity": "1.5",
            "reason": "damaged",
            "note": null,
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = CREATED, description = "The waste is recorded.", body = StockMovementBody),
        (status = OK, description = "The `id` and the values repeat an earlier waste entry, so the stored movement is returned and nothing changed.", body = StockMovementBody),
        (status = BAD_REQUEST, response = inline(CreateEntryInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StockWriteRefused)),
        (status = NOT_FOUND, response = inline(StockMissing)),
        (status = CONFLICT, response = inline(StockWriteConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn create_waste_entry(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    body: Result<ApiJson<WasteEntryCreate>, Response>,
) -> Result<(StatusCode, Json<StockMovementBody>), Response> {
    principal.require(Permission::StockManage)?;
    let ApiJson(body) = body?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let id = body_uuid(&body.id, "id")?;
    let item_id = body_uuid(&body.item_id, "itemId")?;
    let quantity_milli = quantity_field(&body.quantity, "quantity")?;
    if quantity_milli <= 0 {
        return Err(ApiError::StockQuantityInvalid.into());
    }
    if !body.reason.fits_waste() {
        return Err(ApiError::StockReasonInvalid.into());
    }
    let note = note_for(body.reason, body.note)?;
    write_entry(
        &database,
        principal,
        outlet_id,
        SingleEntry {
            id,
            item_id,
            kind: StockMovementType::Waste,
            delta_milli: -quantity_milli,
            reason: body.reason,
            note,
            occurred_at: body.occurred_at,
            quantity_field: "quantity",
            action: "waste_entry.create",
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use utoipa::PartialSchema;

    use super::*;

    #[test]
    fn the_text_limits_of_the_schema_are_the_ones_the_code_enforces() {
        let schema = serde_json::to_value(StockReceiptCreate::schema()).unwrap();
        assert_eq!(
            schema["properties"]["reference"]["maxLength"],
            REFERENCE_MAX
        );
        assert_eq!(schema["properties"]["note"]["maxLength"], NOTE_MAX);
        assert_eq!(schema["properties"]["lines"]["maxItems"], LINES_MAX);
        let schema = serde_json::to_value(StockAdjustmentCreate::schema()).unwrap();
        assert_eq!(schema["properties"]["note"]["maxLength"], NOTE_MAX);
        let schema = serde_json::to_value(WasteEntryCreate::schema()).unwrap();
        assert_eq!(schema["properties"]["note"]["maxLength"], NOTE_MAX);
    }
}
