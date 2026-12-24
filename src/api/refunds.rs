// The refunds area (`docs/contract/sales-refunds.md`): `createRefund` pays back part or all of a
// sale from the back office or from a cashier device that is online, a till pushes the refunds it
// made (`sync/refund.rs`), and `listRefunds` and `getRefund` read them. A refund is a fact that is
// never edited or deleted. It writes the refund and its lines, the refund counters of the sale
// lines, the status of the sale, the stock ledger and, for cash, the shift, in one transaction.

use axum::{
    extract::{FromRef, FromRequestParts},
    http::request::Parts,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{ToSchema, openapi::Schema};

use super::{
    envelope::array_result,
    error::ApiError,
    principal::{Principal, UserOrDevice, user_or_device},
    tenders::TenderKind,
};
use crate::identity::{DeviceSession, Identity};

pub(in crate::api) mod amounts;
pub(super) mod create;
mod pin;
pub(super) mod read;
pub(super) mod write;

/// Who calls `createRefund`: a signed-in user of the back office, or the cashier device itself. The
/// owner app is read-only at launch, so its token is refused as a user and as a device.
pub(super) enum RefundCaller {
    User(Box<Principal>),
    Device(DeviceSession),
}

impl<S> FromRequestParts<S> for RefundCaller
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        Ok(match user_or_device::<Principal, _>(parts, state).await? {
            UserOrDevice::User(principal) => Self::User(Box::new(principal)),
            UserOrDevice::Device(session) => Self::Device(session),
        })
    }
}

/// Why a refund was made.
///
/// - `customer_returned`: the customer brought the goods back.
/// - `wrong_item`: the wrong item was sold or served.
/// - `quality_issue`: the item or drink was spoiled or defective.
/// - `cashier_error`: the sale was keyed wrongly.
/// - `other`: any other reason, and then `createRefund` asks for a note.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("customer_returned"))]
pub(in crate::api) enum RefundReason {
    CustomerReturned,
    WrongItem,
    QualityIssue,
    CashierError,
    Other,
}

impl RefundReason {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::CustomerReturned => "customer_returned",
            Self::WrongItem => "wrong_item",
            Self::QualityIssue => "quality_issue",
            Self::CashierError => "cashier_error",
            Self::Other => "other",
        }
    }
}

/// What happens to the stock of a refunded line.
///
/// - `return_to_stock`: the goods go back on the shelf or the ingredients can be used again. The stock comes back at the cost the sale took it out at.
/// - `waste`: the goods or the made drink are lost. The stock stays taken out, and the lost quantity and its cost are recorded as waste.
///
/// On a sale line with `isPassThrough` true, `return_to_stock` means that the money came back to the shop, and `waste` that it is gone.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("return_to_stock"))]
pub(in crate::api) enum StockAction {
    ReturnToStock,
    Waste,
}

impl StockAction {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::ReturnToStock => "return_to_stock",
            Self::Waste => "waste",
        }
    }
}

/// A problem the server found in a refund that a till pushed. The refund is stored, and the owner should look at it.
///
/// - `clock_out_of_range`: the time the till gave for the refund is more than 5 minutes after the server received it, or more than 7 days before.
/// - `quantity_exceeded`: more units were refunded than were left on a line. The money counts in full, the units, the tax, the cost and the stock only once.
/// - `staff_lacked_permission`: the role of the staff member lacks the permission to refund. The role is the one the staff member holds when the server receives the refund, so a role changed since can cause the flag.
/// - `totals_mismatch`: an amount is more than 1 rupiah from the amount that `createRefund` works out for the units, or the stock is beyond what the records can hold, and then the refund moves no stock.
/// - `unknown_reference`: the shift is unknown, or another till opened it.
// Declared in alphabetical order, so a set of them is stored in the order that the flags of a sale
// are stored in.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("quantity_exceeded"))]
pub(in crate::api) enum RefundFlag {
    ClockOutOfRange,
    QuantityExceeded,
    StaffLackedPermission,
    TotalsMismatch,
    UnknownReference,
}

impl RefundFlag {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::ClockOutOfRange => "clock_out_of_range",
            Self::QuantityExceeded => "quantity_exceeded",
            Self::StaffLackedPermission => "staff_lacked_permission",
            Self::TotalsMismatch => "totals_mismatch",
            Self::UnknownReference => "unknown_reference",
        }
    }
}

fn flags_schema() -> Schema {
    array_result(
        "RefundFlag",
        "What the server found odd about the refund when it took it from a till, in a fixed order. Empty when nothing, and for every refund of `createRefund`.",
        json!([]),
    )
}

/// A refund of a sale, as one row of the list and of the history of the sale.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct RefundSummary {
    /// Refund id, made by the client.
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
    /// When the refund was made, in UTC: the server clock for `createRefund`, and the till clock for one that a till pushed.
    #[schema(format = DateTime, examples("2026-12-21T09:30:00.000Z"))]
    created_at: String,
    #[schema(inline)]
    reason: RefundReason,
    #[schema(inline)]
    kind: TenderKind,
    /// The amount paid back, in rupiah. It is 0 when the refund holds only free lines.
    #[schema(format = Int64, minimum = 0, examples(22_000))]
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
    #[schema(schema_with = flags_schema)]
    flags: Vec<RefundFlag>,
    /// The name of the staff member when the refund was made.
    #[schema(min_length = 1, examples("Siti"))]
    staff_name: String,
    /// The tender the money went back by.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f30")
    )]
    tender_id: String,
    /// The name the tender has now.
    #[schema(min_length = 1, examples("Tunai"))]
    tender_name: String,
}

fn summary_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7ba001",
        "saleId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01",
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "businessDate": "2026-12-21",
        "createdAt": "2026-12-21T09:30:00.000Z",
        "reason": "customer_returned",
        "kind": "cash",
        "totalAmount": 22_000,
        "taxAmount": 2_000,
        "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20",
        "flags": [],
        "staffName": "Siti",
        "tenderId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f30",
        "tenderName": "Tunai",
    })
}

pub(in crate::api) fn summaries_schema() -> Schema {
    array_result(
        "RefundSummary",
        "The refunds of the sale, oldest first. Empty when none.",
        json!([summary_example()]),
    )
}

/// One refund with its lines.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct Refund {
    /// Refund id, made by the client.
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
    /// When the refund was made, in UTC: the server clock for `createRefund`, and the till clock for one that a till pushed.
    #[schema(format = DateTime, examples("2026-12-21T09:30:00.000Z"))]
    created_at: String,
    #[schema(inline)]
    reason: RefundReason,
    #[schema(inline)]
    kind: TenderKind,
    /// The amount paid back, in rupiah. It is 0 when the refund holds only free lines.
    #[schema(format = Int64, minimum = 0, examples(22_000))]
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
    #[schema(schema_with = flags_schema)]
    flags: Vec<RefundFlag>,
    /// The shift whose cash or totals the refund moved. Null for a refund by another tender than cash that names no shift.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")
    )]
    shift_id: Option<String>,
    /// The cashier device that made the refund. Null when the back office did.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    device_id: Option<String>,
    /// The name of the staff member when the refund was made.
    #[schema(min_length = 1, examples("Siti"))]
    staff_name: String,
    /// Free text. `createRefund` requires it when the reason is `other`. A refund that a till pushed can have that reason and no note.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 500,
        examples("The cup was cracked")
    )]
    note: Option<String>,
    /// The tender the money went back by.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    tender_id: String,
    /// The name of the tender now.
    #[schema(min_length = 1, examples("Tunai"))]
    tender_name: String,
    /// The reference of the pay-back, for matching it by hand. Null when there is none.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 64,
        examples("TRF-20261221-0042")
    )]
    reference_number: Option<String>,
    #[schema(schema_with = lines_schema)]
    lines: Vec<RefundLine>,
}

/// One refunded line of a sale.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct RefundLine {
    /// The line of the sale.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01")
    )]
    sale_line_id: String,
    /// The name of the item at the time of sale.
    #[schema(examples("Es kopi susu"))]
    item_name: String,
    /// The quantity refunded, a whole number. As the till sent it, so a refund flagged `quantity_exceeded` can name more units than were left.
    #[schema(format = Int32, minimum = 1, examples(1))]
    quantity: i32,
    /// The amount paid back for this quantity, in rupiah. It is 0 for a free line. For a refund that a till pushed, the amount as the till sent it, so a refund flagged `quantity_exceeded` or `totals_mismatch` can pay back more than the line has left.
    #[schema(format = Int64, minimum = 0, examples(22_000))]
    amount: i64,
    #[schema(inline)]
    stock_action: StockAction,
    /// The cost of the refunded quantity in rupiah, with up to 4 decimals and no trailing zero: its share of the cost of the sale line, so the refunds of a line add up to that cost. Null without `costs.view`, and when the cost of the sale line is unknown.
    #[schema(
        required = true,
        pattern = "^[0-9]+(\\.[0-9]{1,4})?$",
        examples("625.25")
    )]
    cost_amount: Option<String>,
}

fn line_example() -> Value {
    json!({
        "saleLineId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01",
        "itemName": "Es kopi susu",
        "quantity": 1,
        "amount": 22_000,
        "stockAction": "return_to_stock",
        "costAmount": "625.25",
    })
}

fn lines_schema() -> Schema {
    array_result(
        "RefundLine",
        "The refunded lines, in the order of the receipt.",
        json!([line_example()]),
    )
}

fn refund_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7ba001",
        "saleId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01",
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "businessDate": "2026-12-21",
        "createdAt": "2026-12-21T09:30:00.000Z",
        "reason": "customer_returned",
        "kind": "cash",
        "totalAmount": 22_000,
        "taxAmount": 2_000,
        "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20",
        "flags": [],
        "shiftId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10",
        "deviceId": null,
        "staffName": "Siti",
        "note": null,
        "tenderId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
        "tenderName": "Tunai",
        "referenceNumber": null,
        "lines": [line_example()],
    })
}
