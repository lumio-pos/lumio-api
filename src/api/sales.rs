// The sales area (`docs/contract/sales-refunds.md`): `listSales` and `getSale`, the reads of the
// sales that the cashier devices push (`sync/sale.rs`). A sale is never changed through these
// routes. The back office, the owner app and an online till read them, and a till reads only the
// sales of its own outlet. A sale of an outlet the caller does not work in is not found, as one of
// another tenant is (C110).

use std::collections::{BTreeSet, HashMap};

use axum::{
    Json,
    extract::{FromRef, FromRequestParts, Path, State},
    http::request::Parts,
    response::Response,
};
use sea_orm::{
    ColumnTrait, Condition, DbBackend, EntityTrait, ExprTrait, FromQueryResult, Order, QueryFilter,
    QueryOrder, QuerySelect, Statement,
    prelude::Uuid,
    sea_query::{Expr, Query},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema, openapi::Schema};

use super::{
    bill_settings::rate_text,
    business_dates::{date_error, filter_range},
    cursor::{Cursor, CursorPaging},
    devices::principal::DevicePrincipal,
    envelope::{Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidQueryOrCursorRequest, InvalidQueryRequest,
        NotSignedIn, database_error, invalid_query, response_examples, response_type,
    },
    fields::path_uuid,
    principal::AnyPrincipal,
    quantity::IngredientQuantity,
    query::ApiQuery,
    stock::Costs,
    subscription::utc_text,
    sync::{
        SaleLineDiscount, SaleLineModifier, SaleTax, SaleTender, discounts_schema,
        modifiers_schema, taxes_schema, tenders_schema,
    },
    tenders::TenderKind,
};
use crate::{
    db::{
        Database, TenantTx,
        entity::{sale, sale_line, sale_line_discount, sale_tax, sale_tender},
    },
    identity::{DeviceSession, Identity},
    permission::Permission,
};

/// A fact about a sale that the server accepted and that the owner should look at.
///
/// - `unknown_reference`: the sale names an item, a tender, a staff member or a shift that the server does not know, or a shift of another till.
/// - `receipt_number_reused`: another sale of the same till has this receipt number already.
/// - `totals_mismatch`: the amounts of the sale do not add up. The server adds up what the till sent and never works out a price or a tax itself. It is also set when the stock the sale takes out is more than the stock records can hold, and then the sale takes no stock out.
/// - `staff_lacked_permission`: the role of the staff member lacks a permission the sale needed, such as selling or giving a manual discount.
/// - `clock_out_of_range`: the time the till gave for the sale is more than 5 minutes after the server received it, or more than 7 days before.
// Declared in alphabetical order, so a set of them is stored in the order that the flags of a shift
// are stored in.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("totals_mismatch"))]
pub(super) enum SaleFlag {
    ClockOutOfRange,
    ReceiptNumberReused,
    StaffLackedPermission,
    TotalsMismatch,
    UnknownReference,
}

impl SaleFlag {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::ClockOutOfRange => "clock_out_of_range",
            Self::ReceiptNumberReused => "receipt_number_reused",
            Self::StaffLackedPermission => "staff_lacked_permission",
            Self::TotalsMismatch => "totals_mismatch",
            Self::UnknownReference => "unknown_reference",
        }
    }
}

/// The refund state of a sale.
///
/// - `paid`: no line of the sale is refunded.
/// - `partially_refunded`: at least one line quantity is refunded and some quantity remains refundable.
/// - `refunded`: every line quantity is refunded.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("paid"))]
pub(super) enum SaleStatus {
    Paid,
    PartiallyRefunded,
    Refunded,
}

impl SaleStatus {
    fn name(self) -> &'static str {
        match self {
            Self::Paid => "paid",
            Self::PartiallyRefunded => "partially_refunded",
            Self::Refunded => "refunded",
        }
    }
}

/// Why a refund was made.
///
/// - `customer_returned`: the customer brought the goods back.
/// - `wrong_item`: the wrong item was sold or served.
/// - `quality_issue`: the item or drink was spoiled or defective.
/// - `cashier_error`: the sale was keyed wrongly.
/// - `other`: any other reason, and then the refund has a note.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("customer_returned"))]
pub(super) enum RefundReason {
    CustomerReturned,
    WrongItem,
    QualityIssue,
    CashierError,
    Other,
}

// A value that the API does not know, read from a column that holds one of its names, is a fault of
// the server: it is logged and answered as `E-100001`, and never passed on.
fn internal(what: &str, value: &str) -> ApiError {
    tracing::error!(value, "a stored {what} is not one the API knows");
    ApiError::Internal
}

/// The value of an enum of the API that a column stores by its name.
pub(super) fn stored_name<T: DeserializeOwned>(what: &str, name: &str) -> Result<T, ApiError> {
    T::deserialize(serde::de::value::StrDeserializer::<serde::de::value::Error>::new(name))
        .map_err(|_| internal(what, name))
}

/// Who calls a sale read: a signed-in user of the back office or the owner app, or the cashier
/// device itself, which finds a sale of its outlet to refund. The back office reads with the
/// session cookie and the owner app with its bearer token, as `AnyPrincipal` takes them.
pub(super) enum SaleCaller {
    User(AnyPrincipal),
    Device(DeviceSession),
}

impl<S> FromRequestParts<S> for SaleCaller
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        // A device token has the shape of an owner-app token, so the lookup of the owner app finds
        // no session for it, and the device lookup is the next to try. A refusal of the user
        // session itself is the answer.
        match AnyPrincipal::from_request_parts(parts, state).await {
            Ok(principal) => Ok(Self::User(principal)),
            Err(ApiError::NotSignedIn) => {
                let device = DevicePrincipal::from_request_parts(parts, state).await?;
                Ok(Self::Device(device.session))
            }
            Err(error) => Err(error),
        }
    }
}

impl SaleCaller {
    fn tenant_id(&self) -> Uuid {
        match self {
            Self::User(principal) => principal.session.tenant_id,
            Self::Device(session) => session.tenant_id,
        }
    }

    /// Refuses with 403 `E-110011` a user whose role lacks `sales.view`. A device needs none,
    /// because it reads only what its outlet sold.
    fn require_view(&self) -> Result<(), ApiError> {
        match self {
            Self::User(principal) => principal.require(Permission::SalesView),
            Self::Device(_) => Ok(()),
        }
    }

    /// A device never sees a cost (`docs/contract/conventions.md`, "Cost fields").
    fn costs(&self) -> Costs {
        match self {
            Self::User(principal) => Costs::of(&principal.session),
            Self::Device(_) => Costs::none(),
        }
    }

    // The outlet list of a caller who works in all outlets holds every outlet, an archived one
    // included, so it answers for both kinds of user.
    fn works_in(&self, outlet_id: Uuid) -> bool {
        match self {
            Self::User(principal) => principal.session.outlet_ids.contains(&outlet_id),
            Self::Device(session) => session.outlet_id == outlet_id,
        }
    }

    // A caller who works in all outlets needs no filter, and an outlet opened later is covered too.
    fn in_scope(&self) -> Condition {
        match self {
            Self::User(principal) if principal.session.has_all_outlets => Condition::all(),
            Self::User(principal) => Condition::all()
                .add(sale::Column::OutletId.is_in(principal.session.outlet_ids.iter().copied())),
            Self::Device(session) => {
                Condition::all().add(sale::Column::OutletId.eq(session.outlet_id))
            }
        }
    }
}

/// What a till took for one payment of a sale.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct SaleTenderSummary {
    /// The configured tender, as the till held it.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    tender_id: String,
    #[schema(inline)]
    kind: TenderKind,
    /// The name of the tender at the time of sale.
    #[schema(min_length = 1, examples("Cash"))]
    name: String,
    /// The amount applied to the bill, in rupiah. For cash it is net of the change given.
    #[schema(format = Int64, examples(44_000))]
    amount: i64,
}

fn tender_summary_example() -> Value {
    json!({
        "tenderId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
        "kind": "cash",
        "name": "Cash",
        "amount": 44_000,
    })
}

fn summary_tenders() -> Schema {
    array_result(
        "SaleTenderSummary",
        "How the sale was paid. More than one is a split payment.",
        json!([tender_summary_example()]),
    )
}

fn flags_schema() -> Schema {
    array_result(
        "SaleFlag",
        "What the server found odd about the sale when it took it, in a fixed order. Empty when nothing.",
        json!(["totals_mismatch"]),
    )
}

/// One row of the list of sales.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct SaleSummary {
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
    /// The sum of the discounts of every line, in rupiah.
    #[schema(format = Int64, examples(4_000))]
    discount_amount: i64,
    /// The sum of the taxes, in rupiah.
    #[schema(format = Int64, examples(4_000))]
    tax_amount: i64,
    /// What the customer owed, in rupiah.
    #[schema(format = Int64, examples(44_000))]
    total_amount: i64,
    #[schema(schema_with = summary_tenders)]
    tenders: Vec<SaleTenderSummary>,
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
    #[schema(inline)]
    status: SaleStatus,
    #[schema(schema_with = flags_schema)]
    flags: Vec<SaleFlag>,
}

fn summary_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01",
        "shiftId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10",
        "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20",
        "soldAt": "2026-12-20T10:15:00.000Z",
        "orderNumber": "A-017",
        "receiptNumber": "A01-000412",
        "discountAmount": 4_000,
        "taxAmount": 4_000,
        "totalAmount": 44_000,
        "tenders": [tender_summary_example()],
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "deviceId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10",
        "businessDate": "2026-12-20",
        "status": "paid",
        "flags": [],
    })
}

/// A line of a sale as the till sold it, with its cost and what is refunded so far.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct SaleLineDetail {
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
        pattern = "^[0-9]{1,9}(\\.[0-9]{1,4})?$",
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
pub(super) struct RefundSummary {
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
pub(super) struct Sale {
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
    pub(super) SaleListBody,
    "Body of a successful response that returns a page of sales.",
    Vec<SaleSummary>,
    array_result(
        SaleSummary::name(),
        "The sales of the page.",
        json!([summary_example()])
    )
);

success_body!(
    pub(super) SaleBody,
    "Body of a successful response that returns one sale.",
    Sale,
    object_result(Sale::name(), "The sale.", sale_example())
);

/// Query of `listSales`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct SaleListQuery {
    /// Where the page starts: the `meta.nextCursor` of the previous page, sent unchanged, with the same `sort`. Absent starts at the first sale.
    #[param(example = "1797674400000000~0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01")]
    cursor: Option<String>,
    /// How many sales a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    limit: Option<u64>,
    /// `soldAt`, or `-soldAt` for the newest first. Default `-soldAt`.
    #[param(example = "-soldAt")]
    sort: Option<String>,
    /// Only the sales of this outlet.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")]
    outlet_id: Option<String>,
    /// Only the sales whose business date is this day or later, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-01")]
    business_date_from: Option<String>,
    /// Only the sales whose business date is this day or earlier, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-31")]
    business_date_to: Option<String>,
    /// Only the sales of this shift.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")]
    shift_id: Option<String>,
    /// Only the sales rung by this staff member.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")]
    staff_id: Option<String>,
    /// Only the sales made on this till.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")]
    device_id: Option<String>,
    /// Only the sales with a payment on this tender.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")]
    tender_id: Option<String>,
    /// Only the sales with a payment of this kind. With `tenderId`, one payment must match both.
    #[param(inline, example = "cash")]
    tender_kind: Option<TenderKind>,
    /// Only the sales with this order number, matched whole and ignoring letter case. Needs `outletId`, or `businessDateFrom` and `businessDateTo`.
    #[param(example = "A-017")]
    order_number: Option<String>,
    /// Only the sales with this receipt number, matched whole. Needs `outletId`, or `businessDateFrom` and `businessDateTo`.
    #[param(example = "A01-000412")]
    receipt_number: Option<String>,
    /// Only the sales in this refund state.
    #[param(inline, example = "paid")]
    status: Option<SaleStatus>,
}

response_examples!(
    ListSalesRefused,
    "The user lacks `sales.view` (`E-110011`), `outletId` is not an outlet the caller works in (`E-180002`), or the caller is a revoked cashier device (`E-170005`).",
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

fn uuid_param(raw: Option<&str>, name: &str) -> Result<Option<Uuid>, Response> {
    raw.map(|raw| path_uuid(raw, name)).transpose()
}

// PostgreSQL cannot hold a NUL in a text, so one in a filter would fail in the database.
fn text_param<'a>(raw: Option<&'a str>, name: &str) -> Result<Option<&'a str>, Response> {
    match raw {
        Some(text) if text.contains('\0') => Err(invalid_query(format!(
            "`{name}` holds a character that no number has."
        ))),
        other => Ok(other),
    }
}

fn status_of(row: &sale::Model) -> Result<SaleStatus, ApiError> {
    stored_name("sale status", &row.status)
}

fn flags_of(row: &sale::Model) -> Result<Vec<SaleFlag>, ApiError> {
    let flags: BTreeSet<SaleFlag> = row
        .flags
        .iter()
        .map(|name| stored_name("sale flag", name))
        .collect::<Result<_, _>>()?;
    Ok(flags.into_iter().collect())
}

// A sale with a payment that matches the filter, whatever else it was paid with. Both conditions
// are on the same payment, and no join is made, so a sale paid in two parts is listed once.
fn paid_with(tender_id: Option<Uuid>, kind: Option<TenderKind>) -> Condition {
    let column = |column| Expr::col((sale_tender::Entity, column));
    let mut payment = Query::select();
    payment
        .expr(Expr::val(1))
        .from(sale_tender::Entity)
        .and_where(
            column(sale_tender::Column::TenantId).equals((sale::Entity, sale::Column::TenantId)),
        )
        .and_where(column(sale_tender::Column::SaleId).equals((sale::Entity, sale::Column::Id)));
    if let Some(tender_id) = tender_id {
        payment.and_where(column(sale_tender::Column::TenderId).eq(tender_id));
    }
    if let Some(kind) = kind {
        payment.and_where(column(sale_tender::Column::Kind).eq(kind.name()));
    }
    Condition::all().add(Expr::exists(payment))
}

// Whole and ignoring case. No index serves it: the row-level security policy runs before a
// function that is not leakproof, such as lower, so the planner may not use an index on the
// lower case text. The outlet or the date range that the filter requires bounds the rows it reads.
fn order_number_is(number: &str) -> Expr {
    Expr::cust_with_values("lower(\"sale\".\"order_number\") = lower($1)", [number])
}

async fn tenders_of(
    tx: &TenantTx,
    sale_ids: Vec<Uuid>,
) -> Result<HashMap<Uuid, Vec<sale_tender::Model>>, ApiError> {
    let rows = sale_tender::Entity::find()
        .filter(sale_tender::Column::TenantId.eq(tx.tenant_id()))
        .filter(sale_tender::Column::SaleId.is_in(sale_ids))
        .order_by_asc(sale_tender::Column::SaleId)
        .order_by_asc(sale_tender::Column::Position)
        .order_by_asc(sale_tender::Column::Id)
        .all(tx)
        .await
        .map_err(database_error)?;
    let mut by_sale: HashMap<Uuid, Vec<sale_tender::Model>> = HashMap::new();
    for row in rows {
        by_sale.entry(row.sale_id).or_default().push(row);
    }
    Ok(by_sale)
}

fn summary_of(
    row: &sale::Model,
    tenders: Vec<sale_tender::Model>,
) -> Result<SaleSummary, ApiError> {
    let tenders = tenders
        .into_iter()
        .map(|tender| {
            Ok(SaleTenderSummary {
                tender_id: tender.tender_id.to_string(),
                kind: stored_name("tender kind", &tender.kind)?,
                name: tender.name,
                amount: tender.amount,
            })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(SaleSummary {
        id: row.id.to_string(),
        shift_id: row.shift_id.to_string(),
        staff_id: row.staff_id.to_string(),
        sold_at: utc_text(row.sold_at),
        order_number: row.order_number.clone(),
        receipt_number: row.receipt_number.clone(),
        discount_amount: row.discount_amount,
        tax_amount: row.tax_amount,
        total_amount: row.total_amount,
        tenders,
        outlet_id: row.outlet_id.to_string(),
        device_id: row.device_id.to_string(),
        business_date: row.business_date.to_string(),
        status: status_of(row)?,
        flags: flags_of(row)?,
    })
}

#[utoipa::path(
    get,
    path = "/sales",
    operation_id = "listSales",
    tag = crate::api::SALES_TAG,
    summary = "List the sales of the outlets the caller can see",
    description = "Returns one page of sales, newest first unless `sort` says otherwise, as the tills have pushed them. A sale is listed once its push is acknowledged, flagged or not, so a sale on a till that has not synced is missing. A user needs `sales.view` and sees the sales of the outlets the user works in. A cashier device needs no permission and sees the sales of its own outlet. An `outletId` that the caller does not work in, an unknown one included, answers 403 `E-180002`. The filters combine with and. The date filters bound `businessDate` and include both days. A sale matches `tenderId` and `tenderKind` when one of its payments matches both, and it is listed once however it was paid. `orderNumber` matches the whole number ignoring letter case, and it is not unique. `receiptNumber` matches the whole number, and several sales can have it, because it is unique per till only. Each of them needs `outletId`, or `businessDateFrom` and `businessDateTo` together, and the outlet of a device counts as `outletId`. Otherwise the call answers 400 `E-100008`, naming the parameter. `businessDateFrom` after `businessDateTo`, a date that is not written `YYYY-MM-DD` or does not exist, and a `sort`, `status` or `tenderKind` that is not listed answer 400 `E-100008` too. The order is `sort`, then `id` in the same direction, so sales with the same time never skip or repeat across pages. Send a `cursor` only with the `sort` it came from. A malformed `cursor` answers 400 `E-100011`. The page holds no total: `meta.hasMore` says whether sales follow, and `meta.nextCursor` is the `cursor` of the next page. A device that is revoked answers 403 `E-170005`, and one that is locked is served. It works when the tenant is `read_only`.",
    params(SaleListQuery),
    security(("session" = []), ("bearer" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of sales.", body = SaleListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryOrCursorRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ListSalesRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_sales(
    caller: SaleCaller,
    State(database): State<Database>,
    query: Result<ApiQuery<SaleListQuery>, Response>,
) -> Result<Json<SaleListBody>, Response> {
    caller.require_view()?;
    let ApiQuery(query) = query?;
    let paging = CursorPaging::new(query.cursor.as_deref(), query.limit)?;
    let order = match query.sort.as_deref() {
        None | Some("-soldAt") => Order::Desc,
        Some("soldAt") => Order::Asc,
        Some(_) => {
            return Err(invalid_query("`sort` is `soldAt` or `-soldAt`.".to_owned()));
        }
    };
    let outlet_id = uuid_param(query.outlet_id.as_deref(), "outletId")?;
    let shift_id = uuid_param(query.shift_id.as_deref(), "shiftId")?;
    let staff_id = uuid_param(query.staff_id.as_deref(), "staffId")?;
    let device_id = uuid_param(query.device_id.as_deref(), "deviceId")?;
    let tender_id = uuid_param(query.tender_id.as_deref(), "tenderId")?;
    let order_number = text_param(query.order_number.as_deref(), "orderNumber")?;
    let receipt_number = text_param(query.receipt_number.as_deref(), "receiptNumber")?;
    if outlet_id.is_some_and(|id| !caller.works_in(id)) {
        return Err(ApiError::OutletOutOfScope.into());
    }
    // Without the outlet or a date range the number would be looked for in every sale of the tenant.
    let narrowed = outlet_id.is_some()
        || matches!(caller, SaleCaller::Device(_))
        || (query.business_date_from.is_some() && query.business_date_to.is_some());
    let number = match (order_number, receipt_number) {
        (Some(_), _) => Some("orderNumber"),
        (None, Some(_)) => Some("receiptNumber"),
        (None, None) => None,
    };
    if let Some(name) = number
        && !narrowed
    {
        return Err(invalid_query(format!(
            "`{name}` needs `outletId`, or `businessDateFrom` and `businessDateTo` together."
        )));
    }

    let mut select = sale::Entity::find().filter(caller.in_scope());
    for (column, value) in [
        (sale::Column::OutletId, outlet_id),
        (sale::Column::ShiftId, shift_id),
        (sale::Column::StaffId, staff_id),
        (sale::Column::DeviceId, device_id),
    ] {
        if let Some(value) = value {
            select = select.filter(column.eq(value));
        }
    }
    if let Some(status) = query.status {
        select = select.filter(sale::Column::Status.eq(status.name()));
    }
    if let Some(number) = order_number {
        select = select.filter(order_number_is(number));
    }
    if let Some(number) = receipt_number {
        select = select.filter(sale::Column::ReceiptNumber.eq(number));
    }
    if tender_id.is_some() || query.tender_kind.is_some() {
        select = select.filter(paid_with(tender_id, query.tender_kind));
    }
    let mut select = filter_range(
        select,
        sale::Column::BusinessDate,
        query.business_date_from.as_deref(),
        query.business_date_to.as_deref(),
    )?;
    if let Some(after) = paging.after() {
        select =
            select.filter(after.rows_after(order.clone(), sale::Column::SoldAt, sale::Column::Id));
    }
    let select = select
        .order_by(sale::Column::SoldAt, order.clone())
        .order_by(sale::Column::Id, order)
        .limit(paging.fetch_limit());

    let tx = TenantTx::begin(&database, caller.tenant_id())
        .await
        .map_err(database_error)?;
    let mut rows = select.all(&tx).await.map_err(date_error)?;
    let meta = paging.finish(&mut rows, |row| Cursor::new(row.sold_at, row.id));
    let mut tenders = tenders_of(&tx, rows.iter().map(|row| row.id).collect()).await?;
    tx.commit().await.map_err(database_error)?;
    let sales = rows
        .iter()
        .map(|row| summary_of(row, tenders.remove(&row.id).unwrap_or_default()))
        .collect::<Result<_, _>>()?;
    Ok(Json(SaleListBody::new(sales, meta)))
}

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
            .push(SaleLineModifier::stored(
                row.modifier_id,
                row.modifier_group_id,
                row.name,
                row.price_delta,
                deltas,
            ));
    }
    Ok(by_line)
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
pub(super) async fn get_sale(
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
