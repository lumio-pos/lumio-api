// The stock of an item in an outlet and the ledger of every change to it
// (`docs/contract/stock.md`). A back-office user records goods received, adjustments and waste,
// and counts the shelves, and reads the levels, the low and negative items, the ledger and the
// counts. A staff member on a till records the same and reads the low and negative items, and the
// till itself reads the levels of its outlet. A paid sale writes the same ledger through `sales`,
// and a refund through `refunds`. A push holds no stock operation, and stock is not pulled.

pub(super) mod counts;
mod ledger;
pub(super) mod levels;
pub(super) mod movements;
pub(super) mod refunds;
pub(super) mod sales;
pub(super) mod writes;

use std::{borrow::Cow, collections::HashMap};

use axum::response::Response;
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{ToSchema, openapi::Schema};

use self::ledger::ItemInfo;
pub(super) use self::ledger::{Clock, clock, clock_at, lock_outlet};
use super::{
    create, decimal,
    envelope::{array_result, nullable_result, object_result, success_body},
    error::{ApiError, internal, invalid_field, response_examples},
    fields::field_name,
    outlets::find_shared_in_scope,
    principal,
    quantity::{field as quantity_field, text as quantity_text},
    subscription::utc_text,
    sync::instant::is_utc_instant,
};
use crate::{
    db::{TenantTx, entity::stock_movement},
    identity::Person,
    permission::Permission,
};

/// The longest note of a stock operation.
const NOTE_MAX: usize = 500;
/// The longest reference of a goods receipt.
const REFERENCE_MAX: usize = 100;
const COST_PLACES: u32 = 4;

/// Why stock moved.
///
/// - `sale`: a paid sale took stock out. The change is negative.
/// - `refund_return`: a refund put stock back. The change is positive, and the average cost is worked out as for `goods_in`, except that it stays as it is when the quantity on hand is below 0, when the average is 0, and when the item had no average at the sale.
/// - `goods_in`: goods were received. The change is positive, and the average cost is worked out again, but not for a line with no price.
/// - `adjustment`: a manual correction. The change is positive or negative.
/// - `waste`: stock was lost. The change is negative, or 0 on the waste row of a refund, and there is always a reason.
/// - `count`: the difference a stock count found. The change is positive or negative.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("goods_in"))]
pub(super) enum StockMovementType {
    Sale,
    RefundReturn,
    GoodsIn,
    Adjustment,
    Waste,
    Count,
}

impl StockMovementType {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Sale => "sale",
            Self::RefundReturn => "refund_return",
            Self::GoodsIn => "goods_in",
            Self::Adjustment => "adjustment",
            Self::Waste => "waste",
            Self::Count => "count",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [
            Self::Sale,
            Self::RefundReturn,
            Self::GoodsIn,
            Self::Adjustment,
            Self::Waste,
            Self::Count,
        ]
        .into_iter()
        .find(|kind| kind.name() == name)
    }
}

/// Why an adjustment or a waste entry was made.
///
/// - `expired`: waste. The item was past its date.
/// - `spoiled`: waste. The item went bad before its date.
/// - `damaged`: waste. The item was broken or damaged in handling.
/// - `mistake`: waste. The item was made wrong or dropped.
/// - `staff_meal`: waste. The item was given to staff.
/// - `opening_balance`: adjustment. The first stock entered for an item.
/// - `correction`: adjustment. A fix to a wrong figure.
/// - `refund`: waste. Written only by the server for a refunded line whose goods are thrown away. A request that sends it is refused.
/// - `other`: waste or adjustment. It needs a `note`.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("expired"))]
pub(super) enum StockReason {
    Expired,
    Spoiled,
    Damaged,
    Mistake,
    StaffMeal,
    OpeningBalance,
    Correction,
    Refund,
    Other,
}

impl StockReason {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Expired => "expired",
            Self::Spoiled => "spoiled",
            Self::Damaged => "damaged",
            Self::Mistake => "mistake",
            Self::StaffMeal => "staff_meal",
            Self::OpeningBalance => "opening_balance",
            Self::Correction => "correction",
            Self::Refund => "refund",
            Self::Other => "other",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [
            Self::Expired,
            Self::Spoiled,
            Self::Damaged,
            Self::Mistake,
            Self::StaffMeal,
            Self::OpeningBalance,
            Self::Correction,
            Self::Refund,
            Self::Other,
        ]
        .into_iter()
        .find(|reason| reason.name() == name)
    }

    fn fits_adjustment(self) -> bool {
        matches!(self, Self::OpeningBalance | Self::Correction | Self::Other)
    }

    fn fits_waste(self) -> bool {
        matches!(
            self,
            Self::Expired
                | Self::Spoiled
                | Self::Damaged
                | Self::Mistake
                | Self::StaffMeal
                | Self::Other
        )
    }
}

/// Whether a caller may see cost fields. The one place that decides it, and the only way a cost
/// reaches a response: every `*Cost*` field of a stock response is built by `show`. Only
/// `getProfitReport` does without it, because it refuses a caller without `costs.view`.
#[derive(Clone, Copy)]
pub(super) struct Costs(bool);

impl Costs {
    pub(super) fn of(person: &Person) -> Self {
        Self(principal::require(person, Permission::CostsView).is_ok())
    }

    /// A caller that never holds `costs.view`, such as a cashier device (`docs/contract/conventions.md`,
    /// "Cost fields").
    pub(super) fn none() -> Self {
        Self(false)
    }

    /// A cashier device that reads the stock levels of its own outlet. It shows the costs by the
    /// role of the staff member, also while it is offline.
    fn all() -> Self {
        Self(true)
    }

    /// A cost in ten-thousandths of a rupiah as the API writes it, or none without `costs.view`.
    pub(super) fn show(self, e4: i128) -> Option<String> {
        self.0.then(|| cost_text(e4))
    }

    /// A value that gives a cost or a profit away, or none without `costs.view`.
    pub(super) fn show_amount<T>(self, value: T) -> Option<T> {
        self.0.then_some(value)
    }
}

/// The outlet of a stock write: one the person works in that is not archived. The row is locked
/// `FOR SHARE` until the commit, so a write cannot land in an outlet that is archived at the same
/// moment, because the archive needs a stronger lock. Stock writes in one outlet still run
/// together, because shared locks do not conflict. The outlet is locked before any level, which
/// keeps the order of locks the same for every writer.
async fn open_outlet(tx: &TenantTx, person: &Person, outlet_id: Uuid) -> Result<(), ApiError> {
    let outlet = find_shared_in_scope(tx, person, outlet_id).await?;
    if outlet.archived_at.is_some() {
        return Err(ApiError::OutletArchived);
    }
    Ok(())
}

/// Refuses an `occurredAt` from the back office, which records stock while it is online, and one
/// that is not an instant in UTC. Null counts as not sent.
fn check_occurred_at(person: &Person, occurred_at: Option<&str>) -> Result<(), Response> {
    let Some(at) = occurred_at else {
        return Ok(());
    };
    if person.device_id.is_none() {
        return Err(invalid_field(
            "occurredAt",
            "`occurredAt` is only for a cashier device.".to_owned(),
        ));
    }
    if !is_utc_instant(at) {
        return Err(not_an_instant());
    }
    Ok(())
}

// Also the answer to a date that does not exist, which only the database sees.
fn not_an_instant() -> Response {
    invalid_field(
        "occurredAt",
        "`occurredAt` must be an RFC 3339 instant in UTC, such as `2026-12-21T09:30:00.000Z`."
            .to_owned(),
    )
}

/// The hash of the create of a stock record. The time is part of it only when it was sent, so a
/// repeat of a request from before the field existed still matches. It is the text as sent, because
/// a till sends a record again unchanged.
fn record_hash(mut values: Value, occurred_at: Option<&str>) -> Vec<u8> {
    if let Some(at) = occurred_at {
        values["occurredAt"] = json!(at);
    }
    create::hash(&values)
}

/// A cost in ten-thousandths of a rupiah as the API writes it.
pub(super) fn cost_text(e4: i128) -> String {
    decimal::text(e4, COST_PLACES)
}

/// The ten-thousandths of a cost text at `path` in a body, or `E-100005` on that path.
pub(super) fn cost_field(raw: &str, path: impl Into<Cow<'static, str>>) -> Result<i64, Response> {
    let path = path.into();
    decimal::parse(raw, decimal::COST).ok_or_else(|| {
        let message = format!(
            "`{}` is a decimal number with up to 9 whole digits and up to 4 decimals, such as `1250.5`.",
            field_name(&path)
        );
        invalid_field(path, message)
    })
}

/// The movement a stock operation wrote or the ledger holds: one row of the ledger.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct StockMovement {
    /// Movement id. The server makes it for goods in and for a sale, and the client makes it for an adjustment and a waste entry.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a01")
    )]
    id: String,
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
    /// The unit of the item now, such as `pcs`, `g` or `ml`.
    #[schema(min_length = 1, examples("g"))]
    unit: String,
    #[serde(rename = "type")]
    #[schema(inline)]
    kind: StockMovementType,
    /// Signed change of the quantity on hand, in the unit of the item, with no trailing zero. Never 0 except on the waste row that a refund writes.
    #[schema(pattern = "^-?[0-9]{1,9}(\\.[0-9]{1,3})?$", examples("-2.5"))]
    quantity_delta: String,
    /// The quantity lost, only on the waste row that a refund writes. Null on every other row.
    #[schema(
        required = true,
        pattern = "^[0-9]{1,9}(\\.[0-9]{1,3})?$",
        examples("1.5")
    )]
    wasted_quantity: Option<String>,
    /// Cost per unit in rupiah, up to 4 decimals. For goods in with a price it is that price. For a `refund_return` row and the waste row of a refund it is the `unitCostAmount` of the `sale` row that took the goods out. For the other rows it is the average cost when the row was written, or the typed cost of the item while the average is 0, and `0` when neither is known. Null without `costs.view`.
    #[schema(
        required = true,
        pattern = "^[0-9]{1,9}(\\.[0-9]{1,4})?$",
        examples("1100")
    )]
    unit_cost_amount: Option<String>,
    /// `quantityDelta` times `unitCostAmount` in rupiah, signed and rounded to 4 decimals, so a loss is negative. On the waste row of a refund it is `wastedQuantity` times `unitCostAmount`, negative. Null without `costs.view`.
    #[schema(
        required = true,
        pattern = "^-?[0-9]+(\\.[0-9]{1,4})?$",
        examples("-2750")
    )]
    total_cost_amount: Option<String>,
    /// The average cost per unit of the level after this row, in rupiah. Null without `costs.view`.
    #[schema(
        required = true,
        pattern = "^[0-9]{1,9}(\\.[0-9]{1,4})?$",
        examples("1100")
    )]
    average_cost_after_amount: Option<String>,
    /// True when the quantity on hand was below 0 after this row was applied.
    #[schema(examples(false))]
    is_negative_after: bool,
    #[schema(required = true, schema_with = reason_schema)]
    reason: Option<StockReason>,
    /// Free text of the person who made the entry. Null when there is none.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 500,
        examples("Dropped the crate")
    )]
    note: Option<String>,
    /// The supplier invoice or delivery note number of a goods receipt. Null on every other row.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 100,
        examples("INV-2026-0412")
    )]
    reference: Option<String>,
    /// The goods receipt or stock count that wrote the row. Null on every other row.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8b01")
    )]
    document_id: Option<String>,
    /// The sale of a `sale` row, or the refunded sale on the rows of a refund. Null on every other row.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8b02")
    )]
    sale_id: Option<String>,
    /// The sale line of a `sale` row, or the refunded line on the rows of a refund. Null on every other row.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8b03")
    )]
    sale_line_id: Option<String>,
    /// The name of the product on the sale line, as it was sold. A row of an ingredient or of an option holds the name of the line too. Set on every row that has a `saleLineId`, and null on every other row.
    #[schema(required = true, examples("Iced coffee"))]
    sold_item_name: Option<String>,
    /// The recipe version the sale line used. Null when the row has none.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c01")
    )]
    recipe_version_id: Option<String>,
    /// The staff member who made the entry. Null on a row the system wrote.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")
    )]
    staff_id: Option<String>,
    /// The refund that wrote the row. Null on a row that no refund wrote.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8b04")
    )]
    refund_id: Option<String>,
    /// When the change happened: the time that a cashier device sent with a sale, a refund or a stock record, or the server clock for a change made in the back office.
    #[schema(format = DateTime, examples("2026-12-21T09:00:00.000Z"))]
    occurred_at: String,
    /// The business day of the outlet that holds `occurredAt`, by the cut-off and the time zone the outlet had then.
    #[schema(format = Date, examples("2026-12-21"))]
    business_date: String,
    /// When the transaction that wrote the row began. A write that waited for a lock shows a time before `occurredAt`, and a record that waited on a cashier device one after it.
    #[schema(format = DateTime, examples("2026-12-21T09:00:00.000Z"))]
    created_at: String,
}

fn reason_schema() -> Schema {
    nullable_result(
        "StockReason",
        "Why the entry was made. Set on a waste row and an adjustment row, and null on every other row.",
        json!("expired"),
    )
}

fn movement_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a01",
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
        "itemName": "Sugar",
        "unit": "g",
        "type": "goods_in",
        "quantityDelta": "10",
        "wastedQuantity": null,
        "unitCostAmount": "1000",
        "totalCostAmount": "10000",
        "averageCostAfterAmount": "1000",
        "isNegativeAfter": false,
        "reason": null,
        "note": null,
        "reference": "INV-2026-0412",
        "documentId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8b01",
        "saleId": null,
        "saleLineId": null,
        "soldItemName": null,
        "recipeVersionId": null,
        "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20",
        "refundId": null,
        "occurredAt": "2026-12-21T09:00:00.000Z",
        "businessDate": "2026-12-21",
        "createdAt": "2026-12-21T09:00:00.000Z",
    })
}

success_body!(
    pub(super) StockMovementBody,
    "Body of a successful response that returns one stock movement.",
    StockMovement,
    object_result(
        StockMovement::name(),
        "The stock movement.",
        movement_example()
    )
);

success_body!(
    pub(super) StockMovementListBody,
    "Body of a successful response that returns stock movements.",
    Vec<StockMovement>,
    array_result(
        StockMovement::name(),
        "The stock movements.",
        json!([movement_example()])
    )
);

/// The names on the sale lines that a page of movements names, by sale and line.
type SoldNames = HashMap<(Uuid, Uuid), String>;

/// The movement of a ledger row. `items` holds the item of the row, whose name and unit the
/// response shows, and `sold` the name on its sale line.
fn movement_of(
    row: &stock_movement::Model,
    items: &HashMap<Uuid, ItemInfo>,
    sold: &SoldNames,
    costs: Costs,
) -> Result<StockMovement, ApiError> {
    let kind = StockMovementType::from_name(&row.kind)
        .ok_or_else(|| internal("movement type", &row.kind))?;
    let reason = row
        .reason
        .as_deref()
        .map(|name| StockReason::from_name(name).ok_or_else(|| internal("reason", name)))
        .transpose()?;
    let item = items.get(&row.item_id).ok_or_else(|| {
        tracing::error!(item_id = %row.item_id, "the item of a movement is not there");
        ApiError::Internal
    })?;
    // The waste row of a refund moves nothing and loses the quantity it names.
    let costed_milli = row
        .wasted_quantity_milli
        .map_or(row.quantity_delta_milli, |wasted| -wasted);
    Ok(StockMovement {
        id: row.id.to_string(),
        outlet_id: row.outlet_id.to_string(),
        item_id: row.item_id.to_string(),
        item_name: item.name.clone(),
        unit: item.unit.clone(),
        kind,
        quantity_delta: quantity_text(row.quantity_delta_milli),
        wasted_quantity: row.wasted_quantity_milli.map(quantity_text),
        unit_cost_amount: costs.show(row.unit_cost_e4.into()),
        total_cost_amount: costs.show(ledger::total_cost_e4(costed_milli, row.unit_cost_e4)),
        average_cost_after_amount: costs.show(row.average_cost_after_e4.into()),
        is_negative_after: row.is_negative_after,
        reason,
        note: row.note.clone(),
        reference: row.reference.clone(),
        document_id: row.document_id.map(|id| id.to_string()),
        sale_id: row.sale_id.map(|id| id.to_string()),
        sale_line_id: row.sale_line_id.map(|id| id.to_string()),
        sold_item_name: row
            .sale_id
            .zip(row.sale_line_id)
            .and_then(|key| sold.get(&key).cloned()),
        recipe_version_id: row.recipe_version_id.map(|id| id.to_string()),
        staff_id: row.staff_id.map(|id| id.to_string()),
        refund_id: row.refund_id.map(|id| id.to_string()),
        occurred_at: utc_text(row.occurred_at),
        business_date: row.business_date.to_string(),
        created_at: utc_text(row.created_at),
    })
}

response_examples!(
    StockWriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user or a staff member of a device who lacks the permission the operation needs (`E-110011`), an outlet outside the outlets the user works in, or another outlet than the one of the device (`E-180002`), or a tenant whose subscription is read-only (`E-100010`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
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
        (
            "readOnly",
            "The tenant is read-only.",
            ApiError::TenantReadOnly
        ),
    ],
    staff_on_till
);

response_examples!(
    StockMissing,
    "The outlet does not exist or belongs to another tenant (`E-180001`), or the item does not exist or belongs to another tenant (`E-220001`). The `field` of an item names it.",
    [
        (
            "outletMissing",
            "The outlet does not exist.",
            ApiError::OutletNotFound
        ),
        (
            "itemMissing",
            "The item does not exist.",
            ApiError::StockItemNotFound
        ),
    ]
);

response_examples!(
    StockLevelMissing,
    "The outlet does not exist or belongs to another tenant (`E-180001`), or the item does not exist, belongs to another tenant, or has no stock level in the outlet (`E-220001`).",
    [
        (
            "outletMissing",
            "The outlet does not exist.",
            ApiError::OutletNotFound
        ),
        (
            "itemMissing",
            "The item does not exist or has no level.",
            ApiError::StockItemNotFound
        ),
    ]
);

response_examples!(
    StockWriteConflict,
    "The `id` belongs to a record with other values (`E-100009`), the item is not stocked (`E-220002`), or the outlet is archived (`E-180004`).",
    [
        (
            "idConflict",
            "The id belongs to a record with other values.",
            ApiError::IdConflict
        ),
        (
            "notStocked",
            "The item is not stocked.",
            ApiError::ItemNotStocked
        ),
        (
            "outletArchived",
            "The outlet is archived.",
            ApiError::OutletArchived
        ),
    ]
);

response_examples!(
    StockThresholdConflict,
    "The item is not stocked (`E-220002`), or the outlet is archived (`E-180004`).",
    [
        (
            "notStocked",
            "The item is not stocked.",
            ApiError::ItemNotStocked
        ),
        (
            "outletArchived",
            "The outlet is archived.",
            ApiError::OutletArchived
        ),
    ]
);

response_examples!(
    StockReadRefused,
    "The user lacks the permission the operation needs (`E-110011`), or the outlet is outside the outlets the user works in (`E-180002`).",
    [
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "outOfScope",
            "The outlet is outside the user's outlets.",
            ApiError::OutletOutOfScope
        ),
    ]
);
