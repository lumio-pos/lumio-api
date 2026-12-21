// `getSale`: one sale with its lines, taxes and payments, read as the till pushed it.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use sea_orm::{
    ColumnTrait, DbBackend, EntityTrait, FromQueryResult, QueryFilter, QueryOrder, Statement,
    prelude::Uuid,
};
use serde::Serialize;
use serde_json::{Value, json};
use utoipa::{ToSchema, openapi::Schema};

use super::{SaleCaller, SaleFlag, SaleStatus, flags_of, flags_schema, status_of, tenders_of};
use crate::{
    api::{
        bill_settings::rate_text,
        decimal,
        envelope::{Meta, array_result, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn,
            database_error, internal, response_examples, response_type,
        },
        fields::{path_uuid, stored_name},
        quantity::IngredientQuantity,
        stock::Costs,
        subscription::utc_text,
        sync::{
            SaleLineDiscount, SaleLineModifier, SaleTax, SaleTender, discounts_schema,
            modifiers_schema, taxes_schema, tenders_schema,
        },
        tenders::TenderKind,
    },
    db::{
        Database, TenantTx,
        entity::{sale, sale_line, sale_line_discount, sale_tax, sale_tender},
    },
};

/// Why a refund was made.
///
/// - `customer_returned`: the customer brought the goods back.
/// - `wrong_item`: the wrong item was sold or served.
/// - `quality_issue`: the item or drink was spoiled or defective.
/// - `cashier_error`: the sale was keyed wrongly.
/// - `other`: any other reason, and then the refund has a note.
// No refund exists yet, so nothing builds a reason. The refund route does, and then the compiler
// asks for this attribute to go.
#[expect(dead_code)]
#[derive(Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("customer_returned"))]
pub(in crate::api) enum RefundReason {
    CustomerReturned,
    WrongItem,
    QualityIssue,
    CashierError,
    Other,
}

/// A line of a sale as the till sold it, with its cost and what is refunded so far.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SaleLineDetail {
    /// Line id, made on the till. It is unique inside the sale.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01")
    )]
    id: String,
    /// Place of the line on the receipt, from 1. Lines come in this order.
    #[schema(format = Int32, examples(1))]
    position: i32,
    /// The item sold. The catalogue may have moved on since, so the item may be gone or renamed.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    item_id: String,
    /// The name of the item at the time of sale.
    #[schema(examples("Es kopi susu"))]
    item_name: String,
    /// The barcode the item held at the time of sale. Null when there was none.
    #[schema(required = true, examples("8991234567890"))]
    barcode: Option<String>,
    /// The recipe version the till held for the item. Null for an item with no recipe.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f21")
    )]
    recipe_version_id: Option<String>,
    /// Units sold, a whole number.
    #[schema(format = Int32, examples(2))]
    quantity: i32,
    /// The catalogue price of one unit at the time of sale, in rupiah.
    #[schema(format = Int64, examples(20_000))]
    list_unit_price: i64,
    #[schema(schema_with = modifiers_schema)]
    modifiers: Vec<SaleLineModifier>,
    /// The note of the line. Null when there is none.
    #[schema(required = true, examples("Less sugar"))]
    note: Option<String>,
    /// The tax rate that applied to the line, in percent with no trailing zero. Null when the item carried no tax at the time of sale.
    #[schema(
        required = true,
        pattern = "^[0-9]{1,2}(\\.[0-9]{1,2})?$",
        examples("10")
    )]
    tax_rate_percent: Option<String>,
    /// The line before discounts: the list price plus the price changes of the modifiers, times the quantity, in rupiah.
    #[schema(format = Int64, examples(42_000))]
    line_amount: i64,
    #[schema(schema_with = discounts_schema)]
    discounts: Vec<SaleLineDiscount>,
    /// The line less its discounts, in rupiah.
    #[schema(format = Int64, examples(40_000))]
    net_amount: i64,
    /// What the line was charged, in rupiah: the net amount, plus the share of the tax when the tax was added on top.
    #[schema(format = Int64, examples(44_000))]
    total_amount: i64,
    /// The moving-average cost of the whole line in rupiah, with up to 4 decimals and no trailing zero, as it was when the sale took its stock out. Null without `costs.view`, always for a cashier device, and for a line that moved no stock.
    #[schema(
        required = true,
        pattern = "^[0-9]+(\\.[0-9]{1,4})?$",
        examples("1250.5")
    )]
    cost_amount: Option<String>,
    /// The quantity refunded so far, a whole number.
    #[schema(format = Int32, minimum = 0, examples(0))]
    refunded_quantity: i32,
    /// The amount refunded so far, in rupiah.
    #[schema(format = Int64, minimum = 0, examples(0))]
    refunded_amount: i64,
}

fn line_details() -> Schema {
    array_result(
        "SaleLineDetail",
        "The sold lines, in the order of `position`.",
        json!([line_example()]),
    )
}

fn line_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01",
        "position": 1,
        "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
        "itemName": "Es kopi susu",
        "barcode": null,
        "recipeVersionId": null,
        "quantity": 2,
        "listUnitPrice": 20_000,
        "modifiers": [],
        "note": null,
        "taxRatePercent": "10",
        "lineAmount": 40_000,
        "discounts": [],
        "netAmount": 40_000,
        "totalAmount": 44_000,
        "costAmount": "1250.5",
        "refundedQuantity": 0,
        "refundedAmount": 0,
    })
}

/// A refund of a sale, as one row of its history.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct RefundSummary {
    /// Refund id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7ba001")
    )]
    id: String,
    /// The sale refunded.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01")
    )]
    sale_id: String,
    /// The outlet of the sale.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// The business date of the refund, not of the sale.
    #[schema(format = Date, examples("2026-12-21"))]
    business_date: String,
    /// The server clock when the refund was made, in UTC.
    #[schema(format = DateTime, examples("2026-12-21T09:30:00.000Z"))]
    created_at: String,
    #[schema(inline)]
    reason: RefundReason,
    #[schema(inline)]
    kind: TenderKind,
    /// The amount paid back, in rupiah.
    #[schema(format = Int64, minimum = 1, examples(22_000))]
    total_amount: i64,
    /// The tax inside `totalAmount`, in rupiah.
    #[schema(format = Int64, minimum = 0, examples(2_000))]
    tax_amount: i64,
    /// The staff member who made the refund.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")
    )]
    staff_id: String,
}

fn refunds_schema() -> Schema {
    array_result(
        "RefundSummary",
        "The refunds of the sale, oldest first. Always empty for now.",
        json!([]),
    )
}

/// One paid sale as the till pushed it, with its lines, taxes and payments, and what is refunded.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct Sale {
    /// Sale id, made on the till.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01")
    )]
    id: String,
    /// The shift the sale belongs to. The server may not know it, and then the sale is flagged `unknown_reference`.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")
    )]
    shift_id: String,
    /// The staff member who rang the sale.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")
    )]
    staff_id: String,
    /// The till clock when the sale was paid, in UTC, to the millisecond.
    #[schema(format = DateTime, examples("2026-12-20T10:15:00.000Z"))]
    sold_at: String,
    /// The short daily order number, such as `A-017`. It is for display and is not unique.
    #[schema(examples("A-017"))]
    order_number: String,
    /// The receipt number, made of the till code and a counter of the till.
    #[schema(examples("A01-000412"))]
    receipt_number: String,
    /// Free text for the whole order. Null when there is none.
    #[schema(required = true, examples("No ice"))]
    order_note: Option<String>,
    #[schema(schema_with = line_details)]
    lines: Vec<SaleLineDetail>,
    /// The price mode the till billed with: true when item prices already held the tax, false when the tax was added on top.
    #[schema(examples(false))]
    is_tax_inclusive: bool,
    #[schema(schema_with = taxes_schema)]
    taxes: Vec<SaleTax>,
    /// The sum of the `lineAmount` of the lines, in rupiah.
    #[schema(format = Int64, examples(44_000))]
    items_amount: i64,
    /// The sum of the discounts of every line, in rupiah.
    #[schema(format = Int64, examples(4_000))]
    discount_amount: i64,
    /// The sum of the taxes, in rupiah.
    #[schema(format = Int64, examples(4_000))]
    tax_amount: i64,
    /// What the customer owed, in rupiah.
    #[schema(format = Int64, examples(44_000))]
    total_amount: i64,
    #[schema(schema_with = tenders_schema)]
    tenders: Vec<SaleTender>,
    /// The cash change handed back, in rupiah.
    #[schema(format = Int64, examples(6_000))]
    change_amount: i64,
    /// The outlet the till was enrolled to when it made the sale. A till that is enrolled to another outlet later does not move its sales.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// The till that made the sale.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    device_id: String,
    /// The business date of `soldAt` by the cut-off and the time zone the outlet had then. A later change of the cut-off never moves it.
    #[schema(format = Date, examples("2026-12-20"))]
    business_date: String,
    /// The server clock when it took the sale, in UTC.
    #[schema(format = DateTime, examples("2026-12-20T10:15:02.000Z"))]
    received_at: String,
    #[schema(inline)]
    status: SaleStatus,
    #[schema(schema_with = flags_schema)]
    flags: Vec<SaleFlag>,
    #[schema(schema_with = refunds_schema)]
    refunds: Vec<RefundSummary>,
}

fn sale_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01",
        "shiftId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10",
        "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20",
        "soldAt": "2026-12-20T10:15:00.000Z",
        "orderNumber": "A-017",
        "receiptNumber": "A01-000412",
        "orderNote": null,
        "lines": [line_example()],
        "isTaxInclusive": false,
        "taxes": [{
            "taxType": "pbjt",
            "ratePercent": "10",
            "baseAmount": 40_000,
            "amount": 4_000,
        }],
        "itemsAmount": 40_000,
        "discountAmount": 0,
        "taxAmount": 4_000,
        "totalAmount": 44_000,
        "tenders": [{
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9d01",
            "tenderId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
            "kind": "cash",
            "name": "Cash",
            "amount": 44_000,
            "tenderedAmount": 50_000,
            "referenceNumber": null,
        }],
        "changeAmount": 6_000,
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "deviceId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10",
        "businessDate": "2026-12-20",
        "receivedAt": "2026-12-20T10:15:02.000Z",
        "status": "paid",
        "flags": [],
        "refunds": [],
    })
}

success_body!(
    pub(in crate::api) SaleBody,
    "Body of a successful response that returns one sale.",
    Sale,
    object_result(Sale::name(), "The sale.", sale_example())
);

response_examples!(
    GetSaleRefused,
    "The user lacks `sales.view` (`E-110011`), or the caller is a revoked cashier device (`E-170005`).",
    [
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "deviceRevoked",
            "The cashier device is revoked.",
            ApiError::DeviceRevoked
        ),
    ]
);

response_type!(
    SaleMissing,
    ApiError::SaleNotFound,
    "The sale does not exist, belongs to another tenant, or is in an outlet the caller does not work in (`E-400001`)."
);

// The jsonb column of the modifiers is read as text, as the entities explain.
#[derive(FromQueryResult)]
struct ModifierRow {
    sale_line_id: Uuid,
    modifier_id: Uuid,
    modifier_group_id: Uuid,
    name: String,
    price_delta: i64,
    ingredient_deltas: String,
}

async fn modifiers_of(
    tx: &TenantTx,
    sale_id: Uuid,
) -> Result<HashMap<Uuid, Vec<SaleLineModifier>>, ApiError> {
    let rows = ModifierRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select sale_line_id, modifier_id, modifier_group_id, name, price_delta,
                ingredient_deltas::text as ingredient_deltas
         from sale_line_modifier
         where tenant_id = $1 and sale_id = $2
         order by sale_line_id, ordinal",
        [tx.tenant_id().into(), sale_id.into()],
    ))
    .all(tx)
    .await
    .map_err(database_error)?;
    let mut by_line: HashMap<Uuid, Vec<SaleLineModifier>> = HashMap::new();
    for row in rows {
        let deltas: Vec<IngredientQuantity> = serde_json::from_str(&row.ingredient_deltas)
            .map_err(|error| internal("ingredient delta list", &error.to_string()))?;
        by_line
            .entry(row.sale_line_id)
            .or_default()
            .push(SaleLineModifier {
                modifier_id: row.modifier_id.to_string(),
                modifier_group_id: row.modifier_group_id.to_string(),
                name: row.name,
                price_delta: row.price_delta,
                ingredient_deltas: deltas,
            });
    }
    Ok(by_line)
}

// The parts of a stored sale as a read shows them. A value that the API does not know is a fault of
// the server, so it is an `Internal` and never passed on.
impl TryFrom<&sale_line_discount::Model> for SaleLineDiscount {
    type Error = ApiError;

    fn try_from(row: &sale_line_discount::Model) -> Result<Self, ApiError> {
        Ok(Self {
            application_id: row.application_id.to_string(),
            discount_id: row.discount_id.map(|id| id.to_string()),
            name: row.name.clone(),
            kind: stored_name("discount kind", &row.kind)?,
            scope: stored_name("discount scope", &row.scope)?,
            origin: stored_name("discount origin", &row.origin)?,
            // Hundredths of a percent, the places of `PERCENT`.
            percent: row.percent_bp.map(|bp| decimal::text(bp.into(), 2)),
            amount: row.amount,
            reason: row.reason.clone(),
            beneficiary_staff_id: row.beneficiary_staff_id.map(|id| id.to_string()),
        })
    }
}

impl TryFrom<&sale_tax::Model> for SaleTax {
    type Error = ApiError;

    fn try_from(row: &sale_tax::Model) -> Result<Self, ApiError> {
        Ok(Self {
            tax_type: stored_name("tax type", &row.tax_type)?,
            rate_percent: rate_text(row.rate_bp),
            base_amount: row.base_amount,
            amount: row.amount,
        })
    }
}

impl TryFrom<&sale_tender::Model> for SaleTender {
    type Error = ApiError;

    fn try_from(row: &sale_tender::Model) -> Result<Self, ApiError> {
        Ok(Self {
            id: row.id.to_string(),
            tender_id: row.tender_id.to_string(),
            kind: stored_name("tender kind", &row.kind)?,
            name: row.name.clone(),
            amount: row.amount,
            tendered_amount: row.tendered_amount,
            reference_number: row.reference_number.clone(),
        })
    }
}

async fn discounts_of(
    tx: &TenantTx,
    sale_id: Uuid,
) -> Result<HashMap<Uuid, Vec<SaleLineDiscount>>, ApiError> {
    let rows = sale_line_discount::Entity::find()
        .filter(sale_line_discount::Column::TenantId.eq(tx.tenant_id()))
        .filter(sale_line_discount::Column::SaleId.eq(sale_id))
        .order_by_asc(sale_line_discount::Column::SaleLineId)
        .order_by_asc(sale_line_discount::Column::Ordinal)
        .all(tx)
        .await
        .map_err(database_error)?;
    let mut by_line: HashMap<Uuid, Vec<SaleLineDiscount>> = HashMap::new();
    for row in &rows {
        by_line
            .entry(row.sale_line_id)
            .or_default()
            .push(SaleLineDiscount::try_from(row)?);
    }
    Ok(by_line)
}

fn line_of(
    row: &sale_line::Model,
    modifiers: Vec<SaleLineModifier>,
    discounts: Vec<SaleLineDiscount>,
    costs: Costs,
) -> SaleLineDetail {
    SaleLineDetail {
        id: row.id.to_string(),
        position: row.position,
        item_id: row.item_id.to_string(),
        item_name: row.item_name.clone(),
        barcode: row.barcode.clone(),
        recipe_version_id: row.recipe_version_id.map(|id| id.to_string()),
        quantity: row.quantity,
        list_unit_price: row.list_unit_price,
        modifiers,
        note: row.note.clone(),
        tax_rate_percent: row.tax_rate_bp.map(rate_text),
        line_amount: row.line_amount,
        discounts,
        net_amount: row.net_amount,
        total_amount: row.total_amount,
        cost_amount: row.cost_e4.and_then(|e4| costs.show(e4.into())),
        refunded_quantity: row.refunded_quantity,
        refunded_amount: row.refunded_amount,
    }
}

// The six reads of a sale are all on the first columns of a key, `(tenant_id, sale_id, ...)`.
async fn detail_of(tx: &TenantTx, row: sale::Model, costs: Costs) -> Result<Sale, ApiError> {
    let lines = sale_line::Entity::find()
        .filter(sale_line::Column::TenantId.eq(tx.tenant_id()))
        .filter(sale_line::Column::SaleId.eq(row.id))
        .order_by_asc(sale_line::Column::Position)
        .order_by_asc(sale_line::Column::Id)
        .all(tx)
        .await
        .map_err(database_error)?;
    let mut modifiers = modifiers_of(tx, row.id).await?;
    let mut discounts = discounts_of(tx, row.id).await?;
    let taxes = sale_tax::Entity::find()
        .filter(sale_tax::Column::TenantId.eq(tx.tenant_id()))
        .filter(sale_tax::Column::SaleId.eq(row.id))
        .order_by_asc(sale_tax::Column::Ordinal)
        .all(tx)
        .await
        .map_err(database_error)?;
    let tenders = tenders_of(tx, vec![row.id])
        .await?
        .remove(&row.id)
        .unwrap_or_default();
    Ok(Sale {
        id: row.id.to_string(),
        shift_id: row.shift_id.to_string(),
        staff_id: row.staff_id.to_string(),
        sold_at: utc_text(row.sold_at),
        order_number: row.order_number.clone(),
        receipt_number: row.receipt_number.clone(),
        order_note: row.order_note.clone(),
        lines: lines
            .iter()
            .map(|line| {
                line_of(
                    line,
                    modifiers.remove(&line.id).unwrap_or_default(),
                    discounts.remove(&line.id).unwrap_or_default(),
                    costs,
                )
            })
            .collect(),
        is_tax_inclusive: row.is_tax_inclusive,
        taxes: taxes
            .iter()
            .map(SaleTax::try_from)
            .collect::<Result<_, _>>()?,
        items_amount: row.items_amount,
        discount_amount: row.discount_amount,
        tax_amount: row.tax_amount,
        total_amount: row.total_amount,
        tenders: tenders
            .iter()
            .map(SaleTender::try_from)
            .collect::<Result<_, _>>()?,
        change_amount: row.change_amount,
        outlet_id: row.outlet_id.to_string(),
        device_id: row.device_id.to_string(),
        business_date: row.business_date.to_string(),
        received_at: utc_text(row.received_at),
        status: status_of(&row)?,
        flags: flags_of(&row)?,
        refunds: Vec::new(),
    })
}

#[utoipa::path(
    get,
    path = "/sales/{saleId}",
    operation_id = "getSale",
    tag = crate::api::SALES_TAG,
    summary = "Get a sale with its lines, taxes and payments",
    description = "Returns one sale as the till pushed it, with its lines, the modifiers and discounts of each line, its taxes and its payments. A later change of the catalogue, a price, a staff name or a tender name never changes it. A user needs `sales.view`. A cashier device needs no permission and reads only the sales of its own outlet. A sale that does not exist, belongs to another tenant, or is in an outlet the caller does not work in answers 404 `E-400001`. `refundedQuantity` and `refundedAmount` of each line show what is refunded so far, and `status` is the refund state of the whole sale. `refunds` is empty for now. `costAmount` of a line is null without `costs.view`, always for a device, and for a line that moved no stock. `flags` lists what the server found odd when it took the sale, in a fixed order. A device that is revoked answers 403 `E-170005`, and one that is locked is served. It works when the tenant is `read_only`.",
    params(("saleId" = String, Path, format = "uuid", description = "The sale.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01")),
    security(("session" = []), ("bearer" = []), ("device" = [])),
    responses(
        (status = OK, description = "The sale.", body = SaleBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(GetSaleRefused)),
        (status = NOT_FOUND, response = inline(SaleMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn get_sale(
    caller: SaleCaller,
    State(database): State<Database>,
    Path(sale_id): Path<String>,
) -> Result<Json<SaleBody>, Response> {
    caller.require_view()?;
    let sale_id = path_uuid(&sale_id, "saleId")?;

    let tx = TenantTx::begin(&database, caller.tenant_id())
        .await
        .map_err(database_error)?;
    let row = sale::Entity::find_by_id((tx.tenant_id(), sale_id))
        .filter(caller.in_scope())
        .one(&tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::SaleNotFound)?;
    let sale = detail_of(&tx, row, caller.costs()).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(SaleBody::new(sale, Meta::default())))
}
