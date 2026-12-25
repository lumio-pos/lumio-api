// `listShifts`, `getShift`, `listShiftCashMovements` and `forceCloseShift`
// (`docs/contract/shifts-till-close.md`, "Operations"), and `getShiftReport` in `report`. A shift is
// made by the operations a till pushes (`sync/shift.rs`), and these routes only read it, except the
// one that closes it from the back office. A shift of an outlet the caller does not work in is not
// found, as one of another tenant is (C110).

use std::collections::{BTreeSet, HashMap};

use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, QueryFilter, QuerySelect, Statement,
    prelude::Uuid, sea_query::LockType,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema, openapi::Schema};

use super::{
    business_dates::filter_range,
    cursor::{Cursor, CursorPaging, order_of},
    envelope::{Meta, array_result, nullable_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidBodyOrPathRequest,
        InvalidQueryOrCursorRequest, InvalidQueryRequest, NotSignedIn, PayloadTooLarge,
        PermissionRefused, WriteRefused, database_error, internal, response_examples,
        response_type,
    },
    fields::{display_text, path_uuid, rupiah, stored_name, uuid_param},
    json::ApiJson,
    paging::{Paging, SortBy},
    principal::{AnyPrincipal, Principal, StaffPrincipal},
    query::ApiQuery,
    read_only::ensure_writable,
    subscription::utc_text,
    tenders::TenderKind,
};
use crate::{
    audit,
    db::{
        Database, TenantTx,
        entity::{cash_movement, device, shift, staff},
    },
    identity::Person,
    permission::Permission,
};

pub(super) mod report;
pub(in crate::api) mod totals;

/// The longest note a till sends with a cash movement, and a manager with a force close.
pub(super) const NOTE_MAX: usize = 200;
/// The largest amount of money a shift operation can carry, in either direction. An amount past it
/// is not a fact the server can add up, so the operation is not read.
pub(super) const MAX_AMOUNT: i64 = 10_000_000_000_000;

/// Who did something: a staff profile.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct StaffRef {
    /// Staff profile id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")
    )]
    id: String,
    /// The display name of the profile now, not when it acted. Null when the tenant has no profile with this `id`, as when a till sends an id it should not know.
    #[schema(required = true, min_length = 1, max_length = 100, examples("Siti"))]
    name: Option<String>,
}

fn staff_ref(id: Uuid, names: &HashMap<Uuid, String>) -> StaffRef {
    StaffRef {
        id: id.to_string(),
        name: names.get(&id).cloned(),
    }
}

fn staff_ref_example() -> Value {
    json!({"id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20", "name": "Siti"})
}

fn opened_by() -> Schema {
    object_result("StaffRef", "Who opened the shift.", staff_ref_example())
}

fn closed_by() -> Schema {
    nullable_result(
        "StaffRef",
        "Who closed the shift: the staff member signed in on the till, or the manager who closed it from the back office. Null while the shift is open.",
        staff_ref_example(),
    )
}

fn close_source() -> Schema {
    nullable_result(
        "ShiftCloseSource",
        "Where the close came from. Null while the shift is open.",
        json!("device"),
    )
}

fn created_by() -> Schema {
    object_result(
        "StaffRef",
        "The staff member who was signed in on the till. For a cash refund, the one who made the refund, also from the back office.",
        staff_ref_example(),
    )
}

/// Whether a shift is still open.
///
/// - `open`: opened and not closed.
/// - `closed`: closed by the till or by the back office.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("open"))]
pub(super) enum ShiftStatus {
    Open,
    Closed,
}

impl ShiftStatus {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Self::Open, Self::Closed]
            .into_iter()
            .find(|status| status.name() == name)
    }
}

/// Where the close of a shift came from.
///
/// - `device`: closed on the till and pushed.
/// - `back_office`: closed by a manager with `forceCloseShift`.
#[derive(Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("device"))]
pub(super) enum ShiftCloseSource {
    Device,
    BackOffice,
}

impl ShiftCloseSource {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Device => "device",
            Self::BackOffice => "back_office",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Self::Device, Self::BackOffice]
            .into_iter()
            .find(|source| source.name() == name)
    }
}

/// A fact about a shift that the server accepted and that the owner should look at.
///
/// - `second_open_on_device`: the shift was opened while another shift of the same till was still open. Both are kept, and a sale that names either is accepted.
/// - `ops_after_close`: a close, a cash movement, a sale or a pushed refund arrived for a shift that was already closed, by the till or by `forceCloseShift`. A cash movement and the cash of a sale or a refund still count in `expectedCash`. When a close from the till follows a force close, the shift shows the count of the till and both counts are kept.
/// - `staff_lacked_permission`: the role of the staff member lacks the permission the operation needs. The operation happened, so it is kept. The role is the one the staff member holds when the server receives it, so a role changed since can cause the flag.
/// - `clock_out_of_range`: the time the till gave for an operation is more than 5 minutes after the server received it, or more than 7 days before.
/// - `unknown_reference`: the operation names a shift or a staff member the server does not know, or it is a refund that the server could not store because it does not know the sale, a line, the tender or the staff member. The cash of that refund still counts in `expectedCash`.
/// - `value_out_of_range`: an amount or a note is outside what a till is meant to send, such as a negative opening float, a negative count, an amount below 1 or an empty note. The value is kept as sent. It is also raised when a cash record has a `reason` the server does not know, which is stored as null.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("ops_after_close"))]
pub(in crate::api) enum ShiftFlag {
    SecondOpenOnDevice,
    OpsAfterClose,
    StaffLackedPermission,
    ClockOutOfRange,
    UnknownReference,
    ValueOutOfRange,
}

impl ShiftFlag {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::SecondOpenOnDevice => "second_open_on_device",
            Self::OpsAfterClose => "ops_after_close",
            Self::StaffLackedPermission => "staff_lacked_permission",
            Self::ClockOutOfRange => "clock_out_of_range",
            Self::UnknownReference => "unknown_reference",
            Self::ValueOutOfRange => "value_out_of_range",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [
            Self::SecondOpenOnDevice,
            Self::OpsAfterClose,
            Self::StaffLackedPermission,
            Self::ClockOutOfRange,
            Self::UnknownReference,
            Self::ValueOutOfRange,
        ]
        .into_iter()
        .find(|flag| flag.name() == name)
    }
}

fn flags_schema() -> Schema {
    array_result(
        "ShiftFlag",
        "What the server found odd about the operations of the shift, in a fixed order. Empty when nothing.",
        json!(["ops_after_close"]),
    )
}

/// One shift of one till. It is as old as the last push of the till.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Shift {
    /// Shift id, made on the till.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")
    )]
    id: String,
    /// The outlet the till was enrolled to when it opened the shift. A till that is enrolled to another outlet later does not move its shifts.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// The till.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    device_id: String,
    /// The name of the till now.
    #[schema(min_length = 1, max_length = 100, examples("Till A"))]
    device_name: String,
    #[schema(inline)]
    status: ShiftStatus,
    /// The business date of `openedAt` by the cut-off and the time zone the outlet had then. A shift that stays open across the cut-off keeps this date and is not split.
    #[schema(format = Date, examples("2026-12-20"))]
    business_date: String,
    /// The till clock when it opened the shift.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    opened_at: String,
    /// The server clock when it received the operation that opened the shift.
    #[schema(format = DateTime, examples("2026-12-20T09:00:03.000Z"))]
    open_received_at: String,
    #[schema(schema_with = opened_by)]
    opened_by: StaffRef,
    /// Cash in the drawer when the shift opened, in rupiah. A till that sent a negative number is flagged `value_out_of_range`, and the number stays.
    #[schema(format = Int64, examples(500_000))]
    opening_float: i64,
    /// Opening float plus cash sales, minus cash refunds, plus pay-ins, minus pay-outs, in rupiah. It is kept as the operations of the shift are received, so a shift that is still open shows the figure so far.
    #[schema(format = Int64, examples(750_000))]
    expected_cash: i64,
    /// When the shift was closed: the till clock for a close from the till, and the server clock for a close from the back office. Null while open.
    #[schema(required = true, format = DateTime, examples("2026-12-20T17:00:00.000Z"))]
    closed_at: Option<String>,
    /// The server clock when it received the close. Null while open.
    #[schema(required = true, format = DateTime, examples("2026-12-20T17:00:04.000Z"))]
    close_received_at: Option<String>,
    #[schema(required = true, schema_with = closed_by)]
    closed_by: Option<StaffRef>,
    #[schema(required = true, schema_with = close_source)]
    close_source: Option<ShiftCloseSource>,
    /// Cash counted at the close, in rupiah. Null while open, and null when a manager closed the shift without a count.
    #[schema(required = true, format = Int64, examples(745_000))]
    counted_cash: Option<i64>,
    /// `countedCash` minus `expectedCash`, in rupiah. Negative is a shortage. Null while `countedCash` is null.
    #[schema(required = true, format = Int64, examples(-5000))]
    cash_difference: Option<i64>,
    #[schema(schema_with = flags_schema)]
    flags: Vec<ShiftFlag>,
    /// The reason the manager gave when closing the shift from the back office. Null while open and when `closeSource` is `device`.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 200,
        examples("The till was lost")
    )]
    force_close_note: Option<String>,
}

pub(in crate::api) fn shift_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10",
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "deviceId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10",
        "deviceName": "Till A",
        "status": "closed",
        "businessDate": "2026-12-20",
        "openedAt": "2026-12-20T09:00:00.000Z",
        "openReceivedAt": "2026-12-20T09:00:03.000Z",
        "openedBy": staff_ref_example(),
        "openingFloat": 500_000,
        "expectedCash": 750_000,
        "closedAt": "2026-12-20T17:00:00.000Z",
        "closeReceivedAt": "2026-12-20T17:00:04.000Z",
        "closedBy": staff_ref_example(),
        "closeSource": "device",
        "countedCash": 745_000,
        "cashDifference": -5000,
        "flags": ["ops_after_close"],
        "forceCloseNote": null,
    })
}

/// The parts of the expected cash of a shift.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ShiftCashBreakdown {
    /// Cash tendered for sales, less the change given, in rupiah.
    #[schema(format = Int64, examples(300_000))]
    pub(in crate::api) cash_sales: i64,
    /// Cash paid back in refunds, in rupiah.
    #[schema(format = Int64, examples(20_000))]
    pub(in crate::api) cash_refunds: i64,
    /// The sum of the pay-ins, in rupiah.
    #[schema(format = Int64, examples(10_000))]
    pub(in crate::api) pay_ins: i64,
    /// The sum of the pay-outs, in rupiah.
    #[schema(format = Int64, examples(40_000))]
    pub(in crate::api) pay_outs: i64,
}

/// The totals of one tender in a shift or in a business day.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct TenderTotal {
    /// The tender.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f30")
    )]
    tender_id: String,
    /// The name of the tender as the till sent it in the latest sale, by `soldAt`, that was paid with it. For a tender that was only refunded, the name the tender has now.
    #[schema(max_length = 1000, examples("Tunai"))]
    tender_name: String,
    #[schema(inline)]
    kind: TenderKind,
    /// How many payments.
    #[schema(minimum = 0, examples(12))]
    payment_count: i64,
    /// The sum of the payments, in rupiah. For cash it is net of the change given. A till can send an amount below 1, so it has no minimum.
    #[schema(format = Int64, examples(300_000))]
    paid_amount: i64,
    /// The sum paid back to this tender, in rupiah.
    #[schema(format = Int64, minimum = 0, examples(20_000))]
    refunded_amount: i64,
    /// `paidAmount` minus `refundedAmount`, in rupiah.
    #[schema(format = Int64, examples(280_000))]
    net_amount: i64,
}

pub(in crate::api) fn tender_total_example() -> Value {
    json!({
        "tenderId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f30",
        "tenderName": "Tunai",
        "kind": "cash",
        "paymentCount": 12,
        "paidAmount": 300_000,
        "refundedAmount": 20_000,
        "netAmount": 280_000,
    })
}

/// A shift with the parts of its expected cash.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ShiftDetail {
    #[schema(schema_with = detail_shift)]
    shift: Shift,
    #[schema(schema_with = detail_breakdown)]
    cash_breakdown: ShiftCashBreakdown,
    #[schema(schema_with = detail_tenders)]
    tender_totals: Vec<TenderTotal>,
}

fn detail_shift() -> Schema {
    object_result("Shift", "The shift.", shift_example())
}

pub(in crate::api) fn breakdown_example() -> Value {
    json!({"cashSales": 300_000, "cashRefunds": 20_000, "payIns": 10_000, "payOuts": 40_000})
}

fn detail_breakdown() -> Schema {
    object_result(
        "ShiftCashBreakdown",
        "The parts of `expectedCash`.",
        breakdown_example(),
    )
}

fn detail_tenders() -> Schema {
    array_result(
        "TenderTotal",
        "The totals per tender used in the shift, by tender name. A tender with no payment and no refund in the shift is not in the list.",
        json!([tender_total_example()]),
    )
}

fn detail_example() -> Value {
    json!({
        "shift": shift_example(),
        "cashBreakdown": breakdown_example(),
        "tenderTotals": [tender_total_example()],
    })
}

/// What a cash movement is.
///
/// - `pay_in`: cash put in the drawer, made on the till.
/// - `pay_out`: cash taken out of the drawer, made on the till.
/// - `cash_refund`: cash paid back for a refund, written by the server.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("pay_in"))]
pub(super) enum CashMovementKind {
    PayIn,
    PayOut,
    CashRefund,
}

impl CashMovementKind {
    fn name(self) -> &'static str {
        match self {
            Self::PayIn => "pay_in",
            Self::PayOut => "pay_out",
            Self::CashRefund => "cash_refund",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Self::PayIn, Self::PayOut, Self::CashRefund]
            .into_iter()
            .find(|kind| kind.name() == name)
    }
}

/// Why cash moved in or out of a drawer.
///
/// - `stock_purchase`: goods bought for the shop to sell. The name of the seller goes in the note.
/// - `expense`: a cost of the shop, such as electricity. The only reason that lowers the net profit.
/// - `bank_deposit`: cash taken to the bank of the shop.
/// - `owner_withdrawal`: cash the owner took.
/// - `float_added`: change money added to the drawer.
/// - `cash_withdrawal`: cash handed to a customer who paid for it by transfer or QRIS.
/// - `other`: anything else.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("float_added"))]
pub(in crate::api) enum CashMovementReason {
    StockPurchase,
    Expense,
    BankDeposit,
    OwnerWithdrawal,
    FloatAdded,
    CashWithdrawal,
    Other,
}

impl CashMovementReason {
    pub(in crate::api) fn name(self) -> &'static str {
        match self {
            Self::StockPurchase => "stock_purchase",
            Self::Expense => "expense",
            Self::BankDeposit => "bank_deposit",
            Self::OwnerWithdrawal => "owner_withdrawal",
            Self::FloatAdded => "float_added",
            Self::CashWithdrawal => "cash_withdrawal",
            Self::Other => "other",
        }
    }
}

pub(in crate::api) fn movement_reason() -> Schema {
    nullable_result(
        "CashMovementReason",
        "Why the cash moved. Null for a cash refund and for a record of a till that sends no reason. A value the server does not know is stored as null and raises `value_out_of_range`, which the shift does not show when the record arrived before its `shift.open`.",
        json!("float_added"),
    )
}

/// Cash put in or taken out of a drawer during a shift.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct CashMovement {
    /// Movement id, made on the till. A cash refund has the id of the refund.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e20")
    )]
    id: String,
    /// The shift.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")
    )]
    shift_id: String,
    #[schema(inline)]
    kind: CashMovementKind,
    /// The amount in rupiah, positive when the till follows its rules. The kind gives the direction. A till that sent 0 or a negative number is flagged `value_out_of_range` on the shift, and the number stays.
    #[schema(format = Int64, examples(10_000))]
    amount: i64,
    /// The text the cashier typed, up to 200 characters when the till follows its rules. Null for a cash refund.
    #[schema(required = true, examples("Change for the parking attendant"))]
    note: Option<String>,
    #[schema(required = true, schema_with = movement_reason)]
    reason: Option<CashMovementReason>,
    #[schema(schema_with = created_by)]
    created_by: StaffRef,
    /// The till clock when the movement was made. For a cash refund of `createRefund`, the server clock.
    #[schema(format = DateTime, examples("2026-12-20T10:15:00.000Z"))]
    created_at: String,
    /// The server clock when it received the movement.
    #[schema(format = DateTime, examples("2026-12-20T10:15:02.000Z"))]
    received_at: String,
}

impl CashMovement {
    /// The movement as a response shows it. `names` holds the name of each staff member that made
    /// one of the movements read together.
    pub(in crate::api) fn of(
        row: cash_movement::Model,
        names: &HashMap<Uuid, String>,
    ) -> Result<Self, ApiError> {
        let kind = CashMovementKind::from_name(&row.kind)
            .ok_or_else(|| internal("cash movement kind", &row.kind))?;
        let reason = row
            .reason
            .map(|name| stored_name("cash movement reason", &name))
            .transpose()?;
        Ok(Self {
            id: row.id.to_string(),
            shift_id: row.shift_id.to_string(),
            kind,
            amount: row.amount,
            note: row.note,
            reason,
            created_by: staff_ref(row.created_by, names),
            created_at: utc_text(row.created_at),
            received_at: utc_text(row.received_at),
        })
    }
}

pub(in crate::api) fn movement_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e20",
        "shiftId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10",
        "kind": "pay_in",
        "amount": 10_000,
        "note": "Change for the parking attendant",
        "reason": "float_added",
        "createdBy": staff_ref_example(),
        "createdAt": "2026-12-20T10:15:00.000Z",
        "receivedAt": "2026-12-20T10:15:02.000Z",
    })
}

/// Request body of `forceCloseShift`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ShiftForceCloseRequest {
    /// The cash the manager counted, in rupiah, 0 to 10000000000000. Null or absent when nothing was counted, and then the shift has no `cashDifference`.
    #[schema(format = Int64, minimum = 0, maximum = 10_000_000_000_000_i64, examples(745_000))]
    counted_cash: Option<i64>,
    /// Why the shift was closed here, 1 to 200 characters with no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 200, examples("The till was lost"))]
    note: String,
}

success_body!(
    pub(super) ShiftListBody,
    "Body of a successful response that returns a page of shifts.",
    Vec<Shift>,
    array_result(
        Shift::name(),
        "The shifts of the page.",
        json!([shift_example()])
    )
);

success_body!(
    pub(super) ShiftDetailBody,
    "Body of a successful response that returns one shift.",
    ShiftDetail,
    object_result(ShiftDetail::name(), "The shift.", detail_example())
);

success_body!(
    pub(super) CashMovementListBody,
    "Body of a successful response that returns a page of cash movements.",
    Vec<CashMovement>,
    array_result(
        CashMovement::name(),
        "The cash movements of the page.",
        json!([movement_example()])
    )
);

/// Query of `listShifts`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct ShiftListQuery {
    /// Where the page starts: the `meta.nextCursor` of the previous page, sent unchanged, with the same `sort`. Absent starts at the first shift.
    #[param(example = "1797674400000000~0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")]
    cursor: Option<String>,
    /// How many shifts a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    limit: Option<u64>,
    /// `openedAt`, or `-openedAt` for the newest first. Default `-openedAt`.
    #[param(example = "-openedAt")]
    sort: Option<String>,
    /// Only the shifts of this outlet.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")]
    outlet_id: Option<String>,
    /// Only the shifts of this till.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")]
    device_id: Option<String>,
    /// Only the shifts in this state.
    #[param(inline, example = "open")]
    status: Option<ShiftStatus>,
    /// `true` lists the shifts whose `cashDifference` is not 0, and `false` those where it is 0. A shift that is open, or was closed without a count, has no difference and is in neither. Absent lists all.
    #[param(example = true)]
    has_cash_difference: Option<bool>,
    /// Only the shifts whose business date is this day or later, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-01")]
    business_date_from: Option<String>,
    /// Only the shifts whose business date is this day or earlier, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-31")]
    business_date_to: Option<String>,
}

/// Query of `listShiftCashMovements`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct CashMovementListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many movements a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `createdAt`, or `-createdAt` for the newest first. Default `createdAt`.
    #[param(example = "createdAt")]
    sort: Option<String>,
    /// Only the movements of this kind.
    #[param(inline, example = "pay_in")]
    kind: Option<CashMovementKind>,
}

response_examples!(
    ListShiftsRefused,
    "The signed-in user or the staff member of a cashier device lacks `shifts.view` (`E-110011`), or `outletId` is not an outlet the user works in, or not the one of the device (`E-180002`).",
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

response_type!(
    ShiftMissing,
    ApiError::ShiftNotFound,
    "The shift does not exist, belongs to another tenant, or is in an outlet the user does not work in (`E-150001`)."
);

response_type!(
    ShiftAlreadyClosed,
    ApiError::ShiftClosed,
    "The shift is closed already (`E-150003`)."
);

// A shift the caller may see. A write locks the row, so a close from the till that is applied at the
// same moment waits for this one.
async fn find(
    tx: &TenantTx,
    person: &Person,
    shift_id: Uuid,
    lock: bool,
) -> Result<shift::Model, ApiError> {
    let mut select = shift::Entity::find_by_id((tx.tenant_id(), shift_id))
        .filter(person.outlet_filter(shift::Column::OutletId));
    if lock {
        select = select.lock(LockType::NoKeyUpdate);
    }
    select
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::ShiftNotFound)
}

pub(in crate::api) async fn staff_names(
    tx: &TenantTx,
    ids: impl IntoIterator<Item = Uuid>,
) -> Result<HashMap<Uuid, String>, ApiError> {
    let ids: BTreeSet<Uuid> = ids.into_iter().collect();
    let rows = staff::Entity::find()
        .filter(staff::Column::Id.is_in(ids))
        .all(tx)
        .await
        .map_err(database_error)?;
    Ok(rows.into_iter().map(|row| (row.id, row.name)).collect())
}

pub(in crate::api) async fn device_names(
    tx: &TenantTx,
    ids: impl IntoIterator<Item = Uuid>,
) -> Result<HashMap<Uuid, String>, ApiError> {
    let ids: BTreeSet<Uuid> = ids.into_iter().collect();
    let rows = device::Entity::find()
        .filter(device::Column::Id.is_in(ids))
        .all(tx)
        .await
        .map_err(database_error)?;
    Ok(rows.into_iter().map(|row| (row.id, row.name)).collect())
}

// The names a shift shows: the till and the staff members, looked up once for a page.
async fn lookups(
    tx: &TenantTx,
    rows: &[shift::Model],
) -> Result<(HashMap<Uuid, String>, HashMap<Uuid, String>), ApiError> {
    let devices = device_names(tx, rows.iter().map(|row| row.device_id)).await?;
    let names = staff_names(
        tx,
        rows.iter()
            .flat_map(|row| std::iter::once(row.opened_by).chain(row.closed_by)),
    )
    .await?;
    Ok((devices, names))
}

fn shift_of(
    row: &shift::Model,
    devices: &HashMap<Uuid, String>,
    names: &HashMap<Uuid, String>,
) -> Result<Shift, ApiError> {
    let status =
        ShiftStatus::from_name(&row.status).ok_or_else(|| internal("shift status", &row.status))?;
    let close_source = row
        .close_source
        .as_deref()
        .map(|name| ShiftCloseSource::from_name(name).ok_or_else(|| internal("close source", name)))
        .transpose()?;
    let flags: BTreeSet<ShiftFlag> = row
        .flags
        .iter()
        .map(|name| ShiftFlag::from_name(name).ok_or_else(|| internal("shift flag", name)))
        .collect::<Result<_, _>>()?;
    let device_name = devices
        .get(&row.device_id)
        .ok_or_else(|| internal("device", &row.device_id.to_string()))?;
    // A close from the till that follows a force close keeps the note of the manager in the row.
    let force_close_note = row
        .force_close_note
        .clone()
        .filter(|_| matches!(close_source, Some(ShiftCloseSource::BackOffice)));
    Ok(Shift {
        id: row.id.to_string(),
        outlet_id: row.outlet_id.to_string(),
        device_id: row.device_id.to_string(),
        device_name: device_name.clone(),
        status,
        business_date: row.business_date.to_string(),
        opened_at: utc_text(row.opened_at),
        open_received_at: utc_text(row.open_received_at),
        opened_by: staff_ref(row.opened_by, names),
        opening_float: row.opening_float,
        expected_cash: row.expected_cash,
        closed_at: row.closed_at.map(utc_text),
        close_received_at: row.close_received_at.map(utc_text),
        closed_by: row.closed_by.map(|id| staff_ref(id, names)),
        close_source,
        counted_cash: row.counted_cash,
        cash_difference: row.cash_difference,
        flags: flags.into_iter().collect(),
        force_close_note,
    })
}

pub(in crate::api) async fn shifts_of(
    tx: &TenantTx,
    rows: Vec<shift::Model>,
) -> Result<Vec<Shift>, ApiError> {
    let (devices, names) = lookups(tx, &rows).await?;
    rows.iter()
        .map(|row| shift_of(row, &devices, &names))
        .collect()
}

async fn detail_of(tx: &TenantTx, row: shift::Model) -> Result<ShiftDetail, ApiError> {
    let (devices, names) = lookups(tx, std::slice::from_ref(&row)).await?;
    Ok(ShiftDetail {
        shift: shift_of(&row, &devices, &names)?,
        cash_breakdown: ShiftCashBreakdown {
            cash_sales: row.cash_sales,
            cash_refunds: row.cash_refunds,
            pay_ins: row.pay_ins,
            pay_outs: row.pay_outs,
        },
        tender_totals: totals::tender_totals(tx, totals::Scope::Shift(row.id)).await?,
    })
}

#[utoipa::path(
    get,
    path = "/shifts",
    operation_id = "listShifts",
    tag = crate::api::SHIFTS_TAG,
    summary = "List the shifts of the outlets the user can see",
    description = "Returns one page of shifts of the outlets the user works in, as the tills have pushed them, so a shift on a till that has not synced is missing or still open. It needs `shifts.view`. An `outletId` that the user does not work in, an unknown one included, answers 403 `E-180002`. A cashier device calls it for its staff member, in its own outlet only. `hasCashDifference` lists by `cashDifference`: `true` not 0, `false` 0, and a shift with no difference is in neither. The filters combine with and, and the date filters bound `businessDate` and include both days. `businessDateFrom` after `businessDateTo`, a date that is not written `YYYY-MM-DD` or does not exist, and a `sort` or `status` that is not listed answer 400 `E-100008`. The order is `sort`, then `id` in the same direction, so shifts opened at the same time never skip or repeat across pages. Send a `cursor` only with the `sort` it came from. A malformed `cursor` answers 400 `E-100011`. The page holds no total: `meta.hasMore` says whether shifts follow, and `meta.nextCursor` is the `cursor` of the next page. It works when the tenant is `read_only`.",
    params(ShiftListQuery, StaffPrincipal),
    security(("session" = []), ("bearer" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of shifts.", body = ShiftListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryOrCursorRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ListShiftsRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_shifts(
    principal: StaffPrincipal<AnyPrincipal>,
    State(database): State<Database>,
    query: Result<ApiQuery<ShiftListQuery>, Response>,
) -> Result<Json<ShiftListBody>, Response> {
    principal.require(Permission::ShiftsView)?;
    let ApiQuery(query) = query?;
    let paging = CursorPaging::new(query.cursor.as_deref(), query.limit)?;
    let order = order_of(query.sort.as_deref(), "openedAt")?;
    let outlet_id = uuid_param(query.outlet_id.as_deref(), "outletId")?;
    let device_id = uuid_param(query.device_id.as_deref(), "deviceId")?;
    let person = principal.person_for_read();
    if outlet_id.is_some_and(|id| !person.outlet_ids.contains(&id)) {
        return Err(ApiError::OutletOutOfScope.into());
    }

    let mut select = shift::Entity::find().filter(person.outlet_filter(shift::Column::OutletId));
    if let Some(outlet_id) = outlet_id {
        select = select.filter(shift::Column::OutletId.eq(outlet_id));
    }
    if let Some(device_id) = device_id {
        select = select.filter(shift::Column::DeviceId.eq(device_id));
    }
    if let Some(status) = query.status {
        select = select.filter(shift::Column::Status.eq(status.name()));
    }
    // A null difference matches neither comparison.
    match query.has_cash_difference {
        Some(true) => select = select.filter(shift::Column::CashDifference.ne(0)),
        Some(false) => select = select.filter(shift::Column::CashDifference.eq(0)),
        None => {}
    }
    let select = filter_range(
        select,
        shift::Column::BusinessDate,
        shift::Column::OpenedAt,
        query.business_date_from.as_deref(),
        query.business_date_to.as_deref(),
    )?;
    let select = paging.page(select, order, shift::Column::OpenedAt, shift::Column::Id);

    let tx = TenantTx::begin(&database, person.tenant_id)
        .await
        .map_err(database_error)?;
    let mut rows = select.all(&tx).await.map_err(database_error)?;
    let meta = paging.finish(&mut rows, |row| Cursor::new(row.opened_at, row.id));
    let shifts = shifts_of(&tx, rows).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(ShiftListBody::new(shifts, meta)))
}

#[utoipa::path(
    get,
    path = "/shifts/{shiftId}",
    operation_id = "getShift",
    tag = crate::api::SHIFTS_TAG,
    summary = "Get a shift with the parts of its expected cash",
    description = "Returns one shift, open or closed, as the tills have pushed it. It needs `shifts.view`. A shift that does not exist, belongs to another tenant, or is in an outlet the user does not work in answers 404 `E-150001`. `expectedCash` is the figure kept as the operations of the shift were received, so a shift that is still open shows the figure so far. `tenderTotals` adds up the payments of the sales of the shift and the refunds that name it, one row for each tender. A payment counts as the till sent it, and cash is net of the change given. A refund lowers the totals of the shift it names, whenever it is made. It works when the tenant is `read_only`.",
    params(("shiftId" = String, Path, format = "uuid", description = "The shift.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")),
    security(("session" = []), ("bearer" = [])),
    responses(
        (status = OK, description = "The shift.", body = ShiftDetailBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = NOT_FOUND, response = inline(ShiftMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_shift(
    principal: AnyPrincipal,
    State(database): State<Database>,
    Path(shift_id): Path<String>,
) -> Result<Json<ShiftDetailBody>, Response> {
    principal.require(Permission::ShiftsView)?;
    let shift_id = path_uuid(&shift_id, "shiftId")?;
    let session = &principal.session;

    let tx = TenantTx::begin_snapshot(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let row = find(&tx, session, shift_id, false).await?;
    let detail = detail_of(&tx, row).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(ShiftDetailBody::new(detail, Meta::default())))
}

#[utoipa::path(
    get,
    path = "/shifts/{shiftId}/cash-movements",
    operation_id = "listShiftCashMovements",
    tag = crate::api::SHIFTS_TAG,
    summary = "List the cash movements of a shift",
    description = "Returns one page of the pay-ins, pay-outs and cash refunds of a shift, with the total. It needs `shifts.view`. A shift that does not exist, belongs to another tenant, or is in an outlet the user does not work in answers 404 `E-150001`. `kind` filters before the page is cut. The order is `sort`, then `id`. It works when the tenant is `read_only`.",
    params(
        ("shiftId" = String, Path, format = "uuid", description = "The shift.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10"),
        CashMovementListQuery
    ),
    security(("session" = []), ("bearer" = [])),
    responses(
        (status = OK, description = "A page of cash movements.", body = CashMovementListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = NOT_FOUND, response = inline(ShiftMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_shift_cash_movements(
    principal: AnyPrincipal,
    State(database): State<Database>,
    Path(shift_id): Path<String>,
    query: Result<ApiQuery<CashMovementListQuery>, Response>,
) -> Result<Json<CashMovementListBody>, Response> {
    principal.require(Permission::ShiftsView)?;
    let ApiQuery(query) = query?;
    let shift_id = path_uuid(&shift_id, "shiftId")?;
    let paging = Paging::new(query.page, query.page_size)?;
    let sort = SortBy::parse(
        query.sort.as_deref(),
        ("createdAt", cash_movement::Column::CreatedAt),
        &[],
    )?;
    let session = &principal.session;

    let mut select =
        cash_movement::Entity::find().filter(cash_movement::Column::ShiftId.eq(shift_id));
    if let Some(kind) = query.kind {
        select = select.filter(cash_movement::Column::Kind.eq(kind.name()));
    }
    let select = sort.apply(select, &[cash_movement::Column::Id]);

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    find(&tx, session, shift_id, false).await?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    let names = staff_names(&tx, rows.iter().map(|row| row.created_by)).await?;
    tx.commit().await.map_err(database_error)?;
    let movements = rows
        .into_iter()
        .map(|row| CashMovement::of(row, &names))
        .collect::<Result<_, ApiError>>()?;
    Ok(Json(CashMovementListBody::new(
        movements,
        paging.meta(total),
    )))
}

#[utoipa::path(
    post,
    path = "/shifts/{shiftId}/close",
    operation_id = "forceCloseShift",
    tag = crate::api::SHIFTS_TAG,
    summary = "Close a shift from the back office",
    description = "Closes a shift that sits on a till the manager cannot reach, such as a lost one. It needs `shifts.force-close`. The shift gets `closeSource` `back_office`, `closedBy` the signed-in user and `closedAt` the server clock. `countedCash` is the count the manager gives, and when it is null the shift has no `cashDifference`. A shift that is closed already answers 409 `E-150003`, so a repeat is refused. A shift that does not exist, belongs to another tenant, or is in an outlet the user does not work in answers 404 `E-150001`. A tenant in `read_only` gets 403 `E-100010`. A close, a cash movement, a sale or a refund that the till pushes for this shift later is accepted and flags the shift `ops_after_close`, and a close from the till replaces the count of the manager in the shift. The write is recorded as `shift.force_close`, with the count and the note.",
    params(("shiftId" = String, Path, format = "uuid", description = "The shift.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")),
    request_body(
        content = ShiftForceCloseRequest,
        description = "The count of the manager and the reason.",
        example = json!({"countedCash": 745_000, "note": "The till was lost"}),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The shift after the close.", body = ShiftDetailBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(WriteRefused)),
        (status = NOT_FOUND, response = inline(ShiftMissing)),
        (status = CONFLICT, response = inline(ShiftAlreadyClosed)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn force_close_shift(
    principal: Principal,
    State(database): State<Database>,
    Path(shift_id): Path<String>,
    body: Result<ApiJson<ShiftForceCloseRequest>, Response>,
) -> Result<Json<ShiftDetailBody>, Response> {
    principal.require(Permission::ShiftsForceClose)?;
    let ApiJson(body) = body?;
    let shift_id = path_uuid(&shift_id, "shiftId")?;
    let note = display_text(body.note, "note", NOTE_MAX)?;
    if let Some(counted) = body.counted_cash {
        rupiah(counted, 0..=MAX_AMOUNT, "countedCash")?;
    }
    let session = &principal.session;

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let row = find(&tx, session, shift_id, true).await?;
    if row.status == ShiftStatus::Closed.name() {
        return Err(ApiError::ShiftClosed.into());
    }
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "update shift
         set status = 'closed', closed_at = now(), close_received_at = now(), closed_by = $3,
             close_source = 'back_office', counted_cash = $4, force_closed_at = now(),
             force_closed_by = $3, force_counted_cash = $4, force_close_note = $5
         where tenant_id = $1 and id = $2",
        [
            tx.tenant_id().into(),
            shift_id.into(),
            session.staff_id.into(),
            body.counted_cash.into(),
            note.clone().into(),
        ],
    ))
    .await
    .map_err(database_error)?;
    audit::record(
        &tx,
        session.actor(),
        "shift.force_close",
        "shift",
        shift_id,
        Some(json!({"status": "open"})),
        Some(json!({"status": "closed", "countedCash": body.counted_cash, "note": note})),
    )
    .await
    .map_err(database_error)?;
    let row = find(&tx, session, shift_id, false).await?;
    let detail = detail_of(&tx, row).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(ShiftDetailBody::new(detail, Meta::default())))
}

#[cfg(test)]
mod tests {
    use utoipa::PartialSchema;

    use super::*;

    #[test]
    fn the_schema_states_the_limit_of_the_force_close_count() {
        let schema = serde_json::to_value(ShiftForceCloseRequest::schema()).unwrap();
        assert_eq!(schema["properties"]["countedCash"]["maximum"], MAX_AMOUNT);
        assert_eq!(schema["properties"]["note"]["maxLength"], NOTE_MAX);
    }

    #[test]
    fn the_flags_of_the_schema_are_the_flags_that_are_stored() {
        let schema = serde_json::to_value(ShiftFlag::schema()).unwrap();
        let listed: Vec<&str> = schema["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|flag| flag.as_str().unwrap())
            .collect();
        for flag in &listed {
            assert_eq!(ShiftFlag::from_name(flag).unwrap().name(), *flag);
        }
        assert_eq!(listed.len(), 6);
    }
}
